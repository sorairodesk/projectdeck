//! 「MCP サーバー」の欄（#88）の、欄の値と送る要求の組み立て、出す文。画面の部品は
//! `view/mcp_servers.rs`。
//!
//! 引数は1行に1つ。環境変数は `名前=値`、ヘッダーは `名前: 値` を1行に1つ書く。直すときは今ある名前を
//! 値なしで並べておき、値を空のままにした行は前の値のまま（サービスは値を返さないので、画面にも出ない）。

use deck_api::{
    McpImportCandidate, McpImportRequest, McpImportSource, McpSecretEntry, McpServer,
    McpServerTest, McpTransport, SetMcpServerRequest,
};

/// 足す・直す欄の値。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerForm {
    /// 直すときの今の名前。足すときは `None`。
    pub original: Option<String>,
    pub name: String,
    pub transport: McpTransport,
    pub command: String,
    /// 1行に1つ。
    pub args: String,
    pub url: String,
    /// `名前=値` を1行に1つ。
    pub env: String,
    /// `名前: 値` を1行に1つ。
    pub headers: String,
    /// サービスに値が置いてある名前（直すとき）。
    known_env: Vec<String>,
    known_headers: Vec<String>,
}

impl Default for ServerForm {
    fn default() -> Self {
        Self {
            original: None,
            name: String::new(),
            transport: McpTransport::Stdio,
            command: String::new(),
            args: String::new(),
            url: String::new(),
            env: String::new(),
            headers: String::new(),
            known_env: vec![],
            known_headers: vec![],
        }
    }
}

impl ServerForm {
    /// 今あるサーバーを直す欄。値は返ってこないので、名前だけを並べる。
    pub fn edit(server: &McpServer) -> Self {
        Self {
            original: Some(server.name.clone()),
            name: server.name.clone(),
            transport: server.transport,
            command: server.command.clone().unwrap_or_default(),
            args: server.args.join("\n"),
            url: server.url.clone().unwrap_or_default(),
            env: server
                .env
                .iter()
                .map(|name| format!("{name}="))
                .collect::<Vec<_>>()
                .join("\n"),
            headers: server
                .headers
                .iter()
                .map(|name| format!("{name}: "))
                .collect::<Vec<_>>()
                .join("\n"),
            known_env: server.env.clone(),
            known_headers: server.headers.clone(),
        }
    }

    /// 送る要求。書き方が違えばそのわけ。
    pub fn request(&self) -> Result<SetMcpServerRequest, String> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err("名前を書いてください".into());
        }
        let mut request = SetMcpServerRequest {
            name: name.to_string(),
            previous_name: self.original.clone(),
            transport: self.transport,
            command: None,
            args: vec![],
            url: None,
            env: vec![],
            headers: vec![],
        };
        match self.transport {
            McpTransport::Stdio => {
                let command = self.command.trim();
                if command.is_empty() {
                    return Err("起こすコマンドを書いてください".into());
                }
                request.command = Some(command.to_string());
                request.args = self
                    .args
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .map(String::from)
                    .collect();
                request.env = entries(&self.env, '=', "環境変数", &self.known_env)?;
            }
            McpTransport::Http => {
                let url = self.url.trim();
                if url.is_empty() {
                    return Err("URL を書いてください".into());
                }
                request.url = Some(url.to_string());
                request.headers = entries(&self.headers, ':', "ヘッダー", &self.known_headers)?;
            }
        }
        Ok(request)
    }
}

/// `名前<sep>値` の行を読む。値が空で、前に値が置いてある名前なら、前の値のまま（`value` なし）。
fn entries(
    text: &str,
    sep: char,
    what: &str,
    known: &[String],
) -> Result<Vec<McpSecretEntry>, String> {
    let mut out = Vec::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let Some((name, value)) = line.split_once(sep) else {
            return Err(format!(
                "{what}の行は「名前{sep}値」の形にしてください：{line}"
            ));
        };
        let name = name.trim();
        let value = value.trim();
        if name.is_empty() {
            return Err(format!("{what}の名前がない行があります"));
        }
        let value = if value.is_empty() {
            if !known.iter().any(|known| known == name) {
                return Err(format!("{what} {name} の値を書いてください"));
            }
            None
        } else {
            Some(value.to_string())
        };
        out.push(McpSecretEntry {
            name: name.to_string(),
            value,
        });
    }
    Ok(out)
}

/// つなぎ方の呼び名。
pub fn transport_label(transport: McpTransport) -> &'static str {
    match transport {
        McpTransport::Stdio => "コマンドで起こす",
        McpTransport::Http => "URL でつなぐ",
    }
}

