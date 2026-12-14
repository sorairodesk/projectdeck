//! MCP サーバーにつながるか試す。`initialize` を送って答えを待ち、`notifications/initialized` を送り、
//! `tools/list` で道具の一覧を取る（MCP の仕様の lifecycle と transports の通り）。
//!
//! - `stdio`：サービスの PC でコマンドを自分のプロセスグループで起こし、1行1通の JSON-RPC で話す。
//!   終わったら（打ち切ったときも）孫まで止める。標準エラーは失敗のわけに末尾だけ使う。
//! - `http`：Streamable HTTP。`curl` で POST し（HTTP のクライアントを依存に足さない）、応答が JSON
//!   でも SSE でも読む。URL・ヘッダー・本文はすべて標準入力の設定（`curl -K -`）で渡し、`ps` で見える
//!   引数に鍵を出さない。`Mcp-Session-Id` と `MCP-Protocol-Version` を2通目から付ける。
//! - 値の `${VAR}`・`${VAR:-既定}` はサービスの環境変数で展開する（Claude Code と同じ書き方）。
//! - 失敗のわけからは、設定した値と鍵らしい文字を伏せる。

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use deck_api::{MCP_SERVER_TEST_TOOLS, McpServerTest, McpTransport, Timestamp};
use deck_sources::{CommandRunner, SystemRunner};
use serde_json::{Value, json};

use super::Entry;

/// こちらから出す MCP の版。
const PROTOCOL_VERSION: &str = "2025-06-18";
/// HTTP の1回の要求の待ち時間（秒）。
const HTTP_TIMEOUT_SECS: u32 = 10;
/// `stdio` のサーバーの、起こしてから道具の一覧が取れるまでの待ち時間。`npx -y` の取得も入る。
const STDIO_TIMEOUT: Duration = Duration::from_secs(30);
/// 道具の一覧をたどるページ数の上限。
const MAX_PAGES: usize = 10;
/// 失敗のわけの長さの上限（文字）。
const MAX_ERROR_CHARS: usize = 300;
/// 標準エラーの残す量の上限（バイト）。
const MAX_STDERR_BYTES: usize = 4096;
/// 伏せる文字。
const MASK: &str = "（伏せた）";

type Lookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// 試すもの。`curl` の起こし方と環境変数の読み方を差し替えられる（試験用）。
pub(crate) struct Probe {
    runner: Arc<dyn CommandRunner>,
    lookup: Lookup,
    stdio_timeout: Duration,
}

/// 試している間に分かったこと。
#[derive(Default)]
struct Found {
    server_name: Option<String>,
    server_version: Option<String>,
    protocol_version: Option<String>,
    tools: Vec<String>,
    tool_count: u32,
}

impl Probe {
    pub(crate) fn system() -> Self {
        Self {
            runner: Arc::new(SystemRunner {
                timeout: Duration::from_secs(u64::from(HTTP_TIMEOUT_SECS) + 5),
                ..Default::default()
            }),
            lookup: Arc::new(|name| std::env::var(name).ok()),
            stdio_timeout: STDIO_TIMEOUT,
        }
    }

    #[cfg(test)]
    pub(crate) fn with(
        runner: Arc<dyn CommandRunner>,
        lookup: Lookup,
        stdio_timeout: Duration,
    ) -> Self {
        Self {
            runner,
            lookup,
            stdio_timeout,
        }
    }

