//! ブラウザの fetch と EventSource でサービス（同じオリジンの `/v2/…`）を呼ぶ層。
//!
//! 状態の持ち方は知らない。取って返す、または出来事を渡すだけ。

use deck_api::{ApiError, Detail, EventEnvelope, IdempotencyKey, Rev, SCREEN_HEADER, StateRoute};
use serde::Serialize;
use serde::de::DeserializeOwned;
use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use web_sys::{AbortSignal, EventSource, Headers, MessageEvent, Request, RequestInit, Response};

use crate::base::ClientError;
use crate::deck;

mod attention;
mod bot_control;
mod cloud;
mod codex;
mod devices;
mod dot;
mod idea_judgments;
mod ideas;
mod limit_resume;
mod measurement;
mod merge_queue;
mod overnight;
mod preview;
mod project_registry;
mod projects;
mod releases;
mod reports;
mod schedules;
mod screen_photos;
mod search_log;
mod send_queue;
mod sessions;
mod settings;
mod state;
mod terminals;
mod threads;
mod tracks;
mod ui_pick;
mod vault;

pub use attention::*;
pub use bot_control::*;
pub use cloud::*;
pub use codex::*;
pub use devices::*;
pub use dot::*;
pub use idea_judgments::*;
pub use ideas::*;
pub use limit_resume::*;
pub use measurement::*;
pub use merge_queue::*;
pub use overnight::*;
pub use preview::*;
pub use project_registry::*;
pub use projects::*;
pub use releases::*;
pub use reports::*;
pub use schedules::*;
pub use screen_photos::*;
pub use search_log::*;
pub use send_queue::*;
pub use sessions::*;
pub use settings::*;
pub use state::*;
pub use terminals::*;
pub use threads::*;
pub use tracks::*;
pub use ui_pick::*;
pub use vault::*;

const REQUEST_TIMEOUT_MS: u32 = 30_000;

fn offline(error: JsValue) -> ClientError {
    ClientError::Offline(
        error
            .as_string()
            .or_else(|| {
                js_sys::Reflect::get(&error, &"message".into())
                    .ok()?
                    .as_string()
            })
            .unwrap_or_else(|| "通信に失敗した".to_owned()),
    )
}

/// 時間の上限を付けない。動画の取得は30秒では足りないことがある。
const NO_TIMEOUT: Option<u32> = None;

/// 応答（HTTP の失敗は、本文を [`ApiError`] として読んで返す）。
async fn send(
    method: &str,
    path: &str,
    json_body: Option<String>,
    timeout_ms: Option<u32>,
) -> Result<Response, ClientError> {
    send_with(method, path, json_body, timeout_ms, false).await
}

/// [`send`] に `keepalive` を付けられるもの。`keepalive` の要求は、送っている途中でページが閉じられたり
/// 捨てられたりしても、ブラウザが送り終える（本文は 64 KB まで）。
async fn send_with(
    method: &str,
    path: &str,
    json_body: Option<String>,
    timeout_ms: Option<u32>,
    keepalive: bool,
) -> Result<Response, ClientError> {
    let init = RequestInit::new();
    init.set_method(method);
    // web-sys の RequestInit には `keepalive` の setter がないので、欄を直接書く。
    if keepalive {
        js_sys::Reflect::set(&init, &"keepalive".into(), &JsValue::TRUE).map_err(offline)?;
    }
    if let Some(ms) = timeout_ms {
        init.set_signal(Some(&AbortSignal::timeout_with_u32(ms)));
    }
    if let Some(body) = json_body {
        let headers = Headers::new().map_err(offline)?;
        headers
            .set("content-type", "application/json")
            .map_err(offline)?;
        init.set_headers(&headers);
        init.set_body(&JsValue::from_str(&body));
    }
    fetch(path, &init).await
}

/// 組み立てた要求を送る。HTTP の失敗の読み方は [`send`] と同じ。
async fn fetch(path: &str, init: &RequestInit) -> Result<Response, ClientError> {
    let request = Request::new_with_str_and_init(path, init).map_err(offline)?;
    let window = web_sys::window().ok_or_else(|| ClientError::Offline("window がない".into()))?;
    let response: Response = JsFuture::from(window.fetch_with_request(&request))
        .await
        .map_err(offline)?
        .dyn_into()
        .map_err(offline)?;
    if response.ok() {
        return Ok(response);
    }
    // サービスがトークンを求めている（`api_token_file`）。トークンを入れる画面へ移る。
    if response.status() == 401 {
        let _ = window.location().set_href(deck_api::LOGIN_PATH);
    }
    let text = response_text(&response).await?;
    Err(match serde_json::from_str::<ApiError>(&text) {
        Ok(error) => ClientError::Api(error),
        Err(_) => ClientError::Offline(format!("HTTP {}", response.status())),
    })
}

