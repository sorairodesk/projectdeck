//! 作業場所で開くターミナル（#170）の口（[`deck_api::terminal_paths`]）。[`Route`] には入れないので、ここで
//! 足す。ほかの API と同じく、Host・トークン・Origin の確かめを通り、そのうえで、人の要求かトークンの要求かを
//! 分ける（[`crate::terminal::access`]）。

use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::ConnectInfo;
use axum::extract::Path as UrlPath;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use futures_util::future::Fuse;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{FutureExt, SinkExt};
use tokio::sync::watch;
use tokio::time::{interval_at, timeout_at};

use super::person::who;
use super::*;
use crate::ClientAddr;
use crate::service::{Caller, OpenTerminal, TerminalConnection, no_terminals};
use crate::terminal::access::{Ask, Refusal};
use crate::terminal::pty::{Next as Output, View};
use crate::terminal::ring::Replay;

/// つないでから、最初の `attach` が届くまで。
const ATTACH_WAIT: Duration = Duration::from_secs(5);
/// 生きているかを確かめる間隔。
const PING: Duration = Duration::from_secs(20);
/// これだけ何も届かなければ、切れたとみなす。
const SILENT: Duration = Duration::from_secs(45);
/// 受け取ったが、まだシェルに渡していない量の上限。シェルの側が読まないのに打ち続けたら切る。
const INPUT_WAITING: usize = 1024 * 1024;
/// 文1つを持つのにかかる分。空の文を送り続けても、[`INPUT_WAITING`] で止まるようにする。
const INPUT_EACH: usize = 64;
/// 切れる直前に届いた文字を、読み終えてシェルに渡し終えるのを待つ時間。
const LAST_INPUT: Duration = Duration::from_secs(1);
/// 切ると伝えてから、相手が切るのを待つ時間。
const GOODBYE: Duration = Duration::from_secs(2);
/// 終わるとき、相手からの返事（`ack`）がこれだけ進まなければ、受け取っていないとみなす。
const STALLED: Duration = Duration::from_secs(5);
/// 終わるとき、残りの出力と最後の文が届くのを待つ時間の上限。
const FAREWELL: Duration = Duration::from_secs(30);
/// 出力を1回に送る量。
const FRAME: usize = 64 * 1024;

pub(super) fn routes() -> Router<Arc<Service>> {
    use axum::routing::{get, post, put};
    use deck_api::terminal_paths::{CLOSE, CLOSE_ALL, IO, SETTINGS, TERMINALS};

    Router::new()
        .route(TERMINALS, get(list).post(open))
        .route(SETTINGS, put(switch))
        .route(CLOSE_ALL, post(close_all))
        .route(CLOSE, post(close))
        .route(IO, get(io))
}

/// 要求がだれのものか。
fn caller(service: &Service, request: &Request, ask: Ask) -> Result<Caller, Refusal> {
    let headers = request.headers();
    let tailscale = auth::tailscale_allows(service, request);
    Ok(Caller {
        actor: who(service, headers, tailscale, TERMINAL_SCREEN, ask)?,
        // 信じてよい見出しは1つだけで、通してよい利用者のもの（`tailscale_allows`）。
        login: tailscale
            .then(|| headers.get(crate::auth::TAILSCALE_USER_LOGIN))
            .flatten()
            .and_then(|login| login.to_str().ok())
            .map(|login| login.trim().to_owned()),
        from: address(request),
    })
}

fn address(request: &Request) -> Option<String> {
    request
        .extensions()
        .get::<ConnectInfo<ClientAddr>>()
        .map(|ConnectInfo(client)| client.get().ip().to_canonical().to_string())
}

/// だれのものか決まらない要求を断る。
async fn refuse(service: Arc<Service>, from: Option<String>, refusal: Refusal) -> Response {
    blocking(service, move |s| {
        s.note_terminal_refusal(from.as_deref(), refusal.into());
        Err(ApiError {
            hint: None,
            kind: ApiErrorKind::Forbidden,
            message: refusal.to_string(),
            approval_kind: None,
        })
    })
    .await
}

async fn list(State(service): State<Arc<Service>>, request: Request) -> Response {
    match caller(&service, &request, Ask::Read) {
        Ok(caller) => blocking(service, move |s| json(s.terminal_list(caller.actor))).await,
        // トークンのない Deck では、わけだけを返す。
        Err(refusal @ Refusal::TokenNotConfigured) => {
            axum::Json(no_terminals(refusal.to_string())).into_response()
        }
        // 読むだけなので、記録には残さない。
        Err(refusal) => error_response(ApiError {
            hint: None,
            kind: ApiErrorKind::Forbidden,
            message: refusal.to_string(),
            approval_kind: None,
        }),
    }
}