/// 一覧の1行に出す、何につなぐか。
pub fn target(server: &McpServer) -> String {
    match server.transport {
        McpTransport::Stdio => {
            let mut parts = vec![server.command.clone().unwrap_or_default()];
            parts.extend(server.args.iter().map(|arg| {
                if arg.contains(' ') {
                    format!("\"{arg}\"")
                } else {
                    arg.clone()
                }
            }));
            parts.join(" ")
        }
        McpTransport::Http => server.url.clone().unwrap_or_default(),
    }
}

/// 置いてある環境変数・ヘッダーの名前の行。なければ `None`。
pub fn secrets_line(server: &McpServer) -> Option<String> {
    let (what, names) = match server.transport {
        McpTransport::Stdio => ("環境変数", &server.env),
        McpTransport::Http => ("ヘッダー", &server.headers),
    };
    (!names.is_empty()).then(|| format!("{what}：{}（値は出しません）", names.join("、")))
}

/// 試した結果の文。
pub fn test_text(test: &McpServerTest) -> String {
    if !test.ok {
        return format!(
            "つながりませんでした：{}",
            test.error.as_deref().unwrap_or("わけが分かりません")
        );
    }
    let who = match (&test.server_name, &test.server_version) {
        (Some(name), Some(version)) => format!("{name} {version}"),
        (Some(name), None) => name.clone(),
        _ => "サーバー".into(),
    };
    let tools = if test.tool_count == 0 {
        "道具はありません".to_string()
    } else {
        let shown = test.tools.join("、");
        let more = test.tool_count as usize - test.tools.len().min(test.tool_count as usize);
        if more > 0 {
            format!("道具 {} 個：{shown} ほか {more} 個", test.tool_count)
        } else {
            format!("道具 {} 個：{shown}", test.tool_count)
        }
    };
    format!(
        "つながりました（{who}、{}）。{tools}",
        seconds(test.duration_ms)
    )
}

fn seconds(ms: u32) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else {
        format!("{:.1} 秒", f64::from(ms) / 1000.0)
    }
}

/// 取り込みの欄の値（#88 の②）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportForm {
    pub source: McpImportSource,
    /// 貼った設定。
    pub text: String,
    /// 読んだ候補。まだ読んでいなければ `None`。
    pub candidates: Option<Vec<McpImportCandidate>>,
    /// 選んだ候補の鍵。
    pub chosen: Vec<String>,
}

impl Default for ImportForm {
    fn default() -> Self {
        Self {
            source: McpImportSource::Pasted,
            text: String::new(),
            candidates: None,
            chosen: Vec::new(),
        }
    }
}

impl ImportForm {
    /// 送る要求。`take` なら選んだものを取り込み、そうでなければ候補を見るだけ。
    pub fn request(&self, take: bool) -> McpImportRequest {
        McpImportRequest {
            source: self.source,
            text: (self.source == McpImportSource::Pasted).then(|| self.text.clone()),
            keys: if take {
                self.chosen.clone()
            } else {
                Vec::new()
            },
        }
    }

    /// 読む元か貼った設定を変えたら、読んだ候補は捨てる。
    pub fn reset(&mut self) {
        self.candidates = None;
        self.chosen.clear();
    }

    /// 候補を読んだ。取り込めて、まだ置いていないものを選んでおく。
    pub fn found(&mut self, candidates: Vec<McpImportCandidate>) {
        self.chosen = candidates
            .iter()
            .filter(|c| c.problem.is_none() && !c.exists)
            .map(|c| c.key.clone())
            .collect();
        self.candidates = Some(candidates);
    }

    /// 選ぶか外す。
    pub fn toggle(&mut self, key: &str) {
        if let Some(at) = self.chosen.iter().position(|chosen| chosen == key) {
            self.chosen.remove(at);
        } else {
            self.chosen.push(key.to_string());
        }
    }
}

