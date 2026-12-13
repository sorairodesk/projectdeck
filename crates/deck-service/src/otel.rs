//! Claude Code 自身のトレース（OpenTelemetry、お試し版）の受け口（#524）。
//!
//! サービスの PC で起動した `claude` だけが送るので、画面の API と MCP とは別に loopback で待ち受ける
//! （`POST /v1/traces`、OTLP の `http/json`）。送り先とセッションごとの鍵は起動のときに環境変数で渡し
//! （[`deck_agent::otel`]）、鍵の合わない送り手は断る。protobuf は受けない（415）。
//!
//! 受けたスパンは、deck-agent が CLI の出力から作ったスパン（#160）への細かいことにして書く。
//!
//! - ツール：`claude_code.tool.execution` の長さ（実際に動いた時間）と失敗の種類を、ツールの呼び出しの
//!   ID のスパンへ。`claude_code.tool.blocked_on_user` の長さ（権限の確認で待った時間）は、親の
//!   `claude_code.tool` の呼び出しの ID のスパンへ。子が親より先に届くので、少しのあいだ覚えておく。
//! - LLM の呼び出し：`claude_code.llm_request` の最初の応答までの時間・試した回数・失敗の種類を、
//!   同じセッションの、時刻が近くモデルと成否の同じ `llm:` のスパンへ。それが1つに決まるとき（出力の
//!   トークンが同じものが1つならそれ）だけ結び、迷うときは結ばない。トレースの応答の ID は要求の ID
//!   （`req_`）で、Deck のスパンの `msg_` とは突き合わせられない。サブエージェントの呼び出しは結ばない。
//! - セッションの中で動かした別の `claude` は環境変数を受け継いで同じ鍵で送るので、Claude Code の
//!   セッションの ID（`session.id`）が違うスパンは読まない（[`parse_traces`]）。
//!
//! 中身（プロンプト、コマンド、出力）は Claude Code が既定で伏せており、こちらも読まない。
//!
//! 既定で受ける。止めるときは、設定のファイルの隣に空のファイル [`AGENT_TRACES_OFF_FILE`] を置く。
//! 設定の欄にしないのは、前の版が設定の知らない欄を受け付けない（`deny_unknown_fields`）ため。
//! 別のファイルなら、置いたままでも前の版に戻せる（前の版はこのファイルを読まない）。

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use deck_agent::otel::{OtelFinding, TRACE_HEADER, TRACES_PATH, check_trace_header, parse_traces};
use deck_api::{SessionId, SpanDetail, SpanStatus};
use deck_store::SpanDetailRecord;

use crate::Service;
use crate::limits::{BodyError, read_limited};
use crate::service::lock;

/// 本文の上限（展開したあとも同じ）。既定の書き出しは1回に 512 スパンまでで、1スパンは数 KiB。
const OTLP_BODY_MAX: usize = 4 * 1024 * 1024;
/// 子のスパン（権限の待ち）を、親（ツールの呼び出し）が届くまで覚えておく時間。
const PENDING_FOR: Duration = Duration::from_secs(10 * 60);
/// 覚えておく数の上限。超えたら古いものから忘れる。
const PENDING_MAX: usize = 10_000;
/// LLM の呼び出しを結ぶとき、Deck のスパンが始まってよい範囲（OTel のスパンの前後）。
const LLM_BEFORE_MS: i64 = 2_000;
const LLM_AFTER_MS: i64 = 5_000;

/// 受け口。鍵の秘密と、親を待っている子のスパンを持つ。
pub struct TraceReceiver {
    service: Arc<Service>,
    secret: Vec<u8>,
    pending: Mutex<Pending>,
}

/// 親のスパンと子のスパンの、届いた順の差を埋める。キーは（セッション、OTel のスパンの ID）。
#[derive(Default)]
struct Pending {
    /// ツールの呼び出しのスパン → 呼び出しの ID。
    tools: HashMap<(SessionId, String), (String, Instant)>,
    /// 親のツールのスパン → 権限の確認で待った長さ。
    blocked: HashMap<(SessionId, String), (u32, Instant)>,
}

impl Pending {
    fn forget_old(&mut self, now: Instant) {
        self.tools
            .retain(|_, (_, at)| now.duration_since(*at) < PENDING_FOR);
        self.blocked
            .retain(|_, (_, at)| now.duration_since(*at) < PENDING_FOR);
        trim(&mut self.tools, |(_, at)| *at);
        trim(&mut self.blocked, |(_, at)| *at);
    }
}