    /// 試して結果を返す。失敗しても結果（`ok` が `false`）。
    pub(super) fn run(&self, entry: &Entry, now: Timestamp) -> McpServerTest {
        let started = Instant::now();
        let mut secrets = Vec::new();
        let mut found = Found::default();
        let outcome = match entry.transport() {
            Some(McpTransport::Stdio) => self.stdio(entry, &mut secrets, &mut found),
            Some(McpTransport::Http) => self.http(entry, &mut secrets, &mut found),
            None => Err("画面で扱えないつなぎ方".into()),
        };
        McpServerTest {
            at: now,
            ok: outcome.is_ok(),
            duration_ms: u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX),
            server_name: found.server_name,
            server_version: found.server_version,
            protocol_version: found.protocol_version,
            tools: found.tools,
            tool_count: found.tool_count,
            error: outcome.err().map(|error| hide(&error, &secrets)),
        }
    }

    fn expand(&self, text: &str) -> Result<String, String> {
        expand(text, &*self.lookup)
    }

    fn stdio(
        &self,
        entry: &Entry,
        secrets: &mut Vec<String>,
        found: &mut Found,
    ) -> Result<(), String> {
        let command = self.expand(entry.command.as_deref().unwrap_or_default())?;
        let args = entry
            .args
            .iter()
            .map(|arg| self.expand(arg))
            .collect::<Result<Vec<_>, _>>()?;
        let mut env = Vec::new();
        for (name, value) in &entry.env {
            let value = self.expand(value)?;
            secrets.push(value.clone());
            env.push((name.clone(), value));
        }
        let mut cmd = Command::new(&command);
        cmd.args(&args)
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = cmd
            .spawn()
            .map_err(|error| format!("{command} を起こせない: {error}"))?;
        let mut session = StdioSession::start(&mut child, Instant::now() + self.stdio_timeout);
        let result = handshake(found, |id, method, params| session.call(id, method, params));
        drop(session.stdin.take());
        stop(&mut child);
        let stderr = session.stderr();
        result.map_err(|error| match stderr.trim() {
            "" => error,
            tail => format!("{error}（標準エラー: {tail}）"),
        })
    }

    fn http(
        &self,
        entry: &Entry,
        secrets: &mut Vec<String>,
        found: &mut Found,
    ) -> Result<(), String> {
        let url = self.expand(entry.url.as_deref().unwrap_or_default())?;
        let mut headers = Vec::new();
        for (name, value) in &entry.headers {
            let value = self.expand(value)?;
            secrets.push(value.clone());
            headers.push((name.clone(), value));
        }
        let mut session: Option<String> = None;
        let mut version: Option<String> = None;
        handshake(found, |id, method, params| {
            let mut body = json!({"jsonrpc": "2.0", "method": method});
            if let Some(params) = params {
                body["params"] = params;
            }
            if let Some(id) = id {
                body["id"] = json!(id);
            }
            let reply = self.post(
                &url,
                &headers,
                session.as_deref(),
                version.as_deref(),
                &body,
            )?;
            if let Some(found) = reply.header("mcp-session-id") {
                session = Some(found.to_string());
            }
            let Some(id) = id else {
                // 通知。202 でなくても、続けて道具の一覧を取ってみる。
                return Ok(Value::Null);
            };
            if reply.status == 401 || reply.status == 403 {
                return Err(format!("認証が要る（HTTP {}）", reply.status));
            }
            if reply.status >= 400 {
                return Err(format!(
                    "HTTP {}: {}",
                    reply.status,
                    head(reply.body.trim())
                ));
            }
            let message = reply
                .message(id)
                .ok_or_else(|| format!("{method} の答えが読めない: {}", head(reply.body.trim())))?;
            let result = answer(method, message)?;
            if method == "initialize" {
                version = result
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .map(String::from);
            }
            Ok(result)
        })
    }

    fn post(
        &self,
        url: &str,
        headers: &[(String, String)],
        session: Option<&str>,
        version: Option<&str>,
        body: &Value,
    ) -> Result<HttpReply, String> {
        let mut config = vec![
            format!("url = {}", quote(url)),
            format!("header = {}", quote("Content-Type: application/json")),
            format!(
                "header = {}",
                quote("Accept: application/json, text/event-stream")
            ),
        ];
        if let Some(session) = session {
            config.push(format!(
                "header = {}",
                quote(&format!("Mcp-Session-Id: {session}"))
            ));
        }
        if let Some(version) = version {
            config.push(format!(
                "header = {}",
                quote(&format!("MCP-Protocol-Version: {version}"))
            ));
        }
        for (name, value) in headers {
            config.push(format!("header = {}", quote(&format!("{name}: {value}"))));
        }
        config.push(format!("data-binary = {}", quote(&body.to_string())));
        let config = config.join("\n") + "\n";
        let timeout = HTTP_TIMEOUT_SECS.to_string();
        let args = [
            "-sS",
            "-i",
            "--max-time",
            timeout.as_str(),
            "--proto",
            "=http,https",
            "-K",
            "-",
        ];
        let output = self
            .runner
            .run_input("curl", &args, config.as_bytes())
            .map_err(|error| error.to_string())?;
        match HttpReply::parse(&output.stdout) {
            Some(reply) => Ok(reply),
            None => Err(match output.code {
                Some(code) => format!(
                    "つながらない（curl {code}）: {}",
                    head(output.stderr.trim())
                ),
                None => "curl がシグナルで終わった".into(),
            }),
        }
    }
}

