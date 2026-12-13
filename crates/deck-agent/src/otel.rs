//! Claude Code 自身のトレース（OpenTelemetry、お試し版）を Deck へ送らせ、受けたものを読む（#524）。
//!
//! Claude Code は `CLAUDE_CODE_ENHANCED_TELEMETRY_BETA` を付けると、ターン（`claude_code.interaction`）、
//! API の呼び出し（`claude_code.llm_request`）、ツール（`claude_code.tool` と、その下の
//! `claude_code.tool.blocked_on_user`・`claude_code.tool.execution`）のスパンを OTLP で送る。
//! 出典：<https://code.claude.com/docs/en/monitoring-usage>（Traces (beta)）。
//!
//! - [`TraceExport`] を [`crate::ProcessCliLauncher`] に渡すと、サービスの PC で起動する `claude` に
//!   送り先（`http/json`）と、セッションごとの鍵を環境変数で渡す。鍵はサービスの秘密とセッションの ID から
//!   作る（[`trace_token`]）ので、受ける側はセッションを覚えておかなくても確かめられる。
//! - [`parse_traces`] は受けた本文（OTLP の JSON）から、Deck の記録に足せるものだけを取り出す。
//!   プロンプトやコマンドの中身は Claude Code が既定で伏せており、こちらも読まない。

use std::collections::HashMap;

use deck_api::SessionId;
use serde_json::Value;
use sha2::{Digest, Sha256};

/// 受ける側が鍵を読む見出し。値は `<セッションの ID>.<鍵>`。
pub const TRACE_HEADER: &str = "x-deck-trace";
/// 受け口のパス（OTLP の決まり）。
pub const TRACES_PATH: &str = "/v1/traces";

/// `claude` にトレースを送らせる先。
#[derive(Clone)]
pub struct TraceExport {
    /// `http://127.0.0.1:<port>/v1/traces` のような、送り先の URL。
    pub endpoint: String,
    /// 鍵を作る秘密。サービスを起動するたびに作り直す。
    pub secret: Vec<u8>,
}

impl std::fmt::Debug for TraceExport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TraceExport")
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

/// セッションの鍵。HMAC-SHA256（RFC 2104）の16進。
pub fn trace_token(secret: &[u8], session: &SessionId) -> String {
    const BLOCK: usize = 64;
    let mut key = if secret.len() > BLOCK {
        Sha256::digest(secret).to_vec()
    } else {
        secret.to_vec()
    };
    key.resize(BLOCK, 0);
    let pad = |byte: u8| key.iter().map(|k| k ^ byte).collect::<Vec<u8>>();
    let inner = Sha256::new()
        .chain_update(pad(0x36))
        .chain_update(session.0.as_bytes())
        .finalize();
    let outer = Sha256::new()
        .chain_update(pad(0x5c))
        .chain_update(inner)
        .finalize();
    outer.iter().map(|b| format!("{b:02x}")).collect()
}

/// 見出しの値（`<セッションの ID>.<鍵>`）を確かめ、合っていればセッションを返す。
pub fn check_trace_header(secret: &[u8], value: &str) -> Option<SessionId> {
    let (session, token) = value.rsplit_once('.')?;
    if !deck_api::is_plain_id(session) {
        return None;
    }
    let session = SessionId(session.to_string());
    let expected = trace_token(secret, &session);
    // 長さのそろった比べ方にする（時間の差で鍵を当てさせない）。
    let same = expected.len() == token.len()
        && expected
            .bytes()
            .zip(token.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0;
    same.then_some(session)
}

/// 送り先を渡すときに、サービスの環境から外す変数。Claude Code は共通の見出しを信号ごとの見出しに
/// 足して送る。
pub const INHERITED_HEADERS: [&str; 1] = ["OTEL_EXPORTER_OTLP_HEADERS"];

/// `claude` に渡す環境変数。中身（プロンプトやコマンド）を出させる指定は付けない。
pub fn trace_env(export: &TraceExport, session: &SessionId) -> Vec<(String, String)> {
    let token = trace_token(&export.secret, session);
    [
        ("CLAUDE_CODE_ENABLE_TELEMETRY", "1".to_string()),
        ("CLAUDE_CODE_ENHANCED_TELEMETRY_BETA", "1".to_string()),
        ("OTEL_TRACES_EXPORTER", "otlp".to_string()),
        (
            "OTEL_EXPORTER_OTLP_TRACES_PROTOCOL",
            "http/json".to_string(),
        ),
        (
            "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
            export.endpoint.clone(),
        ),
        (
            "OTEL_EXPORTER_OTLP_TRACES_HEADERS",
            format!("{TRACE_HEADER}={}.{token}", session.0),
        ),
        // 既定の5秒より早く届け、画面の記録が遅れすぎないようにする。
        ("OTEL_TRACES_EXPORT_INTERVAL", "2000".to_string()),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value))
    .collect()
}