fn trim<K: Clone + Eq + std::hash::Hash, V>(map: &mut HashMap<K, V>, at: impl Fn(&V) -> Instant) {
    if map.len() <= PENDING_MAX {
        return;
    }
    let mut keys: Vec<(Instant, K)> = map.iter().map(|(k, v)| (at(v), k.clone())).collect();
    keys.sort_by_key(|(at, _)| *at);
    for (_, key) in keys.into_iter().take(map.len() - PENDING_MAX) {
        map.remove(&key);
    }
}

/// 設定のファイルの隣にあれば、Claude Code 自身のトレースを受けない（`claude` に送り先を渡さない）。
pub const AGENT_TRACES_OFF_FILE: &str = "agent-traces-off";

/// Claude Code 自身のトレースを受けるか。設定のファイル（`config_path`）の隣に
/// [`AGENT_TRACES_OFF_FILE`] がなければ受ける。
pub fn agent_traces_enabled(config_path: &Path) -> bool {
    !config_path.with_file_name(AGENT_TRACES_OFF_FILE).exists()
}

/// 鍵の秘密を作る。サービスを起動するたびに作り直す。
pub fn new_trace_secret() -> std::io::Result<Vec<u8>> {
    let mut bytes = vec![0u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes)
}

impl TraceReceiver {
    pub fn new(service: Arc<Service>, secret: Vec<u8>) -> Arc<Self> {
        Arc::new(Self {
            service,
            secret,
            pending: Mutex::new(Pending::default()),
        })
    }

    /// 受けたものを細かいことにして書く。
    fn record(&self, session: &SessionId, findings: Vec<OtelFinding>) {
        let records = self.records(session, findings, Instant::now());
        self.service.record_span_details(&records);
    }

    fn records(
        &self,
        session: &SessionId,
        findings: Vec<OtelFinding>,
        now: Instant,
    ) -> Vec<SpanDetailRecord> {
        let received_ms = self.service.now_ms();
        let record =
            |span_id: String, detail: SpanDetail, waited_ms: Option<u32>| SpanDetailRecord {
                session: session.clone(),
                span_id,
                detail,
                waited_ms,
                received_ms,
            };
        let mut out = Vec::new();
        let mut llm = Vec::new();
        {
            let mut pending = lock(&self.pending);
            pending.forget_old(now);
            // 親を先に覚え、同じ本文の子もつなげる。
            for finding in &findings {
                if let OtelFinding::Tool {
                    span_id,
                    tool_use_id,
                } = finding
                {
                    let key = (session.clone(), span_id.clone());
                    if let Some((waited, _)) = pending.blocked.remove(&key) {
                        out.push(record(
                            tool_use_id.clone(),
                            SpanDetail::default(),
                            Some(waited),
                        ));
                    } else {
                        pending.tools.insert(key, (tool_use_id.clone(), now));
                    }
                }
            }
            for finding in findings {
                match finding {
                    OtelFinding::Tool { .. } => {}
                    OtelFinding::Blocked {
                        parent_span_id,
                        waited_ms,
                    } => {
                        let key = (session.clone(), parent_span_id);
                        match pending.tools.remove(&key) {
                            Some((tool_use_id, _)) => out.push(record(
                                tool_use_id,
                                SpanDetail::default(),
                                Some(waited_ms),
                            )),
                            None => {
                                // 1つのツールで何度か聞かれたら、待った長さを足す（Deck の測り方と同じ）。
                                let entry = pending.blocked.entry(key).or_insert((0, now));
                                entry.0 = entry.0.saturating_add(waited_ms);
                                entry.1 = now;
                            }
                        }
                    }
                    OtelFinding::ToolRun {
                        tool_use_id,
                        run_ms,
                        error_class,
                    } => out.push(record(
                        tool_use_id,
                        SpanDetail {
                            run_ms: Some(run_ms),
                            error_class,
                            ..SpanDetail::default()
                        },
                        None,
                    )),
                    llm_finding @ OtelFinding::Llm { .. } => llm.push(llm_finding),
                }
            }
        }
        let mut taken = HashSet::new();
        for finding in llm {
            let OtelFinding::Llm {
                model,
                started_ms,
                ended_ms,
                ttft_ms,
                attempts,
                failed,
                error_class,
                output_tokens,
            } = finding
            else {
                continue;
            };
            let detail = SpanDetail {
                ttft_ms,
                attempts,
                error_class,
                run_ms: None,
            };
            if detail == SpanDetail::default() {
                continue;
            }
            let candidates = self.service.llm_spans_between(
                session,
                started_ms - LLM_BEFORE_MS,
                ended_ms + LLM_AFTER_MS,
            );
            let call = LlmCall {
                model: model.as_deref(),
                failed,
                output_tokens,
            };
            if let Some(span_id) = matching_llm(&candidates, &taken, &call) {
                taken.insert(span_id.clone());
                out.push(record(span_id, detail, None));
            }
        }
        out
    }
}