/// `initialize` → `notifications/initialized` → `tools/list` の順に話す。`call` は id があれば答えの
/// `result` を返す。
fn handshake(
    found: &mut Found,
    mut call: impl FnMut(Option<u64>, &str, Option<Value>) -> Result<Value, String>,
) -> Result<(), String> {
    let init = call(
        Some(1),
        "initialize",
        Some(json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {"name": "projectdeck", "version": env!("CARGO_PKG_VERSION")},
        })),
    )?;
    found.protocol_version = init
        .get("protocolVersion")
        .and_then(Value::as_str)
        .map(String::from);
    if let Some(info) = init.get("serverInfo") {
        found.server_name = info.get("name").and_then(Value::as_str).map(String::from);
        found.server_version = info
            .get("version")
            .and_then(Value::as_str)
            .map(String::from);
    }
    call(None, "notifications/initialized", None)?;
    let mut cursor: Option<String> = None;
    for page in 0..MAX_PAGES {
        let params = cursor.as_ref().map(|cursor| json!({"cursor": cursor}));
        let result = call(Some(2 + page as u64), "tools/list", params)?;
        let tools = result
            .get("tools")
            .and_then(Value::as_array)
            .ok_or("tools/list の答えに tools がない")?;
        for tool in tools {
            found.tool_count += 1;
            if found.tools.len() < MCP_SERVER_TEST_TOOLS as usize
                && let Some(name) = tool.get("name").and_then(Value::as_str)
            {
                found.tools.push(name.to_string());
            }
        }
        cursor = result
            .get("nextCursor")
            .and_then(Value::as_str)
            .map(String::from);
        if cursor.is_none() {
            break;
        }
    }
    Ok(())
}

/// JSON-RPC の答えから `result` を取る。`error` なら失敗のわけ。
fn answer(method: &str, message: Value) -> Result<Value, String> {
    if let Some(error) = message.get("error") {
        let text = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("わけは書いてない");
        return Err(format!("{method} が失敗した: {text}"));
    }
    message
        .get("result")
        .cloned()
        .ok_or_else(|| format!("{method} の答えに result がない"))
}

/// `stdio` のサーバーとのやりとり。標準出力は別のスレッドで1行ずつ読む。
struct StdioSession {
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    stderr: Arc<Mutex<Vec<u8>>>,
    deadline: Instant,
}

impl StdioSession {
    fn start(child: &mut Child, deadline: Instant) -> Self {
        let (tx, lines) = channel();
        if let Some(stdout) = child.stdout.take() {
            std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            });
        }
        let stderr = Arc::new(Mutex::new(Vec::new()));
        if let Some(mut pipe) = child.stderr.take() {
            let keep = Arc::clone(&stderr);
            std::thread::spawn(move || {
                let mut buf = [0u8; 1024];
                while let Ok(n) = pipe.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let mut keep = keep.lock().unwrap_or_else(|p| p.into_inner());
                    keep.extend_from_slice(&buf[..n]);
                    if keep.len() > MAX_STDERR_BYTES {
                        let cut = keep.len() - MAX_STDERR_BYTES;
                        keep.drain(..cut);
                    }
                }
            });
        }
        Self {
            stdin: child.stdin.take(),
            lines,
            stderr,
            deadline,
        }
    }

    fn call(
        &mut self,
        id: Option<u64>,
        method: &str,
        params: Option<Value>,
    ) -> Result<Value, String> {
        let mut message = json!({"jsonrpc": "2.0", "method": method});
        if let Some(params) = params {
            message["params"] = params;
        }
        if let Some(id) = id {
            message["id"] = json!(id);
        }
        let stdin = self.stdin.as_mut().ok_or("標準入力が閉じている")?;
        writeln!(stdin, "{message}")
            .and_then(|()| stdin.flush())
            .map_err(|_| format!("{method} を送れない（サーバーが終わった）"))?;
        let Some(id) = id else {
            return Ok(Value::Null);
        };
        loop {
            let left = self.deadline.saturating_duration_since(Instant::now());
            let line = match self.lines.recv_timeout(left) {
                Ok(line) => line,
                Err(RecvTimeoutError::Timeout) => {
                    return Err(format!(
                        "{method} の答えが {} 秒のうちに来なかった",
                        STDIO_TIMEOUT.as_secs()
                    ));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(format!("{method} に答えずにサーバーが終わった"));
                }
            };
            let Ok(message) = serde_json::from_str::<Value>(line.trim()) else {
                // 仕様では標準出力に MCP の文以外を書かないが、ログを書くサーバーもあるので飛ばす。
                continue;
            };
            if message.get("id").and_then(Value::as_u64) == Some(id)
                && message.get("method").is_none()
            {
                return answer(method, message);
            }
        }
    }

    /// 標準エラーの末尾。
    fn stderr(&self) -> String {
        // 止めたあとに読み終わるのを少しだけ待つ。
        std::thread::sleep(Duration::from_millis(50));
        let keep = self.stderr.lock().unwrap_or_else(|p| p.into_inner());
        String::from_utf8_lossy(&keep).into_owned()
    }
}