/// 受けたスパンから取り出した、Deck の記録に足せるもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OtelFinding {
    /// ツールの呼び出し（`claude_code.tool`）。子のスパンを結びつけるのに使う。
    Tool {
        span_id: String,
        tool_use_id: String,
    },
    /// ツールが実際に動いたところ（`claude_code.tool.execution`）。
    ToolRun {
        tool_use_id: String,
        run_ms: u32,
        error_class: Option<String>,
    },
    /// 権限の確認で待ったところ（`claude_code.tool.blocked_on_user`）。親はツールのスパン。
    Blocked {
        parent_span_id: String,
        waited_ms: u32,
    },
    /// セッションの本体の API の呼び出し（`claude_code.llm_request`）。サブエージェントの呼び出しは
    /// 含めない。応答の ID（`gen_ai.response.id`）は要求の ID（`req_`）で、Deck のスパンの `msg_` とは
    /// 違うので持たない。結ぶ先は時刻とモデルで探す。
    Llm {
        /// モデル（`model`）。
        model: Option<String>,
        started_ms: i64,
        ended_ms: i64,
        ttft_ms: Option<u32>,
        attempts: Option<u32>,
        /// 失敗したか（`success` が `false` か、状態が ERROR）。
        failed: bool,
        error_class: Option<String>,
        output_tokens: Option<u32>,
    },
}

/// 本文を読めなかった。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtelParseError(pub String);

/// OTLP の JSON（`ExportTraceServiceRequest`）から、Deck の記録に足せるものを取り出す。
/// 知らない名前のスパンは読み飛ばす。
///
/// Claude Code のセッションの ID（`session.id`、スパンか resource の属性）が `session` と違うスパンも
/// 読み飛ばす。セッションの中で動かした別の `claude` は、環境変数を受け継いで同じ鍵で送ってくるため。
pub fn parse_traces(body: &[u8], session: &SessionId) -> Result<Vec<OtelFinding>, OtelParseError> {
    let value: Value = serde_json::from_slice(body)
        .map_err(|error| OtelParseError(format!("JSON として読めない: {error}")))?;
    let mut found = Vec::new();
    for resource in array(&value, "resourceSpans") {
        let resource_attrs = attributes(&resource["resource"]);
        let resource_session = text(&resource_attrs, SESSION_ATTR);
        for scope in array(resource, "scopeSpans") {
            for span in array(scope, "spans") {
                let attrs = attributes(span);
                let owner = text(&attrs, SESSION_ATTR).or(resource_session);
                if owner.is_some_and(|owner| owner != session.0) {
                    continue;
                }
                if let Some(finding) = finding(span, &attrs) {
                    found.push(finding);
                }
            }
        }
    }
    Ok(found)
}

/// Claude Code のセッションの ID の属性。
const SESSION_ATTR: &str = "session.id";

fn array<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value[key].as_array().into_iter().flatten()
}

/// 属性の値。OTLP の JSON では整数が文字列のこともある。
#[derive(Debug)]
enum Attr<'a> {
    Text(&'a str),
    Int(i64),
    Bool(bool),
}

fn attributes(span: &Value) -> HashMap<&str, Attr<'_>> {
    let mut out = HashMap::new();
    for attr in array(span, "attributes") {
        let Some(key) = attr["key"].as_str() else {
            continue;
        };
        let value = &attr["value"];
        let parsed = if let Some(text) = value["stringValue"].as_str() {
            Attr::Text(text)
        } else if let Some(int) = int_of(&value["intValue"]) {
            Attr::Int(int)
        } else if let Some(double) = value["doubleValue"].as_f64() {
            Attr::Int(double as i64)
        } else if let Some(flag) = value["boolValue"].as_bool() {
            Attr::Bool(flag)
        } else {
            continue;
        };
        out.insert(key, parsed);
    }
    out
}

fn int_of(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
}

fn text<'a>(attrs: &HashMap<&str, Attr<'a>>, key: &str) -> Option<&'a str> {
    match attrs.get(key) {
        Some(Attr::Text(text)) if !text.is_empty() => Some(text),
        _ => None,
    }
}

fn number(attrs: &HashMap<&str, Attr<'_>>, key: &str) -> Option<u32> {
    match attrs.get(key) {
        Some(Attr::Int(value)) => Some((*value).clamp(0, i64::from(u32::MAX)) as u32),
        Some(Attr::Text(text)) => text.parse::<u32>().ok(),
        _ => None,
    }
}