/// 結ぶ先を探す LLM の呼び出し。
struct LlmCall<'a> {
    model: Option<&'a str>,
    failed: bool,
    output_tokens: Option<u32>,
}

/// LLM の呼び出しを結ぶ先。まだ細かいことがなく、モデルと成否の同じスパンのうち、出力のトークンが
/// 同じものがちょうど1つならそれ、そうでなければ候補がちょうど1つのときだけ。迷うときは結ばない。
fn matching_llm(
    candidates: &[deck_api::TraceSpan],
    taken: &HashSet<String>,
    call: &LlmCall<'_>,
) -> Option<String> {
    let open: Vec<&deck_api::TraceSpan> = candidates
        .iter()
        .filter(|span| span.detail.is_none() && !taken.contains(&span.span_id))
        .filter(|span| call.model.is_none_or(|model| same_model(model, &span.name)))
        .filter(|span| (span.status == SpanStatus::Error) == call.failed)
        .collect();
    let same_tokens: Vec<&deck_api::TraceSpan> = match call.output_tokens {
        Some(tokens) if tokens > 0 => open
            .iter()
            .copied()
            .filter(|span| span.tokens.as_ref().is_some_and(|t| t.output == tokens))
            .collect(),
        _ => Vec::new(),
    };
    let pick = match (same_tokens.as_slice(), open.as_slice()) {
        ([only], _) | (_, [only]) => *only,
        _ => return None,
    };
    Some(pick.span_id.clone())
}

/// 同じモデルか。`claude-opus-5-5[1m]` のような添え書きは比べない。
fn same_model(a: &str, b: &str) -> bool {
    let base = |model: &str| model.split('[').next().unwrap_or(model).trim().to_string();
    base(a) == base(b)
}

/// 受け口の router。
pub fn trace_router(receiver: Arc<TraceReceiver>) -> Router {
    Router::new()
        .route(TRACES_PATH, post(handle))
        .fallback(|| async { StatusCode::NOT_FOUND })
        .layer(axum::extract::DefaultBodyLimit::max(OTLP_BODY_MAX))
        .with_state(receiver)
}

async fn handle(
    State(receiver): State<Arc<TraceReceiver>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    // ブラウザーから送らせない（loopback でも、開いているページは届く）。
    if headers.contains_key(header::ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(session) = headers
        .get(TRACE_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| check_trace_header(&receiver.secret, value))
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if content_type.contains("protobuf") {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    let bytes = match read_limited(body, &headers, OTLP_BODY_MAX).await {
        Ok(bytes) => bytes,
        Err(BodyError::TooLarge) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
    };
    let gzip = headers
        .get(header::CONTENT_ENCODING)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("gzip"));
    let bytes = if gzip {
        match gunzip(&bytes) {
            Ok(bytes) => bytes,
            Err(status) => return status.into_response(),
        }
    } else {
        bytes.to_vec()
    };
    let findings = match parse_traces(&bytes, &session) {
        Ok(findings) => findings,
        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
    };
    let result = tokio::task::spawn_blocking(move || receiver.record(&session, findings)).await;
    if result.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    // OTLP/HTTP の成功の応答（`ExportTraceServiceResponse`、部分的な失敗なし）。
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        "{}",
    )
        .into_response()
}

