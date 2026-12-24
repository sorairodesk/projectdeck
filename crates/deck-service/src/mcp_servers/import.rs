//! ほかの道具の設定から MCP サーバーを取り込む（#88 の②）。
//!
//! 読める形（どれも名前ごとの項目の表）:
//! - Claude Desktop の `claude_desktop_config.json`、Claude Code の `.mcp.json`、Cursor の `mcp.json`、
//!   GitHub Copilot の `mcp-config.json`：`{"mcpServers": {…}}`
//! - Claude Code の `~/.claude.json`：全部の企画の分（`mcpServers`）と、企画ごとの分
//!   （`projects.<パス>.mcpServers`）
//! - VS Code の `mcp.json`：`{"servers": {…}}`。値の `${env:NAME}` は `${NAME}` に直す。
//! - 外の箱を省いて、名前ごとの表だけを貼ったもの
//!
//! 取り込むのは `stdio` と `http` だけ（SSE・WebSocket は試せないので、候補に出して理由を書く）。
//! VS Code の `${input:…}` と `envFile` は、値がこのファイルにないので取り込まない。
//! 候補を出すときも値は返さず、名前だけにする。

use std::path::{Path, PathBuf};

use deck_api::{
    MCP_IMPORT_CANDIDATES_MAX, MCP_IMPORT_TEXT_BYTES, McpImportCandidate, McpImportRequest,
    McpImportSource, McpSecretEntry, McpTransport, SetMcpServerRequest,
};
use serde_json::{Map, Value};

use super::{Entry, check_new_name, entry_of};

/// Claude Code の設定のファイルの大きさの上限（会話の記録も入るので大きくなる）。
const CLAUDE_JSON_BYTES: u64 = 64 * 1024 * 1024;

/// 読んだ候補。`entry` は取り込めるときだけある。
pub(super) struct Found {
    pub(super) candidate: McpImportCandidate,
    pub(super) entry: Option<Entry>,
}

/// サービスの PC の Claude Code の設定のファイル。`CLAUDE_CONFIG_DIR`（カンマ区切りで複数）が
/// あればその中の `.claude.json`、なければ `~/.claude.json`。
pub(super) fn claude_code_files() -> Vec<PathBuf> {
    if let Ok(dirs) = std::env::var("CLAUDE_CONFIG_DIR")
        && !dirs.trim().is_empty()
    {
        return dirs
            .split(',')
            .map(str::trim)
            .filter(|dir| !dir.is_empty())
            .map(|dir| Path::new(dir).join(".claude.json"))
            .collect();
    }
    std::env::var_os("HOME")
        .map(|home| vec![PathBuf::from(home).join(".claude.json")])
        .unwrap_or_default()
}

/// 候補を読む。`exists` は、同じ名前のサーバーがもう置いてあるか。
pub(super) fn find(
    request: &McpImportRequest,
    claude_code: &[PathBuf],
    exists: impl Fn(&str) -> bool,
) -> Result<Vec<Found>, String> {
    let groups = match request.source {
        McpImportSource::Pasted => {
            let text = request.text.as_deref().unwrap_or_default();
            if text.trim().is_empty() {
                return Err("取り込む設定を貼る".into());
            }
            if text.len() > MCP_IMPORT_TEXT_BYTES as usize {
                return Err(format!(
                    "貼った設定が長すぎる（{MCP_IMPORT_TEXT_BYTES} バイトまで）"
                ));
            }
            let value: Value = serde_json::from_str(text)
                .map_err(|error| format!("JSON として読めない（コメントは消して貼る）: {error}"))?;
            pasted_groups(&value)?
        }
        McpImportSource::ClaudeCode => claude_code_groups(claude_code)?,
    };
    let mut found = Vec::new();
    for (index, (origin, servers, vscode)) in groups.into_iter().enumerate() {
        for (name, value) in servers {
            if found.len() >= MCP_IMPORT_CANDIDATES_MAX as usize {
                return Err(format!(
                    "候補が多すぎる（{MCP_IMPORT_CANDIDATES_MAX} 個まで）"
                ));
            }
            found.push(one(index, &origin, &name, &value, vscode, exists(&name)));
        }
    }
    Ok(found)
}