fn failed(span: &Value, attrs: &HashMap<&str, Attr<'_>>) -> bool {
    // OTLP の状態の 2 は ERROR。JSON では数か名前で来る。
    let status = &span["status"]["code"];
    let error_status = status.as_i64() == Some(2) || status.as_str() == Some("STATUS_CODE_ERROR");
    error_status || matches!(attrs.get("success"), Some(Attr::Bool(false)))
}

/// 時刻（UNIX 時刻のナノ秒、文字列か数）をミリ秒にする。
fn millis(value: &Value) -> Option<i64> {
    int_of(value).map(|nanos| nanos.div_euclid(1_000_000))
}

fn duration_of(span: &Value, attrs: &HashMap<&str, Attr<'_>>) -> Option<u32> {
    number(attrs, "duration_ms").or_else(|| {
        let start = millis(&span["startTimeUnixNano"])?;
        let end = millis(&span["endTimeUnixNano"])?;
        Some((end - start).clamp(0, i64::from(u32::MAX)) as u32)
    })
}

fn error_class(span: &Value, attrs: &HashMap<&str, Attr<'_>>) -> Option<String> {
    if !failed(span, attrs) {
        return None;
    }
    // `error` は設定によっては中身（コマンドの出力など）を含むので読まない。
    text(attrs, "error_class")
        .map(|class| class.chars().take(80).collect())
        .or_else(|| Some("error".into()))
}

