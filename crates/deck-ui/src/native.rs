//! native の [`DeckClient`]。要求ごとにスレッドで HTTP を送り、画面は [`DeckClient::poll`] で受け取る。

use std::io::{BufRead, BufReader};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::Duration;

use deck_api::{ApiError, ApiErrorKind, Method};

use crate::wire::{self, HttpRequest, SseParser};
use crate::{ClientError, ClientRequest, ClientResponse, DeckClient, RequestId};

type Reply = (RequestId, Result<ClientResponse, ClientError>);
/// 結果が届いたときに画面を描き直させる。
pub type Wake = Arc<dyn Fn() + Send + Sync>;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// 切れたまま気づけない接続を残さないよう、ストリームもこの時間でつなぎ直す。
const STREAM_TIMEOUT: Duration = Duration::from_secs(600);
const RETRY_AFTER: Duration = Duration::from_secs(5);

pub struct HttpClient {
    base: String,
    wake: Wake,
    next: u32,
    sender: Sender<Reply>,
    receiver: Receiver<Reply>,
}

impl HttpClient {
    /// `base` は `http://deck-server:18765` のようなサービスの根。
    pub fn new(base: impl Into<String>, wake: Wake) -> Self {
        let (sender, receiver) = channel();
        Self {
            base: base.into().trim_end_matches('/').to_owned(),
            wake,
            next: 0,
            sender,
            receiver,
        }
    }
}

impl DeckClient for HttpClient {
    fn send(&mut self, request: ClientRequest) -> RequestId {
        self.next += 1;
        let id = RequestId(self.next);
        let base = self.base.clone();
        let sender = self.sender.clone();
        let wake = self.wake.clone();
        thread::spawn(move || {
            // 受け手（画面）がなくなったら false。
            let reply = |result| {
                let alive = sender.send((id, result)).is_ok();
                wake();
                alive
            };
            if matches!(request, ClientRequest::Subscribe { .. }) {
                stream(&base, &request, reply);
            } else {
                reply(once(&base, &request));
            }
        });
        id
    }

    fn poll(&mut self) -> Option<Reply> {
        self.receiver.try_recv().ok()
    }
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(timeout))
            .build(),
    )
}

/// 環境変数 [`deck_api::TOKEN_FILE_ENV`] のファイルから作る `Authorization` の値。変数がなければ `None`。
fn authorization() -> Result<Option<String>, ClientError> {
    let Some(path) = std::env::var_os(deck_api::TOKEN_FILE_ENV).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let text = std::fs::read_to_string(&path).map_err(offline)?;
    let token = deck_api::token_from_file_text(&text).map_err(ClientError::Offline)?;
    Ok(Some(format!("Bearer {token}")))
}

fn offline(error: impl std::fmt::Display) -> ClientError {
    ClientError::Offline(error.to_string())
}

fn once(base: &str, request: &ClientRequest) -> Result<ClientResponse, ClientError> {
    let HttpRequest {
        method,
        path,
        headers,
        body,
    } = wire::build(request);
    let url = format!("{base}{path}");
    let agent = agent(REQUEST_TIMEOUT);
    let auth = authorization()?;
    let headers = headers
        .into_iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .chain(auth.map(|value| ("Authorization".to_string(), value)));
    let result = match method {
        Method::Get => {
            let mut builder = agent.get(&url);
            for (name, value) in headers {
                builder = builder.header(name, value);
            }
            builder.call()
        }
        Method::Post => {
            let mut builder = agent.post(&url);
            for (name, value) in headers {
                builder = builder.header(name, value);
            }
            builder.send(body.unwrap_or_default())
        }
        Method::Put => {
            let mut builder = agent.put(&url);
            for (name, value) in headers {
                builder = builder.header(name, value);
            }
            builder.send(body.unwrap_or_default())
        }
    };
    let mut response = result.map_err(offline)?;
    let status = response.status().as_u16();
    let bytes = response.body_mut().read_to_vec().map_err(offline)?;
    wire::parse(request, status, &bytes)
}

fn stream(
    base: &str,
    request: &ClientRequest,
    reply: impl Fn(Result<ClientResponse, ClientError>) -> bool,
) {
    let url = format!("{base}{}", wire::build(request).path);
    let mut parser = SseParser::default();
    loop {
        let mut builder = agent(STREAM_TIMEOUT).get(&url);
        match authorization() {
            Ok(Some(value)) => builder = builder.header("Authorization", value),
            Ok(None) => {}
            Err(error) => {
                reply(Err(error));
                return;
            }
        }
        if let Some(id) = &parser.last_event_id {
            builder = builder.header("Last-Event-ID", id);
        }
        let error = match builder.call() {
            Ok(response) if response.status().is_success() => {
                let mut lines = BufReader::new(response.into_body().into_reader()).lines();
                loop {
                    match lines.next() {
                        Some(Ok(line)) => {
                            let Some(event) = parser
                                .push_line(&line)
                                .and_then(|data| wire::parse_event(&data))
                            else {
                                continue;
                            };
                            if !reply(Ok(ClientResponse::Event(Box::new(event)))) {
                                return;
                            }
                        }
                        Some(Err(error)) => break error.to_string(),
                        None => break "ストリームが閉じた".to_owned(),
                    }
                }
            }
            Ok(response) => {
                reply(Err(ClientError::Api(ApiError {
                    hint: None,
                    kind: ApiErrorKind::Upstream,
                    message: format!("HTTP {}", response.status().as_u16()),
                    approval_kind: None,
                })));
                return;
            }
            Err(error) => error.to_string(),
        };
        if !reply(Err(offline(error))) {
            return;
        }
        thread::sleep(RETRY_AFTER);
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::Instant;

    use deck_api::Rev;

    use super::*;
    use crate::StateFetch;

    fn wait(client: &mut HttpClient) -> Reply {
        let start = Instant::now();
        loop {
            if let Some(reply) = client.poll() {
                return reply;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "応答がない");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// 1回だけ応答するサーバー。受けた要求の頭を返す。
    fn serve_once(response: &'static str) -> (String, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0u8; 4096];
            let n = stream.read(&mut buffer).unwrap();
            stream.write_all(response.as_bytes()).unwrap();
            String::from_utf8_lossy(&buffer[..n]).into_owned()
        });
        (base, handle)
    }

    #[test]
    fn sends_etag_and_reads_not_modified() {
        let (base, server) = serve_once("HTTP/1.1 304 Not Modified\r\nContent-Length: 0\r\n\r\n");
        let mut client = HttpClient::new(base, Arc::new(|| {}));
        let id = client.send(ClientRequest::GetState {
            if_none_match: Some(Rev(3)),
        });
        assert_eq!(
            wait(&mut client),
            (id, Ok(ClientResponse::State(StateFetch::NotModified)))
        );
        let head = server.join().unwrap().to_ascii_lowercase();
        assert!(head.starts_with("get /v2/state "), "{head}");
        assert!(head.contains("if-none-match: \"3\""), "{head}");
    }

    #[test]
    fn unreachable_server_is_offline() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let mut client = HttpClient::new(base, Arc::new(|| {}));
        client.send(ClientRequest::GetState {
            if_none_match: None,
        });
        assert!(matches!(wait(&mut client).1, Err(ClientError::Offline(_))));
    }
}