/// 展開する。上限を超えれば 413、壊れていれば 400。
fn gunzip(bytes: &[u8]) -> Result<Vec<u8>, StatusCode> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(bytes)
        .take(OTLP_BODY_MAX as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    if out.len() > OTLP_BODY_MAX {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use deck_api::{SpanKind, SpanTokens, Timestamp, TraceSpan};

    use super::*;

    fn llm(id: &str, model: &str, status: SpanStatus, output: u32) -> TraceSpan {
        TraceSpan {
            session: SessionId("s1".into()),
            span_id: id.into(),
            parent_id: None,
            turn_id: None,
            kind: SpanKind::Llm,
            name: model.into(),
            status,
            started_at: Timestamp::from_unix_secs(10).unwrap(),
            started_ms: 10_000,
            duration_ms: Some(1_000),
            tokens: Some(SpanTokens {
                input: 1,
                output,
                cache_read: 0,
            }),
            waited_ms: None,
            error: None,
            detail: None,
        }
    }

    fn call(model: Option<&str>, failed: bool, output_tokens: Option<u32>) -> LlmCall<'_> {
        LlmCall {
            model,
            failed,
            output_tokens,
        }
    }

    #[test]
    fn an_llm_call_joins_only_the_one_span_that_fits() {
        let none = HashSet::new();
        let opus = "claude-opus-5-5";
        let a = llm("llm:msg_a", opus, SpanStatus::Ok, 30);
        let b = llm("llm:msg_b", opus, SpanStatus::Ok, 40);
        let both = [a.clone(), b.clone()];
        // トークンで1つに決まる。
        assert_eq!(
            matching_llm(&both, &none, &call(Some(opus), false, Some(40))),
            Some("llm:msg_b".into())
        );
        // トークンで決まらず、候補が2つなら結ばない。
        assert_eq!(
            matching_llm(&both, &none, &call(Some(opus), false, Some(7))),
            None
        );
        assert_eq!(matching_llm(&both, &none, &call(None, false, None)), None);
        // 候補が1つなら結ぶ。添え書きのあるモデルも同じモデル。
        let only_a = std::slice::from_ref(&a);
        assert_eq!(
            matching_llm(
                only_a,
                &none,
                &call(Some("claude-opus-5-5[1m]"), false, None)
            ),
            Some("llm:msg_a".into())
        );
        // モデルの違う呼び出し（ツールの中の要約など）は結ばない。
        assert_eq!(
            matching_llm(only_a, &none, &call(Some("claude-haiku-5-5"), false, None)),
            None
        );
        // 失敗した呼び出しは失敗したスパンにだけ、成功した呼び出しは成功したスパンにだけ結ぶ。
        let mixed = [a.clone(), llm("llm:msg_f", opus, SpanStatus::Error, 0)];
        assert_eq!(
            matching_llm(&mixed, &none, &call(Some(opus), true, None)),
            Some("llm:msg_f".into())
        );
        assert_eq!(
            matching_llm(&mixed, &none, &call(Some(opus), false, None)),
            Some("llm:msg_a".into())
        );
        // もう結んだもの、細かいことのあるものは候補にしない。
        let taken = HashSet::from(["llm:msg_a".to_string()]);
        assert_eq!(
            matching_llm(&both, &taken, &call(Some(opus), false, None)),
            Some("llm:msg_b".into())
        );
        let mut detailed = b;
        detailed.detail = Some(SpanDetail::default());
        assert_eq!(
            matching_llm(&[a, detailed], &taken, &call(Some(opus), false, None)),
            None
        );
    }

    #[test]
    fn a_file_next_to_the_config_turns_traces_off() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.json");
        assert!(agent_traces_enabled(&config));
        std::fs::write(dir.path().join(AGENT_TRACES_OFF_FILE), "").unwrap();
        assert!(!agent_traces_enabled(&config));
    }

    #[test]
    fn gunzip_stops_at_the_limit_and_refuses_broken_input() {
        use std::io::Write;
        let gzip = |bytes: &[u8]| {
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(bytes).unwrap();
            encoder.finish().unwrap()
        };
        assert_eq!(gunzip(&gzip(b"{}")), Ok(b"{}".to_vec()));
        assert_eq!(
            gunzip(&gzip(&vec![b' '; OTLP_BODY_MAX + 1])),
            Err(StatusCode::PAYLOAD_TOO_LARGE)
        );
        assert_eq!(gunzip(b"not gzip"), Err(StatusCode::BAD_REQUEST));
    }
}