/// 書き込みの相手と本文。断るときは、その応答。
async fn write<T: DeserializeOwned>(
    service: &Arc<Service>,
    request: Request,
) -> Result<(Caller, T), Response> {
    let caller = match caller(service, &request, Ask::Write) {
        Ok(caller) => caller,
        Err(refusal) => return Err(refuse(service.clone(), address(&request), refusal).await),
    };
    let (parts, payload) = request.into_parts();
    let payload = read_limited(payload, &parts.headers, JSON_BODY_MAX)
        .await
        .map_err(|error| {
            body_error_response(error, || {
                format!("本文は {} までにする", shown_limit(JSON_BODY_MAX))
            })
        })?;
    let read = body(&parts.headers, &payload).map_err(error_response)?;
    Ok((caller, read))
}

async fn open(State(service): State<Arc<Service>>, request: Request) -> Response {
    let (caller, request) = match write::<OpenTerminalRequest>(&service, request).await {
        Ok(read) => read,
        Err(response) => return response,
    };
    let opener = service.clone();
    blocking(service, move |_| {
        let terminal = opener.open_terminal(&caller, &request)?;
        Ok((StatusCode::CREATED, axum::Json(OpenedTerminal { terminal })).into_response())
    })
    .await
}

async fn switch(State(service): State<Arc<Service>>, request: Request) -> Response {
    let (caller, to) = match write::<TerminalSettings>(&service, request).await {
        Ok(read) => read,
        Err(response) => return response,
    };
    let actor = caller.actor;
    match on_thread(&service, move |s| s.switch_terminals(&caller, to)).await {
        Ok(closing) => {
            all_gone(&closing).await;
            blocking(service, move |s| json(s.terminal_list(actor))).await
        }
        Err(error) => error_response(error),
    }
}

async fn close(
    State(service): State<Arc<Service>>,
    UrlPath(id): UrlPath<String>,
    request: Request,
) -> Response {
    let caller = match caller(&service, &request, Ask::Write) {
        Ok(caller) => caller,
        Err(refusal) => return refuse(service, address(&request), refusal).await,
    };
    match on_thread(&service, move |s| s.close_terminal(&caller, &id)).await {
        Ok(closing) => {
            all_gone(&[closing]).await;
            StatusCode::NO_CONTENT.into_response()
        }
        Err(error) => error_response(error),
    }
}

async fn close_all(State(service): State<Arc<Service>>, request: Request) -> Response {
    let caller = match caller(&service, &request, Ask::Write) {
        Ok(caller) => caller,
        Err(refusal) => return refuse(service, address(&request), refusal).await,
    };
    match on_thread(&service, move |s| s.close_all_terminals(&caller)).await {
        Ok(closing) => {
            all_gone(&closing).await;
            StatusCode::NO_CONTENT.into_response()
        }
        Err(error) => error_response(error),
    }
}

/// 同期の処理（ファイルを読み書きする）を、実行環境のスレッドの外で行う。
async fn on_thread<T: Send + 'static>(
    service: &Arc<Service>,
    work: impl FnOnce(&Service) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    let service = service.clone();
    spawn_blocking(move || work(&service))
        .await
        .unwrap_or_else(|error| Err(internal(error.to_string())))
}

/// 閉じ始めた端末が、全部片付くまで待つ。もう全部に閉じるよう頼んであるので、順に待てばよい。
async fn all_gone(closing: &[Arc<OpenTerminal>]) {
    for open in closing {
        open.gone().await;
    }
}

async fn io(
    State(service): State<Arc<Service>>,
    UrlPath(id): UrlPath<String>,
    request: Request,
) -> Response {
    let caller = match caller(&service, &request, Ask::Socket) {
        Ok(caller) => caller,
        Err(refusal) => return refuse(service, address(&request), refusal).await,
    };
    let who = caller.clone();
    let open = match on_thread(&service, move |s| s.find_terminal(&who, &id)).await {
        Ok(open) => open,
        Err(error) => return error_response(error),
    };
    let (mut parts, _) = request.into_parts();
    match WebSocketUpgrade::from_request_parts(&mut parts, &()).await {
        // 1回の量を超えた文が来たら、その接続を切る。
        Ok(upgrade) => upgrade
            .max_message_size(TERMINAL_INPUT_MAX_BYTES)
            .max_frame_size(TERMINAL_INPUT_MAX_BYTES)
            .on_upgrade(move |socket| serve_io(socket, open, caller)),
        Err(rejection) => rejection.into_response(),
    }
}

