//! 契約試験の偽の API（#206）。`127.0.0.1` で待ち、`POST /v1/messages` に、決めた順の返事を返す。本物の
//! モデル・鍵・外の API は使わない。

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

/// 1回の呼び出しの usage。
#[derive(Clone, Copy)]
pub struct Tokens {
    input: u32,
    cache_creation: u32,
    cache_read: u32,
    output: u32,
}

impl Tokens {
    pub fn new(input: u32, cache_creation: u32, cache_read: u32, output: u32) -> Self {
        Self {
            input,
            cache_creation,
            cache_read,
            output,
        }
    }
}

/// 1回の呼び出しへの返事。
pub struct Reply {
    block: Value,
    delta: Value,
    stop_reason: &'static str,
    tokens: Tokens,
}

impl Reply {
    pub fn text(text: &str, tokens: Tokens) -> Self {
        Self {
            block: json!({ "type": "text", "text": "" }),
            delta: json!({ "type": "text_delta", "text": text }),
            stop_reason: "end_turn",
            tokens,
        }
    }

    /// `Bash` で `command` を動かすように頼む。
    pub fn bash(id: &str, command: &str, tokens: Tokens) -> Self {
        let input = json!({ "command": command, "description": "contract" });
        Self::tool(id, "Bash", &input, tokens)
    }

    /// 道具 `name` を `input` で呼ぶように頼む。
    pub fn tool(id: &str, name: &str, input: &Value, tokens: Tokens) -> Self {
        Self {
            block: json!({ "type": "tool_use", "id": id, "name": name, "input": {} }),
            delta: json!({ "type": "input_json_delta", "partial_json": input.to_string() }),
            stop_reason: "tool_use",
            tokens,
        }
    }

    /// Messages API の流れ（SSE）。出力の数は、本物と同じく、始めは途中の値で `message_delta` で確定する。
    fn stream(&self, model: &str) -> String {
        let tokens = self.tokens;
        let events = [
            json!({ "type": "message_start", "message": {
                "id": "msg_contract", "type": "message", "role": "assistant", "model": model,
                "content": [], "stop_reason": null, "stop_sequence": null,
                "usage": {
                    "input_tokens": tokens.input,
                    "cache_creation_input_tokens": tokens.cache_creation,
                    "cache_read_input_tokens": tokens.cache_read,
                    "output_tokens": 1,
                } } }),
            json!({ "type": "content_block_start", "index": 0, "content_block": self.block }),
            json!({ "type": "content_block_delta", "index": 0, "delta": self.delta }),
            json!({ "type": "content_block_stop", "index": 0 }),
            json!({ "type": "message_delta",
                "delta": { "stop_reason": self.stop_reason, "stop_sequence": null },
                "usage": { "output_tokens": tokens.output } }),
            json!({ "type": "message_stop" }),
        ];
        events
            .iter()
            .map(|event| {
                let name = event["type"].as_str().unwrap();
                format!("event: {name}\ndata: {event}\n\n")
            })
            .collect()
    }
}

#[derive(Default)]
struct State {
    replies: VecDeque<Reply>,
    requests: Vec<String>,
}

pub struct FakeApi {
    port: u16,
    state: Arc<Mutex<State>>,
}

impl FakeApi {
    pub fn start(replies: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State {
            replies: replies.into(),
            requests: Vec::new(),
        }));
        let shared = Arc::clone(&state);
        // 試験の実行ファイルが終わるまで待ち続ける。
        std::thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let state = Arc::clone(&shared);
                std::thread::spawn(move || serve(stream, &state));
            }
        });
        Self { port, state }
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// 届いた `/v1/messages` の本文。
    pub fn requests(&self) -> Vec<String> {
        self.state.lock().unwrap().requests.clone()
    }
}

fn serve(mut stream: TcpStream, state: &Mutex<State>) -> Option<()> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut request = String::new();
    reader.read_line(&mut request).ok()?;
    let mut length = 0;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).ok()?;
        if header.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().ok()?;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;

    let mut words = request.split_whitespace();
    let (method, path) = (words.next()?, words.next()?);
    let path = path.split('?').next()?;
    let (status, content) = if method == "POST" && path == "/v1/messages" {
        let body = String::from_utf8(body).ok()?;
        let model = serde_json::from_str::<Value>(&body).ok()?["model"]
            .as_str()?
            .to_string();
        let mut state = state.lock().unwrap();
        state.requests.push(body);
        // 決めた数より多く呼ばれたら、返事をして止め、試験が呼び出しの数で落とす。
        let reply = state
            .replies
            .pop_front()
            .unwrap_or_else(|| Reply::text("contract-unexpected", Tokens::new(0, 0, 0, 0)));
        ("200 OK", reply.stream(&model))
    } else {
        ("404 Not Found", String::new())
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\
         connection: close\r\n\r\n{content}",
        content.len()
    )
    .ok()
}