/// 読んだ場所ごとの表（場所の名前、名前ごとの項目、VS Code の形か）。
type Group = (String, Map<String, Value>, bool);

fn pasted_groups(value: &Value) -> Result<Vec<Group>, String> {
    let object = value
        .as_object()
        .ok_or("貼った設定が { } で囲まれていない")?;
    let mut groups = Vec::new();
    if let Some(servers) = object.get("mcpServers").and_then(Value::as_object) {
        groups.push(("貼った設定".to_string(), servers.clone(), false));
    }
    if let Some(servers) = object.get("servers").and_then(Value::as_object) {
        groups.push(("貼った設定（VS Code）".to_string(), servers.clone(), true));
    }
    groups.extend(project_groups(object));
    if groups.is_empty() && object.values().all(looks_like_server) && !object.is_empty() {
        groups.push(("貼った設定".to_string(), object.clone(), false));
    }
    if groups.is_empty() {
        return Err("mcpServers か servers の表が見つからない".into());
    }
    Ok(groups)
}

fn looks_like_server(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|entry| entry.contains_key("command") || entry.contains_key("url"))
}

/// `~/.claude.json` の企画ごとの分。
fn project_groups(object: &Map<String, Value>) -> Vec<Group> {
    object
        .get("projects")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(path, project)| {
            let servers = project.get("mcpServers")?.as_object()?;
            (!servers.is_empty()).then(|| (format!("{path} の企画"), servers.clone(), false))
        })
        .collect()
}

fn claude_code_groups(files: &[PathBuf]) -> Result<Vec<Group>, String> {
    let mut groups = Vec::new();
    let mut read = 0;
    for file in files {
        let meta = match std::fs::metadata(file) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("{} を読めない: {error}", file.display())),
        };
        if meta.len() > CLAUDE_JSON_BYTES {
            return Err(format!("{} が大きすぎて読まない", file.display()));
        }
        let text = std::fs::read_to_string(file)
            .map_err(|error| format!("{} を読めない: {error}", file.display()))?;
        let value: Value = serde_json::from_str(&text)
            .map_err(|error| format!("{} を JSON として読めない: {error}", file.display()))?;
        read += 1;
        let Some(object) = value.as_object() else {
            continue;
        };
        if let Some(servers) = object.get("mcpServers").and_then(Value::as_object)
            && !servers.is_empty()
        {
            groups.push(("全部の企画".to_string(), servers.clone(), false));
        }
        groups.extend(project_groups(object));
    }
    if read == 0 {
        return Err("サービスの PC に Claude Code の設定（.claude.json）がない".into());
    }
    Ok(groups)
}

fn one(index: usize, origin: &str, name: &str, value: &Value, vscode: bool, exists: bool) -> Found {
    let mut candidate = McpImportCandidate {
        key: format!("{index}/{name}"),
        name: name.to_string(),
        origin: origin.to_string(),
        transport: None,
        target: String::new(),
        env: Vec::new(),
        headers: Vec::new(),
        exists,
        problem: None,
    };
    match request_of(name, value, vscode, &mut candidate) {
        Ok(request) => match check_new_name(name).and_then(|()| entry_of(&request, None)) {
            Ok(entry) => Found {
                candidate,
                entry: Some(entry),
            },
            Err(problem) => {
                candidate.problem = Some(problem);
                Found {
                    candidate,
                    entry: None,
                }
            }
        },
        Err(problem) => {
            candidate.problem = Some(problem);
            Found {
                candidate,
                entry: None,
            }
        }
    }
}