fn finding(span: &Value, attrs: &HashMap<&str, Attr<'_>>) -> Option<OtelFinding> {
    let tool_use_id = || {
        text(attrs, "tool_use_id")
            .or_else(|| text(attrs, "gen_ai.tool.call.id"))
            .map(String::from)
    };
    match span["name"].as_str()? {
        "claude_code.tool" => Some(OtelFinding::Tool {
            span_id: span["spanId"].as_str()?.to_string(),
            tool_use_id: tool_use_id()?,
        }),
        "claude_code.tool.execution" => Some(OtelFinding::ToolRun {
            tool_use_id: tool_use_id()?,
            run_ms: duration_of(span, attrs)?,
            error_class: error_class(span, attrs),
        }),
        "claude_code.tool.blocked_on_user" => Some(OtelFinding::Blocked {
            parent_span_id: span["parentSpanId"].as_str()?.to_string(),
            waited_ms: duration_of(span, attrs)?,
        }),
        "claude_code.llm_request" => {
            // サブエージェントの呼び出し（`agent_id` がある、`agent.` で始まる出どころ）は、本体の
            // スパンと取り違えないように読まない。
            let subagent = text(attrs, "agent_id").is_some()
                || text(attrs, "query_source_safe")
                    .is_some_and(|source| source.starts_with("agent."));
            if subagent {
                return None;
            }
            Some(OtelFinding::Llm {
                model: text(attrs, "model").map(String::from),
                started_ms: millis(&span["startTimeUnixNano"])?,
                ended_ms: millis(&span["endTimeUnixNano"])?,
                ttft_ms: number(attrs, "ttft_ms"),
                attempts: number(attrs, "attempt"),
                failed: failed(span, attrs),
                error_class: error_class(span, attrs),
                output_tokens: number(attrs, "output_tokens"),
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn attr(key: &str, value: Value) -> Value {
        json!({ "key": key, "value": value })
    }

    #[test]
    fn the_token_is_an_hmac_and_only_the_matching_header_passes() {
        // RFC 4231 の試験 2。
        assert_eq!(
            trace_token(b"Jefe", &SessionId("what do ya want for nothing?".into())),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        let secret = b"secret".to_vec();
        let session = SessionId("0f8a2c1e-1111-4222-8333-944455556666".into());
        let header = format!("{}.{}", session.0, trace_token(&secret, &session));
        assert_eq!(check_trace_header(&secret, &header), Some(session.clone()));
        assert_eq!(check_trace_header(b"other", &header), None);
        let other = format!("other-session.{}", trace_token(&secret, &session));
        assert_eq!(check_trace_header(&secret, &other), None);
        assert_eq!(check_trace_header(&secret, "no-dot"), None);
        assert_eq!(check_trace_header(&secret, &format!("{header}0")), None);
    }

    #[test]
    fn the_env_points_traces_at_deck_and_reveals_no_content() {
        let export = TraceExport {
            endpoint: "http://127.0.0.1:40123/v1/traces".into(),
            secret: b"secret".to_vec(),
        };
        let env: HashMap<String, String> = trace_env(&export, &SessionId("s1".into()))
            .into_iter()
            .collect();
        assert_eq!(env["OTEL_EXPORTER_OTLP_TRACES_ENDPOINT"], export.endpoint);
        assert_eq!(env["OTEL_EXPORTER_OTLP_TRACES_PROTOCOL"], "http/json");
        assert_eq!(env["CLAUDE_CODE_ENHANCED_TELEMETRY_BETA"], "1");
        assert!(env["OTEL_EXPORTER_OTLP_TRACES_HEADERS"].starts_with("x-deck-trace=s1."));
        assert!(env.keys().all(|key| !key.starts_with("OTEL_LOG_")));
        assert!(!env.contains_key("ENABLE_BETA_TRACING_DETAILED"));
    }

    #[test]
    fn spans_become_findings_and_unknown_ones_are_skipped() {
        let body = json!({ "resourceSpans": [{
            "resource": { "attributes": [attr("session.id", json!({ "stringValue": "s1" }))] },
            "scopeSpans": [{ "spans": [
                {
                    "name": "claude_code.llm_request", "spanId": "a1", "parentSpanId": "i1",
                    "startTimeUnixNano": "1764581400000000000",
                    "endTimeUnixNano": "1764581403500000000",
                    "attributes": [
                        attr("model", json!({ "stringValue": "claude-opus-5-5" })),
                        attr("gen_ai.response.id", json!({ "stringValue": "req_011A" })),
                        attr("ttft_ms", json!({ "intValue": "820" })),
                        attr("attempt", json!({ "intValue": 2 })),
                        attr("output_tokens", json!({ "intValue": "30" })),
                        attr("success", json!({ "boolValue": true })),
                    ],
                    "status": {},
                },
                {
                    "name": "claude_code.tool", "spanId": "t1", "parentSpanId": "i1",
                    "startTimeUnixNano": 1_764_581_403_600_000_000_i64,
                    "endTimeUnixNano": 1_764_581_409_100_000_000_i64,
                    "attributes": [attr("tool_use_id", json!({ "stringValue": "toolu_1" }))],
                },
                {
                    "name": "claude_code.tool.blocked_on_user", "spanId": "b1", "parentSpanId": "t1",
                    "attributes": [
                        attr("duration_ms", json!({ "intValue": "5000" })),
                        attr("decision", json!({ "stringValue": "accept" })),
                    ],
                },
                {
                    "name": "claude_code.tool.execution", "spanId": "e1", "parentSpanId": "t1",
                    "startTimeUnixNano": "1764581408600000000",
                    "endTimeUnixNano": "1764581409050000000",
                    "attributes": [
                        attr("tool_use_id", json!({ "stringValue": "toolu_1" })),
                        attr("success", json!({ "boolValue": false })),
                        attr("error_class", json!({ "stringValue": "ShellError" })),
                    ],
                    "status": { "code": 2 },
                },
                { "name": "claude_code.interaction", "spanId": "i1" },
                { "name": "claude_code.hook", "spanId": "h1" },
                // サブエージェントの呼び出しと、セッションの中で動かした別の claude のスパンは読まない。
                {
                    "name": "claude_code.llm_request", "spanId": "a2",
                    "startTimeUnixNano": "1764581400000000000",
                    "endTimeUnixNano": "1764581403500000000",
                    "attributes": [attr("agent_id", json!({ "stringValue": "sub-1" }))],
                },
                {
                    "name": "claude_code.tool.execution", "spanId": "e2",
                    "attributes": [
                        attr("session.id", json!({ "stringValue": "nested" })),
                        attr("tool_use_id", json!({ "stringValue": "toolu_9" })),
                        attr("duration_ms", json!({ "intValue": 5 })),
                    ],
                },
            ]}],
        }]});
        let s1 = SessionId("s1".into());
        let found = parse_traces(body.to_string().as_bytes(), &s1).unwrap();
        assert_eq!(
            found,
            vec![
                OtelFinding::Llm {
                    model: Some("claude-opus-5-5".into()),
                    started_ms: 1_764_581_400_000,
                    ended_ms: 1_764_581_403_500,
                    ttft_ms: Some(820),
                    attempts: Some(2),
                    failed: false,
                    error_class: None,
                    output_tokens: Some(30),
                },
                OtelFinding::Tool {
                    span_id: "t1".into(),
                    tool_use_id: "toolu_1".into(),
                },
                OtelFinding::Blocked {
                    parent_span_id: "t1".into(),
                    waited_ms: 5_000,
                },
                OtelFinding::ToolRun {
                    tool_use_id: "toolu_1".into(),
                    run_ms: 450,
                    error_class: Some("ShellError".into()),
                },
            ]
        );
        assert!(
            parse_traces(b"\x0a\x01", &s1).is_err(),
            "protobuf は読まない"
        );
        assert_eq!(parse_traces(b"{}", &s1).unwrap(), vec![]);
        // 別のセッションの resource から来たものは全部読まない。
        let other = parse_traces(body.to_string().as_bytes(), &SessionId("s2".into())).unwrap();
        assert_eq!(other, vec![]);
    }
}