/// 候補の1行の説明（読んだ場所・行き先・鍵の名前・置き換えか・取り込めないわけ）。
pub fn candidate_note(candidate: &McpImportCandidate) -> String {
    let mut parts = vec![candidate.origin.clone()];
    if !candidate.target.is_empty() {
        parts.push(candidate.target.clone());
    }
    let secrets: Vec<&str> = candidate
        .env
        .iter()
        .chain(&candidate.headers)
        .map(String::as_str)
        .collect();
    if !secrets.is_empty() {
        parts.push(format!("鍵：{}", secrets.join("、")));
    }
    if let Some(problem) = &candidate.problem {
        parts.push(format!("取り込めない：{problem}"));
    } else if candidate.exists {
        parts.push("同じ名前を置き換える".into());
    }
    parts.join("／")
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::Timestamp;

    fn server() -> McpServer {
        McpServer {
            name: "files".into(),
            transport: McpTransport::Stdio,
            command: Some("npx".into()),
            args: vec!["-y".into(), "example mcp".into()],
            url: None,
            env: vec!["API_KEY".into()],
            headers: vec![],
            last_test: None,
        }
    }

    #[test]
    fn editing_keeps_values_left_empty() {
        let mut form = ServerForm::edit(&server());
        assert_eq!(form.env, "API_KEY=");
        form.env.push_str("\nMODE=ro");
        let request = form.request().unwrap();
        assert_eq!(request.previous_name.as_deref(), Some("files"));
        assert_eq!(request.args, vec!["-y", "example mcp"]);
        assert_eq!(request.env[0].value, None);
        assert_eq!(request.env[1].value.as_deref(), Some("ro"));

        // 前に値のない名前は、値を書く。
        form.env = "NEW=".into();
        assert!(form.request().unwrap_err().contains("NEW"));
        form.env = "no separator".into();
        assert!(form.request().is_err());
    }

    #[test]
    fn http_forms_send_only_url_and_headers() {
        let form = ServerForm {
            name: " web ".into(),
            transport: McpTransport::Http,
            command: "ignored".into(),
            url: "https://mcp.example.com/mcp".into(),
            headers: "Authorization: Bearer ${TOKEN}\n\n".into(),
            env: "IGNORED=1".into(),
            ..ServerForm::default()
        };
        let request = form.request().unwrap();
        assert_eq!(request.name, "web");
        assert_eq!(request.command, None);
        assert!(request.env.is_empty());
        assert_eq!(request.headers[0].name, "Authorization");
        assert_eq!(request.headers[0].value.as_deref(), Some("Bearer ${TOKEN}"));
        assert!(
            ServerForm {
                url: String::new(),
                ..form
            }
            .request()
            .is_err()
        );
    }

    #[test]
    fn lines_for_the_list() {
        let server = server();
        assert_eq!(target(&server), "npx -y \"example mcp\"");
        assert_eq!(
            secrets_line(&server).unwrap(),
            "環境変数：API_KEY（値は出しません）"
        );
        let test = McpServerTest {
            at: Timestamp::from_unix_secs(1_800_000_000).unwrap(),
            ok: true,
            duration_ms: 1300,
            server_name: Some("fake".into()),
            server_version: Some("1.0".into()),
            protocol_version: None,
            tools: vec!["a".into(), "b".into()],
            tool_count: 5,
            error: None,
        };
        assert_eq!(
            test_text(&test),
            "つながりました（fake 1.0、1.3 秒）。道具 5 個：a、b ほか 3 個"
        );
        let failed = McpServerTest {
            ok: false,
            error: Some("認証が要る（HTTP 401）".into()),
            ..test
        };
        assert_eq!(
            test_text(&failed),
            "つながりませんでした：認証が要る（HTTP 401）"
        );
    }

    #[test]
    fn import_form_picks_new_servers_and_sends_text_only_when_pasted() {
        let candidate = |key: &str, exists: bool, problem: Option<&str>| McpImportCandidate {
            key: key.into(),
            name: key.into(),
            origin: "貼った設定".into(),
            transport: Some(McpTransport::Stdio),
            target: "npx a".into(),
            env: vec!["TOKEN".into()],
            headers: vec![],
            exists,
            problem: problem.map(Into::into),
        };
        let mut form = ImportForm {
            text: "{}".into(),
            ..ImportForm::default()
        };
        form.found(vec![
            candidate("0/new", false, None),
            candidate("0/same", true, None),
            candidate("0/bad", false, Some("sse")),
        ]);
        assert_eq!(form.chosen, ["0/new"]);
        form.toggle("0/same");
        form.toggle("0/new");
        assert_eq!(form.request(true).keys, ["0/same"]);
        assert!(form.request(false).keys.is_empty());
        assert_eq!(form.request(false).text.as_deref(), Some("{}"));
        form.source = McpImportSource::ClaudeCode;
        assert_eq!(form.request(false).text, None);
        form.reset();
        assert!(form.candidates.is_none() && form.chosen.is_empty());
        assert_eq!(
            candidate_note(&candidate("0/same", true, None)),
            "貼った設定／npx a／鍵：TOKEN／同じ名前を置き換える"
        );
        assert!(
            candidate_note(&candidate("0/bad", false, Some("sse"))).ends_with("取り込めない：sse")
        );
    }
}