/// 1項目を足す頼みに直す。候補の表示（つなぎ方・行き先・名前）もここで埋める。
fn request_of(
    name: &str,
    value: &Value,
    vscode: bool,
    candidate: &mut McpImportCandidate,
) -> Result<SetMcpServerRequest, String> {
    let entry = value.as_object().ok_or("項目が { } で囲まれていない")?;
    let text = |key: &str| -> Result<Option<String>, String> {
        match entry.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(fix(text, vscode))),
            Some(_) => Err(format!("{key} が文字ではない")),
        }
    };
    let command = text("command")?;
    let url = text("url")?;
    candidate.target = match (&command, &url) {
        (Some(command), _) => {
            let mut parts = vec![command.clone()];
            parts.extend(strings(entry.get("args"), vscode)?);
            parts.join(" ")
        }
        (None, Some(url)) => url.clone(),
        (None, None) => String::new(),
    };
    let env = secrets(entry.get("env"), vscode)?;
    let headers = secrets(entry.get("headers"), vscode)?;
    candidate.env = env.iter().map(|e| e.name.clone()).collect();
    candidate.headers = headers.iter().map(|e| e.name.clone()).collect();
    // type を省いたものは Claude Code と同じく stdio。ただ Cursor などは url だけで書くので、
    // command がなく url があれば http と読む。
    let transport = match entry.get("type").and_then(Value::as_str) {
        None if command.is_none() && url.is_some() => McpTransport::Http,
        None | Some("stdio") => McpTransport::Stdio,
        Some("http" | "streamable-http") => McpTransport::Http,
        Some(other) => {
            return Err(format!(
                "{other} のつなぎ方はまだ扱えない（コマンドか HTTP だけ）"
            ));
        }
    };
    candidate.transport = Some(transport);
    if entry.contains_key("envFile") {
        return Err("envFile の中身は読めない（値を env に書いてから貼る）".into());
    }
    if value.to_string().contains("${input:") {
        return Err(
            "VS Code の入力（${input:…}）は読めない（値か ${環境変数} に書き換える）".into(),
        );
    }
    let args = strings(entry.get("args"), vscode)?;
    Ok(match transport {
        McpTransport::Stdio => SetMcpServerRequest {
            name: name.to_string(),
            previous_name: None,
            transport,
            command,
            args,
            url: None,
            env,
            headers: Vec::new(),
        },
        McpTransport::Http => SetMcpServerRequest {
            name: name.to_string(),
            previous_name: None,
            transport,
            command: None,
            args: Vec::new(),
            url,
            env: Vec::new(),
            headers,
        },
    })
}

fn strings(value: Option<&Value>, vscode: bool) -> Result<Vec<String>, String> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::String(text) => Ok(fix(text, vscode)),
                Value::Number(number) => Ok(number.to_string()),
                _ => Err("args に文字でないものがある".to_string()),
            })
            .collect(),
        Some(_) => Err("args が並びではない".into()),
    }
}

/// 環境変数かヘッダーの表。VS Code の `null`（使わない）は飛ばす。
fn secrets(value: Option<&Value>, vscode: bool) -> Result<Vec<McpSecretEntry>, String> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Object(map)) => map
            .iter()
            .filter(|(_, value)| !value.is_null())
            .map(|(name, value)| {
                let value = match value {
                    Value::String(text) => fix(text, vscode),
                    Value::Number(number) => number.to_string(),
                    Value::Bool(flag) => flag.to_string(),
                    _ => return Err(format!("{name} の値が文字ではない")),
                };
                Ok(McpSecretEntry {
                    name: name.clone(),
                    value: Some(value),
                })
            })
            .collect(),
        Some(_) => Err("env か headers が表ではない".into()),
    }
}

/// VS Code の `${env:NAME}` を、Claude Code と同じ `${NAME}` に直す。
fn fix(text: &str, vscode: bool) -> String {
    if vscode {
        text.replace("${env:", "${")
    } else {
        text.to_string()
    }
}