async fn response_text(response: &Response) -> Result<String, ClientError> {
    Ok(JsFuture::from(response.text().map_err(offline)?)
        .await
        .map_err(offline)?
        .as_string()
        .unwrap_or_default())
}

async fn json_call<T: DeserializeOwned>(
    method: &str,
    path: &str,
    body: Option<String>,
) -> Result<T, ClientError> {
    json_call_within(method, path, body, REQUEST_TIMEOUT_MS).await
}

/// [`json_call`] の時間の上限を変えたもの。
async fn json_call_within<T: DeserializeOwned>(
    method: &str,
    path: &str,
    body: Option<String>,
    timeout_ms: u32,
) -> Result<T, ClientError> {
    let response = send(method, path, body, Some(timeout_ms)).await?;
    decode(&response).await
}

/// [`json_call`] を `keepalive` で送るもの（[`send_with`]）。ページを閉じる間際の送信に使う。
async fn json_call_keepalive<T: DeserializeOwned>(
    method: &str,
    path: &str,
    body: Option<String>,
) -> Result<T, ClientError> {
    let response = send_with(method, path, body, Some(REQUEST_TIMEOUT_MS), true).await?;
    decode(&response).await
}

/// 画面の表示時間を送る（`POST /v2/perf`、#243）。画面が隠れる間際にも送るので `keepalive` にする
/// （本文は最大でも 10 KB ほどで、上限の 64 KB に遠い）。応答の本文はない。
pub async fn send_perf(batch: &deck_api::PerfBatch) -> Result<(), ClientError> {
    send_with(
        "POST",
        deck_api::PERF_PATH,
        Some(json_text(batch)?),
        Some(REQUEST_TIMEOUT_MS),
        true,
    )
    .await
    .map(|_| ())
}

/// 表示の速さの記録を、操作ごとにまとめて読む（#243）。
pub async fn fetch_perf(days: u32) -> Result<deck_api::PerfReport, ClientError> {
    json_call("GET", &crate::perf_budget::api_path(days), None).await
}

/// 検索の質の集計（直近 `days` 日）。
pub async fn fetch_search_stats(days: u32) -> Result<deck_api::SearchStats, ClientError> {
    json_call("GET", &crate::search_stats::api_path(days), None).await
}

/// Deck の画面からだと分かる見出し（[`SCREEN_HEADER`]）を付けて呼ぶ。本文があれば `POST`、なければ `GET`。
/// サービスは、この印のある要求だけを人のものとみなす。`screen` は口ごとに決まった値。
async fn screen_call<T: DeserializeOwned>(
    path: &str,
    screen: &str,
    body: Option<String>,
) -> Result<T, ClientError> {
    screen_call_within(path, screen, body, REQUEST_TIMEOUT_MS).await
}

async fn screen_call_within<T: DeserializeOwned>(
    path: &str,
    screen: &str,
    body: Option<String>,
    timeout_ms: u32,
) -> Result<T, ClientError> {
    let method = if body.is_some() { "POST" } else { "GET" };
    screen_send(method, path, screen, body, timeout_ms).await
}

/// [`screen_call`] の、メソッドも選べる形。
async fn screen_send<T: DeserializeOwned>(
    method: &str,
    path: &str,
    screen: &str,
    body: Option<String>,
    timeout_ms: u32,
) -> Result<T, ClientError> {
    let headers = Headers::new().map_err(offline)?;
    headers.set(SCREEN_HEADER, screen).map_err(offline)?;
    let init = RequestInit::new();
    init.set_method(method);
    init.set_signal(Some(&AbortSignal::timeout_with_u32(timeout_ms)));
    if let Some(body) = body {
        headers
            .set("content-type", "application/json")
            .map_err(offline)?;
        init.set_body(&JsValue::from_str(&body));
    }
    init.set_headers(&headers);
    decode(&fetch(path, &init).await?).await
}

async fn decode<T: DeserializeOwned>(response: &Response) -> Result<T, ClientError> {
    decode_text(&response_text(response).await?)
}