/// つながっている間の仕事。受ける・打つ・送るを同時に進める（シェルが文字を読まない間も、出力と返事を
/// 止めない）。
async fn serve_io(mut socket: WebSocket, open: Arc<OpenTerminal>, caller: Caller) {
    let first = timeout(ATTACH_WAIT, socket.recv()).await;
    let Ok(Some(Ok(Message::Text(first)))) = first else {
        return;
    };
    let Ok(TerminalClientMessage::Attach { after, max_bytes }) = serde_json::from_str(&first)
    else {
        return;
    };
    let notices = open.notices();
    let (mut tx, mut rx) = futures_util::StreamExt::split(socket);
    let (replay, view, connection) = match open.attach(caller, after, max_bytes) {
        Ok(attached) => attached,
        Err(reason) => {
            let closed = TerminalServerMessage::Closed { reason, code: None };
            let _ = timeout(GOODBYE, say(&mut tx, &closed)).await;
            return goodbye(tx, rx).await;
        }
    };
    {
        let (typed, mut waiting) = mpsc::unbounded_channel::<Bytes>();
        let (acked, acks) = watch::channel(0);
        let heard = acks.clone();
        let held = AtomicUsize::new(0);
        let sending = send(&mut tx, &open, &connection, replay, view, acks, notices).fuse();
        let reading = read(&mut rx, &connection, typed, &held, acked);
        let writing = async {
            while let Some(typed) = waiting.recv().await {
                if connection.type_in(&typed).await.is_err() {
                    break;
                }
                held.fetch_sub(typed.len() + INPUT_EACH, Ordering::Relaxed);
            }
        };
        tokio::pin!(sending, reading, writing);
        let mut wrote = false;
        // 相手はまだつながっているが、これで終わり。`Some(true)` なら、最後の文まで送った。
        let last = loop {
            tokio::select! {
                said = &mut sending => {
                    if said.is_ok() {
                        break Some(true);
                    }
                    // 相手が切れたと、送る側が先に気づいた。届いていた分は受ける側からまだ読めるので、読みながら
                    // シェルに渡す。渡す側は、読み終わって待ちがなくなるか、打てなくなると終わる。
                    if !wrote {
                        let rest = async {
                            tokio::select! {
                                () = &mut writing => {}
                                () = async {
                                    (&mut reading).await;
                                    std::future::pending().await
                                } => {}
                            }
                        };
                        let _ = timeout(LAST_INPUT, rest).await;
                    }
                    break None;
                }
                () = &mut reading => {
                    // 送るのをここでやめ、出力の見せ先（[`View`]）を手放す。持ったままだと、もう送らない出力が
                    // 溜まって端末を読まなくなり、シェルは書く途中で止まって、打ち込みも読めない。
                    sending.set(Fuse::terminated());
                    if !wrote {
                        let _ = timeout(LAST_INPUT, &mut writing).await;
                    }
                    break None;
                }
                () = &mut writing, if !wrote => wrote = true,
                () = connection.taken() => break Some(false),
                () = open.gone() => break Some(false),
            }
        };
        if let Some(said) = last {
            // 残りの出力と最後の文を送り、相手が切るのを待つ。回線が遅いだけなら、受け取っている間は待つ。
            let leaving = async {
                if !said {
                    let _ = (&mut sending).await;
                }
                std::future::pending::<()>().await;
            };
            // 取られても、待っている打ち込みを進めて終わらせる。止めたままだと、端末に打つ口を持ち続け、
            // 次の画面が打てない。
            let let_go = async {
                if !wrote {
                    (&mut writing).await;
                }
                std::future::pending::<()>().await;
            };
            tokio::select! {
                () = leaving => {}
                () = let_go => {}
                () = &mut reading => {}
                () = stalled(heard) => {}
            }
        }
    }
    drop(connection);
    goodbye(tx, rx).await;
}

/// 相手が受け取るのをやめたと分かるまで待つ。受け取り続けていても、[`FAREWELL`] で終わる。
async fn stalled(mut heard: watch::Receiver<u64>) {
    let end = Instant::now() + FAREWELL;
    let mut farthest = *heard.borrow_and_update();
    let mut patience = Instant::now() + STALLED;
    while let Ok(Ok(())) = timeout_at(patience.min(end), heard.changed()).await {
        let position = *heard.borrow_and_update();
        if position > farthest {
            farthest = position;
            patience = Instant::now() + STALLED;
        }
    }
}

