//! ブラウザで動かす部分。fetch と EventSource の [`DeckClient`] と、起動の入口。
//!
//! サービスは同じオリジン（`/v2/…`）にあるものとする。

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use deck_api::{ApiError, ApiErrorKind, IdempotencyKey, Method, Timestamp};
use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{AbortSignal, EventSource, MessageEvent, Request, RequestInit, Response};

use crate::ui::{DeckApp, Env, View, theme};
use crate::wire::{self, HttpRequest};
use crate::{ClientError, ClientRequest, ClientResponse, DeckClient, RequestId};

const REQUEST_TIMEOUT_MS: u32 = 30_000;

type Reply = (RequestId, Result<ClientResponse, ClientError>);
type Inbox = Rc<RefCell<VecDeque<Reply>>>;

struct Stream {
    source: EventSource,
    _on_message: Closure<dyn FnMut(MessageEvent)>,
    _on_error: Closure<dyn FnMut(web_sys::Event)>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.source.close();
    }
}

struct FetchClient {
    context: egui::Context,
    inbox: Inbox,
    next: u32,
    stream: Option<Stream>,
}

impl FetchClient {
    fn subscribe(&mut self, id: RequestId, request: &ClientRequest) {
        let Ok(source) = EventSource::new(&wire::build(request).path) else {
            self.inbox.borrow_mut().push_back((
                id,
                Err(ClientError::Api(ApiError {
                    hint: None,
                    kind: ApiErrorKind::Internal,
                    message: "出来事のストリームを開けません".to_owned(),
                    approval_kind: None,
                })),
            ));
            return;
        };
        let (inbox, context) = (self.inbox.clone(), self.context.clone());
        let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |message: MessageEvent| {
            let Some(event) = message
                .data()
                .as_string()
                .and_then(|d| wire::parse_event(&d))
            else {
                return;
            };
            inbox
                .borrow_mut()
                .push_back((id, Ok(ClientResponse::Event(Box::new(event)))));
            context.request_repaint();
        });
        source.set_onmessage(Some(on_message.as_ref().unchecked_ref()));

        let (inbox, context) = (self.inbox.clone(), self.context.clone());
        let handle = source.clone();
        let on_error = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            // CLOSED はブラウザがつなぎ直さない失敗。それ以外は自動でつなぎ直す。
            let error = if handle.ready_state() == EventSource::CLOSED {
                ClientError::Api(ApiError {
                    hint: None,
                    kind: ApiErrorKind::Upstream,
                    message: "出来事のストリームが終了しました".to_owned(),
                    approval_kind: None,
                })
            } else {
                ClientError::Offline("出来事のストリームが切れました".to_owned())
            };
            inbox.borrow_mut().push_back((id, Err(error)));
            context.request_repaint();
        });
        source.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        self.stream = Some(Stream {
            source,
            _on_message: on_message,
            _on_error: on_error,
        });
    }
}

impl DeckClient for FetchClient {
    fn send(&mut self, request: ClientRequest) -> RequestId {
        self.next += 1;
        let id = RequestId(self.next);
        if matches!(request, ClientRequest::Subscribe { .. }) {
            self.subscribe(id, &request);
        } else {
            let (inbox, context) = (self.inbox.clone(), self.context.clone());
            spawn_local(async move {
                let result = once(&request).await;
                inbox.borrow_mut().push_back((id, result));
                context.request_repaint();
            });
        }
        id
    }

    fn poll(&mut self) -> Option<Reply> {
        self.inbox.borrow_mut().pop_front()
    }
}

fn offline(error: JsValue) -> ClientError {
    ClientError::Offline(format!("{error:?}"))
}

async fn once(request: &ClientRequest) -> Result<ClientResponse, ClientError> {
    let HttpRequest {
        method,
        path,
        headers,
        body,
    } = wire::build(request);
    let init = RequestInit::new();
    init.set_method(match method {
        Method::Get => "GET",
        Method::Post => "POST",
        Method::Put => "PUT",
    });
    init.set_signal(Some(&AbortSignal::timeout_with_u32(REQUEST_TIMEOUT_MS)));
    if let Some(body) = body {
        init.set_body(&JsValue::from_str(&body));
    }
    let js_request = Request::new_with_str_and_init(&path, &init).map_err(offline)?;
    for (name, value) in headers {
        js_request.headers().set(name, &value).map_err(offline)?;
    }
    let window = web_sys::window().ok_or_else(|| ClientError::Offline("window がない".into()))?;
    let response: Response = JsFuture::from(window.fetch_with_request(&js_request))
        .await
        .map_err(offline)?
        .dyn_into()
        .map_err(offline)?;
    // アイコンは画像なので、本文は文字にせずバイト列で受ける。
    let buffer = JsFuture::from(response.array_buffer().map_err(offline)?)
        .await
        .map_err(offline)?;
    let bytes = js_sys::Uint8Array::new(&buffer).to_vec();
    wire::parse(request, response.status(), &bytes)
}