fn decode_text<T: DeserializeOwned>(text: &str) -> Result<T, ClientError> {
    serde_json::from_str(text).map_err(|error| ClientError::Decode(error.to_string()))
}

pub fn json_text<T: Serialize>(value: &T) -> Result<String, ClientError> {
    serde_json::to_string(value).map_err(|error| ClientError::Decode(error.to_string()))
}

/// 二重に実行しないための鍵（`idempotency_key`）。同じ要求の再送には、同じ鍵を使い回す
/// （[`crate::base::RetryKey`]）。`crypto.randomUUID` は https でないと使えないので、時刻と乱数で作る。
pub fn new_key() -> IdempotencyKey {
    IdempotencyKey(format!(
        "web-{}-{:x}",
        js_sys::Date::now() as u64,
        (js_sys::Math::random() * f64::from(u32::MAX)) as u32
    ))
}

/// 出来事のストリームで起きたこと。
pub enum StreamNotice {
    /// つながった（つなぎ直しを含む）。
    Open,
    /// 出来事が1件届いた。読んだものと、届いた文字列。
    Event(Box<EventEnvelope>, String),
    /// つながっている印（`event: ping`）が届いた。
    Alive,
    /// 切れた。`closed` が真ならブラウザはつなぎ直さない。
    Error { closed: bool },
}

/// 開いているストリーム。捨てると閉じる。
pub struct Stream {
    source: EventSource,
    _on_open: Closure<dyn FnMut(web_sys::Event)>,
    _on_message: Closure<dyn FnMut(MessageEvent)>,
    _on_ping: Closure<dyn FnMut(web_sys::Event)>,
    _on_error: Closure<dyn FnMut(web_sys::Event)>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.source.close();
    }
}

/// `detail` の値。`Summary` は途中経過の文字を送らせず、ツールの入出力を先頭だけにする。
fn detail_param(detail: Detail) -> &'static str {
    match detail {
        Detail::Summary => "summary",
        Detail::Full => "full",
    }
}

/// `since` の続きの出来事を受ける（`GET /v2/events?since=…&detail=…&ping=true`）。
/// つなぎ直しは、ブラウザが `Last-Event-ID` を付けて行う（`detail` は URL に残る）。
/// `ping=true` で、サービスは決まった間隔で `event: ping` を送る。黙って死んだ接続に気づくのに使う。
pub fn open_stream(
    since: Rev,
    detail: Detail,
    notify: impl Fn(StreamNotice) + Clone + 'static,
) -> Result<Stream, ClientError> {
    let url = format!(
        "{}?since={}&detail={}&ping=true",
        StateRoute::StreamEvents.path(),
        since.0,
        detail_param(detail)
    );
    let source = EventSource::new(&url).map_err(offline)?;

    let on_open = {
        let notify = notify.clone();
        Closure::<dyn FnMut(web_sys::Event)>::new(move |_| notify(StreamNotice::Open))
    };
    source.set_onopen(Some(on_open.as_ref().unchecked_ref()));

    let on_message = {
        let notify = notify.clone();
        Closure::<dyn FnMut(MessageEvent)>::new(move |message: MessageEvent| {
            // 知らない種類の出来事は読み飛ばす。
            if let Some(text) = message.data().as_string()
                && let Some(event) = deck::parse_event(&text)
            {
                notify(StreamNotice::Event(Box::new(event), text));
            }
        })
    };
    source.set_onmessage(Some(on_message.as_ref().unchecked_ref()));

    let on_ping = {
        let notify = notify.clone();
        Closure::<dyn FnMut(web_sys::Event)>::new(move |_| notify(StreamNotice::Alive))
    };
    source
        .add_event_listener_with_callback("ping", on_ping.as_ref().unchecked_ref())
        .map_err(offline)?;

    let on_error = {
        let handle = source.clone();
        Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            notify(StreamNotice::Error {
                closed: handle.ready_state() == EventSource::CLOSED,
            });
        })
    };
    source.set_onerror(Some(on_error.as_ref().unchecked_ref()));

    Ok(Stream {
        source,
        _on_open: on_open,
        _on_message: on_message,
        _on_ping: on_ping,
        _on_error: on_error,
    })
}

/// 指定のミリ秒だけ待つ。
pub async fn sleep(ms: i32) {
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        if let Some(window) = web_sys::window() {
            let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
        }
    });
    let _ = JsFuture::from(promise).await;
}