/// 切ることを伝え、相手が切るのを少しだけ待つ。
async fn goodbye(mut tx: Sink, mut rx: SplitStream<WebSocket>) {
    let _ = timeout(GOODBYE, async {
        if tx.send(Message::Close(None)).await.is_ok() {
            while let Some(Ok(_)) = rx.next().await {}
        }
    })
    .await;
}

type Sink = SplitSink<WebSocket, Message>;

/// 溜めた分を流し直し、続きを送る。端末が閉じたか、ほかの画面が取ったか、相手が切れたら終わる。
///
/// 終わりのわけを送ったあとに、切ることも伝える。
async fn send(
    tx: &mut Sink,
    open: &OpenTerminal,
    connection: &TerminalConnection,
    replay: Replay,
    mut view: View,
    mut acks: watch::Receiver<u64>,
    mut notices: watch::Receiver<Option<(TerminalCloseReason, u64)>>,
) -> Result<(), axum::Error> {
    say(
        tx,
        &TerminalServerMessage::Ready {
            terminal: open.summary(),
        },
    )
    .await?;
    let cut = replay.restart && replay.start > 0;
    say(
        tx,
        &TerminalServerMessage::ReplayStart {
            position: replay.start,
            restart: replay.restart,
        },
    )
    .await?;
    output(tx, replay.start, &replay.bytes).await?;
    say(tx, &TerminalServerMessage::ReplayEnd).await?;
    if cut {
        connection.redraw().await;
    }
    let mut pings = interval_at(Instant::now() + PING, PING);
    pings.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let last = loop {
        tokio::select! {
            next = view.next() => match next {
                Output::Output { start, bytes } => output(tx, start, &bytes).await?,
                Output::Taken => break TerminalServerMessage::Taken,
                Output::Ended(ended) => {
                    break TerminalServerMessage::Closed {
                        reason: open.why_closed(ended),
                        code: ended.code,
                    };
                }
            },
            Ok(()) = acks.changed() => {
                let position = *acks.borrow_and_update();
                view.ack(position);
            }
            Ok(()) = notices.changed() => {
                let notice = *notices.borrow_and_update();
                if let Some((reason, seconds)) = notice {
                    say(tx, &TerminalServerMessage::Notice { reason, seconds }).await?;
                }
            }
            _ = pings.tick() => tx.send(Message::Ping(Bytes::new())).await?,
        }
    };
    say(tx, &last).await?;
    tx.send(Message::Close(None)).await
}

async fn say(tx: &mut Sink, message: &TerminalServerMessage) -> Result<(), axum::Error> {
    let text = serde_json::to_string(message).map_err(axum::Error::new)?;
    tx.send(Message::Text(text.into())).await
}

/// 出力を、位置を付けて送る。
async fn output(tx: &mut Sink, start: u64, bytes: &[u8]) -> Result<(), axum::Error> {
    let mut position = start;
    for piece in bytes.chunks(FRAME) {
        let mut frame = Vec::with_capacity(8 + piece.len());
        frame.extend_from_slice(&position.to_be_bytes());
        frame.extend_from_slice(piece);
        tx.send(Message::Binary(frame.into())).await?;
        position += piece.len() as u64;
    }
    Ok(())
}

/// 画面からの文を受ける。切れたか、決まりに合わない文が来たら終わる。
async fn read(
    rx: &mut SplitStream<WebSocket>,
    connection: &TerminalConnection,
    typed: mpsc::UnboundedSender<Bytes>,
    held: &AtomicUsize,
    acked: watch::Sender<u64>,
) {
    while let Ok(Some(Ok(message))) = timeout(SILENT, rx.next()).await {
        match message {
            Message::Binary(bytes) => {
                let waiting = held.fetch_add(bytes.len() + INPUT_EACH, Ordering::Relaxed);
                if waiting > INPUT_WAITING || typed.send(bytes).is_err() {
                    return;
                }
            }
            Message::Text(text) => match serde_json::from_str(&text) {
                Ok(TerminalClientMessage::Resize { cols, rows }) => connection.resize(cols, rows),
                Ok(TerminalClientMessage::Ack { position }) => {
                    acked.send_replace(position);
                }
                Ok(TerminalClientMessage::Attach { .. }) | Err(_) => return,
            },
            Message::Ping(_) | Message::Pong(_) => {}
            Message::Close(_) => return,
        }
    }
}