/// 子をプロセスグループごと止めて片付ける。
fn stop(child: &mut Child) {
    #[cfg(unix)]
    {
        use rustix::process::{Pid, Signal, kill_process_group};
        let _ = kill_process_group(Pid::from_child(child), Signal::KILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// `curl -i` の出力。
struct HttpReply {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl HttpReply {
    /// 頭と本文に分ける。プロキシの `Connection established` や `100 Continue` の頭が先に来たら飛ばす。
    fn parse(text: &str) -> Option<Self> {
        let mut rest = text;
        loop {
            let (head, body) = split_head(rest)?;
            let mut lines = head.lines();
            let status = lines
                .next()?
                .split_whitespace()
                .nth(1)?
                .parse::<u16>()
                .ok()?;
            if body.starts_with("HTTP/") && is_interim(head) {
                rest = body;
                continue;
            }
            let headers = lines
                .filter_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    Some((name.trim().to_ascii_lowercase(), value.trim().to_string()))
                })
                .collect();
            return Some(Self {
                status,
                headers,
                body: body.to_string(),
            });
        }
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// `id` の答え。本文が SSE なら `data:` の行から探す。
    fn message(&self, id: u64) -> Option<Value> {
        let matches = |value: &Value| value.get("id").and_then(Value::as_u64) == Some(id);
        let pick = |value: Value| -> Option<Value> {
            match value {
                Value::Array(items) => items.into_iter().find(matches),
                value if matches(&value) => Some(value),
                _ => None,
            }
        };
        let sse = self
            .header("content-type")
            .is_some_and(|kind| kind.contains("text/event-stream"));
        if !sse {
            return pick(serde_json::from_str(self.body.trim()).ok()?);
        }
        let mut data = String::new();
        for line in self.body.lines().chain(std::iter::once("")) {
            let line = line.trim_end_matches('\r');
            if let Some(more) = line.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(more.strip_prefix(' ').unwrap_or(more));
            } else if line.is_empty() && !data.is_empty() {
                if let Some(found) = serde_json::from_str(&data).ok().and_then(pick) {
                    return Some(found);
                }
                data.clear();
            }
        }
        None
    }
}

/// 先の頭（`1xx`、プロキシの `CONNECT` の答え）か。
fn is_interim(head: &str) -> bool {
    let first = head.lines().next().unwrap_or_default();
    let code = first.split_whitespace().nth(1).unwrap_or_default();
    code.starts_with('1')
        || first
            .to_ascii_lowercase()
            .contains("connection established")
}

fn split_head(text: &str) -> Option<(&str, &str)> {
    if !text.starts_with("HTTP/") {
        return None;
    }
    if let Some(at) = text.find("\r\n\r\n") {
        return Some((&text[..at], &text[at + 4..]));
    }
    if let Some(at) = text.find("\n\n") {
        return Some((&text[..at], &text[at + 2..]));
    }
    Some((text, ""))
}

/// `curl` の設定ファイルの値として囲む。
fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `${VAR}`・`${VAR:-既定}` を展開する。既定のない変数がなければ失敗。`${` のあとが変数の名前の形で
/// なければ、そのまま残す。
pub(super) fn expand(
    text: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("${") {
        out.push_str(&rest[..at]);
        let after = &rest[at + 2..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[at..]);
            return Ok(out);
        };
        let inner = &after[..end];
        let (name, default) = match inner.split_once(":-") {
            Some((name, default)) => (name, Some(default)),
            None => (inner, None),
        };
        if super::env_name_ok(name) {
            match (lookup(name), default) {
                (Some(value), _) => out.push_str(&value),
                (None, Some(default)) => out.push_str(default),
                (None, None) => {
                    return Err(format!("サービスの環境変数 {name} がない"));
                }
            }
        } else {
            out.push_str(&rest[at..at + 2 + end + 1]);
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// 失敗のわけから、設定した値と鍵らしい文字を伏せ、長さを切る。
fn hide(text: &str, secrets: &[String]) -> String {
    let mut text = text.to_string();
    let mut secrets: Vec<&String> = secrets.iter().filter(|s| s.chars().count() >= 4).collect();
    secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    for secret in secrets {
        text = text.replace(secret.as_str(), MASK);
    }
    if let Some((redacted, _)) = crate::redact::redact(&text) {
        text = redacted;
    }
    head(&text)
}

fn head(text: &str) -> String {
    let count = text.chars().count();
    if count <= MAX_ERROR_CHARS {
        return text.to_string();
    }
    let cut: String = text.chars().take(MAX_ERROR_CHARS).collect();
    format!("{cut}…（全 {count} 文字）")
}