fn now() -> Timestamp {
    Timestamp::from_unix_secs((js_sys::Date::now() / 1000.0) as i64)
        .expect("ブラウザの時刻は RFC 3339 の範囲内")
}

fn env() -> Env {
    // getTimezoneOffset は「UTC − 地域の時刻」を分で返す。
    let offset = -(js_sys::Date::new_0().get_timezone_offset() as i64) * 60;
    // crypto.randomUUID は HTTP（Tailscale のアドレス）では使えないので、時刻と乱数で作る。
    let mut count = 0u32;
    Env {
        now: Box::new(now),
        utc_offset_secs: offset,
        new_key: Box::new(move || {
            count += 1;
            IdempotencyKey(format!(
                "web-{}-{count}-{:08x}",
                js_sys::Date::now() as u64,
                (js_sys::Math::random() * f64::from(u32::MAX)) as u32
            ))
        }),
    }
}

struct App<C> {
    deck: DeckApp<C>,
}

impl<C: DeckClient> eframe::App for App<C> {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        self.deck.ui(ui);
    }
}

/// URL の `?` の後ろにある `name=value` の値。値がなければ空文字。
fn query(search: &str, name: &str) -> Option<String> {
    search.trim_start_matches('?').split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        (key == name).then(|| value.to_owned())
    })
}

fn configure<C: DeckClient>(context: &egui::Context, search: &str, app: &mut DeckApp<C>) {
    theme::install(context);
    // 既定は暗い配色。
    if query(search, "theme").as_deref() == Some("light") {
        context.set_theme(egui::Theme::Light);
    }
    app.state.view = match query(search, "view").as_deref() {
        Some("reading") => View::Reading,
        Some("attention") => View::Attention,
        _ => View::Deck,
    };
}

async fn run(canvas: web_sys::HtmlCanvasElement, search: String) -> Result<(), JsValue> {
    let options = eframe::WebOptions::default();
    let runner = eframe::WebRunner::new();
    #[cfg(feature = "demo")]
    if query(&search, "demo").is_some() {
        return runner
            .start(
                canvas,
                options,
                Box::new(move |cc| {
                    let mut deck = DeckApp::new(crate::demo::DemoClient::new(now), env());
                    deck.banner = Some("見本のデータです（実在しません）");
                    configure(&cc.egui_ctx, &search, &mut deck);
                    if query(&search, "view").as_deref() == Some("reading") {
                        deck.open_work(crate::demo::reading_work());
                    }
                    Ok(Box::new(App { deck }))
                }),
            )
            .await;
    }
    runner
        .start(
            canvas,
            options,
            Box::new(move |cc| {
                let client = FetchClient {
                    context: cc.egui_ctx.clone(),
                    inbox: Inbox::default(),
                    next: 0,
                    stream: None,
                };
                let mut deck = DeckApp::new(client, env());
                configure(&cc.egui_ctx, &search, &mut deck);
                Ok(Box::new(App { deck }))
            }),
        )
        .await
}

#[wasm_bindgen(start)]
pub fn start() {
    let Some(window) = web_sys::window() else {
        return;
    };
    let Some(canvas) = window
        .document()
        .and_then(|d| d.get_element_by_id("deck"))
        .and_then(|e| e.dyn_into::<web_sys::HtmlCanvasElement>().ok())
    else {
        return;
    };
    let search = window.location().search().unwrap_or_default();
    spawn_local(async move {
        if let Err(error) = run(canvas, search).await {
            // 起動できなければ、ページの読み込み中の表示を失敗の説明に差し替える。
            if let Some(status) = web_sys::window()
                .and_then(|w| w.document())
                .and_then(|d| d.get_element_by_id("status"))
            {
                status.set_text_content(Some(&format!("画面を起動できません: {error:?}")));
            }
        }
    });
}
