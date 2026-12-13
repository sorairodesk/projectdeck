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
//! - LLM の呼び出し：`claude_code.llm_request` の最初の応答までの時間・試した回数・失敗の種類を、応答の
//!   ID（`msg_`）の `llm:` のスパンへ。ID がないときは、同じセッションで時刻の近い呼び出しが1つに
//!   決まるときだけ結ぶ（出力のトークンが同じものを先にする）。
//!
//! 中身（プロンプト、コマンド、出力）は Claude Code が既定で伏せており、こちらも読まない。

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use deck_agent::otel::{OtelFinding, TRACE_HEADER, TRACES_PATH, check_trace_header, parse_traces};
use deck_api::{SessionId, SpanDetail};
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
/// ID のない LLM の呼び出しを結ぶとき、Deck のスパンが始まってよい範囲（OTel のスパンの前後）。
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
                                pending.blocked.insert(key, (waited_ms, now));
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
                response_id,
                started_ms,
                ended_ms,
                ttft_ms,
                attempts,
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
            let span_id = match response_id.filter(|id| id.starts_with("msg_")) {
                Some(id) => Some(format!("llm:{id}")),
                None => {
                    let candidates = self.service.llm_spans_between(
                        session,
                        started_ms - LLM_BEFORE_MS,
                        ended_ms + LLM_AFTER_MS,
                    );
                    nearest_llm(&candidates, &taken, started_ms, output_tokens)
                }
            };
            if let Some(span_id) = span_id {
                taken.insert(span_id.clone());
                out.push(record(span_id, detail, None));
            }
        }
        out
    }
}

/// 応答の ID のない LLM の呼び出しを結ぶ先。まだ細かいことのないスパンのうち、出力のトークンが同じ
/// ものが1つに決まればそれ、トークンで決まらなければ候補がちょうど1つのときだけ。迷うときは結ばない。
fn nearest_llm(
    candidates: &[deck_api::TraceSpan],
    taken: &HashSet<String>,
    started_ms: i64,
    output_tokens: Option<u32>,
) -> Option<String> {
    let open: Vec<&deck_api::TraceSpan> = candidates
        .iter()
        .filter(|span| span.detail.is_none() && !taken.contains(&span.span_id))
        .collect();
    let same_tokens: Vec<&&deck_api::TraceSpan> = match output_tokens {
        Some(tokens) if tokens > 0 => open
            .iter()
            .filter(|span| span.tokens.as_ref().is_some_and(|t| t.output == tokens))
            .collect(),
        _ => Vec::new(),
    };
    let pick = match (same_tokens.as_slice(), open.as_slice()) {
        ([only], _) => *only,
        ([], [only]) => only,
        (several, _) if several.len() > 1 => several
            .iter()
            .min_by_key(|span| (span.started_ms - started_ms).abs())?,
        _ => return None,
    };
    Some(pick.span_id.clone())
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
            Some(bytes) => bytes,
            None => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        }
    } else {
        bytes.to_vec()
    };
    let findings = match parse_traces(&bytes) {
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

/// 展開する。上限を超えるか壊れていれば `None`。
fn gunzip(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(bytes)
        .take(OTLP_BODY_MAX as u64 + 1)
        .read_to_end(&mut out)
        .ok()?;
    (out.len() <= OTLP_BODY_MAX).then_some(out)
}

#[cfg(test)]
mod tests {
    use deck_api::{SpanKind, SpanStatus, SpanTokens, Timestamp, TraceSpan};

    use super::*;

    fn llm(id: &str, started_ms: i64, output: u32) -> TraceSpan {
        TraceSpan {
            session: SessionId("s1".into()),
            span_id: id.into(),
            parent_id: None,
            turn_id: None,
            kind: SpanKind::Llm,
            name: "model".into(),
            status: SpanStatus::Ok,
            started_at: Timestamp::from_unix_secs(started_ms / 1000).unwrap(),
            started_ms,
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

    #[test]
    fn an_llm_call_without_an_id_joins_only_when_one_span_fits() {
        let none = HashSet::new();
        let a = llm("llm:msg_a", 10_000, 30);
        let b = llm("llm:msg_b", 11_000, 40);
        // トークンで1つに決まる。
        assert_eq!(
            nearest_llm(&[a.clone(), b.clone()], &none, 10_500, Some(40)),
            Some("llm:msg_b".into())
        );
        // トークンで決まらず、候補が2つなら結ばない。
        assert_eq!(
            nearest_llm(&[a.clone(), b.clone()], &none, 10_500, Some(7)),
            None
        );
        assert_eq!(
            nearest_llm(&[a.clone(), b.clone()], &none, 10_500, None),
            None
        );
        // 候補が1つなら結ぶ。もう結んだもの、細かいことのあるものは候補にしない。
        assert_eq!(
            nearest_llm(std::slice::from_ref(&a), &none, 10_500, None),
            Some("llm:msg_a".into())
        );
        let taken = HashSet::from(["llm:msg_a".to_string()]);
        assert_eq!(
            nearest_llm(&[a.clone(), b.clone()], &taken, 10_500, None),
            Some("llm:msg_b".into())
        );
        let mut detailed = b.clone();
        detailed.detail = Some(SpanDetail::default());
        assert_eq!(nearest_llm(&[a, detailed], &taken, 10_500, None), None);
    }

    #[test]
    fn gunzip_stops_at_the_limit() {
        use std::io::Write;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(b"{}").unwrap();
        assert_eq!(gunzip(&encoder.finish().unwrap()), Some(b"{}".to_vec()));
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&vec![b' '; OTLP_BODY_MAX + 1]).unwrap();
        assert_eq!(gunzip(&encoder.finish().unwrap()), None);
        assert_eq!(gunzip(b"not gzip"), None);
    }
}
