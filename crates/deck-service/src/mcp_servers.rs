//! Deck の側が使う MCP サーバーの一覧を、画面から足して直して消し、つながるか試す（#88 の最初の段）。
//!
//! - 残す先は `<data_dir>/mcp-servers.json`。形は Claude Code の `.mcp.json` と同じ
//!   （`{"mcpServers": {"<名前>": {"type": "stdio", "command": …}}}`）で、次の段でそのまま
//!   `--mcp-config` に渡せる。前の版の Deck はこのファイルを読まないので、版を戻しても困らない。
//! - 知らない項目（手で書いた `type: "sse"` のサーバーや、ほかの鍵）は読んで残し、書き戻すときも消さない。
//!   画面に出すのは `stdio` と `http` のサーバーだけ。
//! - ファイルが読めない形なら、空の一覧で始めて、上書きで壊さないよう書き込みを断る。
//! - 環境変数とヘッダーの値は返さない（名前だけ）。ファイルは持ち主だけが読める権限（0600）で書く。
//! - 画面からの操作だけで、bot の道具には出さない。
//! - ほかの道具（Claude Desktop・Claude Code・Cursor・VS Code）の設定から取り込める（#88 の②、
//!   [`import`]）。
//! - 作業用のセッションを起こすたびに、画面で扱える `stdio` と `http` のサーバーだけを
//!   `<data_dir>/mcp-servers.launch.json`（0600）に書き出し、そのパスを `--mcp-config` に渡す（#88 の後半、
//!   [`McpServers::launch_config`]）。値をコマンドラインに載せないので、ほかの利用者の `ps` に出ない。
//! - 画面を開く道具（#1225）を渡すセッションでは、Deck のサーバーに起動ごとの合言葉が入るので、起動ごとの
//!   ファイルに分けて書く（[`McpServers::launch_config_with`]）。

mod import;
mod probe;

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use deck_api::{
    MCP_SERVER_NAME_CHARS, MCP_SERVER_RESERVED_NAME, MCP_SERVERS_MAX, McpImportPreview,
    McpImportRequest, McpSecretEntry, McpServer, McpServerList, McpServerTest, McpTransport,
    SetMcpServerRequest, Timestamp,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub(crate) use probe::Probe;

/// 一覧を残すファイルの名前（`data_dir` の中）。
pub(crate) const MCP_SERVERS_FILE: &str = "mcp-servers.json";
/// 作業用のセッションに `--mcp-config` で渡すファイルの名前（`data_dir` の中）。起こすたびに書き直す。
pub(crate) const MCP_LAUNCH_FILE: &str = "mcp-servers.launch.json";

/// 作業用のセッションに渡す MCP の設定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LaunchMcp {
    /// `--mcp-config` に渡すファイル。
    pub(crate) file: PathBuf,
    /// 渡したサーバーの名前（起動の記録に使う。値は入れない）。
    pub(crate) names: Vec<String>,
}

/// コマンド・URL の長さの上限（文字）。
const MAX_TEXT_CHARS: usize = 2000;
/// 引数の数の上限。
const MAX_ARGS: usize = 100;
/// 環境変数・ヘッダーの数の上限。
const MAX_ENTRIES: usize = 50;
/// 環境変数・ヘッダーの値の長さの上限（文字）。
const MAX_VALUE_CHARS: usize = 8000;

/// ファイルの中身。`.mcp.json` と同じ形。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Saved {
    #[serde(rename = "mcpServers", default)]
    servers: BTreeMap<String, Entry>,
    /// 知らない鍵は残す。
    #[serde(flatten)]
    extra: Map<String, Value>,
}

/// サーバー1つ。`.mcp.json` の1項目と同じ形。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Entry {
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    headers: BTreeMap<String, String>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl Entry {
    /// 画面で扱うつなぎ方。`type` を省いたものは Claude Code と同じく `stdio`。それ以外の方式
    /// （`sse`・`ws` など）は画面に出さない。
    fn transport(&self) -> Option<McpTransport> {
        match self.kind.as_deref() {
            None | Some("stdio") => Some(McpTransport::Stdio),
            Some("http" | "streamable-http") => Some(McpTransport::Http),
            Some(_) => None,
        }
    }
}

struct State {
    saved: Saved,
    /// 読めなかったときのわけ。あれば書き込みを断る。
    broken: Option<String>,
    tests: HashMap<String, McpServerTest>,
}

/// MCP サーバーの一覧。
pub(crate) struct McpServers {
    file: Option<PathBuf>,
    probe: Probe,
    /// 取り込みで読む Claude Code の設定のファイル。
    claude_code: Vec<PathBuf>,
    state: Mutex<State>,
}

impl McpServers {
    /// `file` を読む。なければ空の一覧で始める。
    pub(crate) fn open(file: PathBuf) -> Self {
        let (saved, broken) = match fs::read_to_string(&file) {
            Ok(text) => match serde_json::from_str::<Saved>(&text) {
                Ok(saved) => (saved, None),
                Err(error) => (
                    Saved::default(),
                    Some(format!(
                        "{} を読めない（手で直してから使う）: {error}",
                        file.display()
                    )),
                ),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (Saved::default(), None),
            Err(error) => (
                Saved::default(),
                Some(format!("{} を読めない: {error}", file.display())),
            ),
        };
        if let Some(broken) = &broken {
            eprintln!("deck-service: {broken}");
        }
        Self::with(Some(file), saved, broken, Probe::system())
    }

    /// 試験用。ファイルに残さない。
    #[cfg(test)]
    pub(crate) fn in_memory(probe: Probe) -> Self {
        Self::with(None, Saved::default(), None, probe)
    }

    fn with(file: Option<PathBuf>, saved: Saved, broken: Option<String>, probe: Probe) -> Self {
        Self {
            file,
            probe,
            claude_code: import::claude_code_files(),
            state: Mutex::new(State {
                saved,
                broken,
                tests: HashMap::new(),
            }),
        }
    }

    /// 試験用。取り込みで読む Claude Code の設定のファイルを決める。
    #[cfg(test)]
    pub(crate) fn with_claude_code(mut self, files: Vec<PathBuf>) -> Self {
        self.claude_code = files;
        self
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 画面に出す一覧。値は返さない。
    pub(crate) fn list(&self) -> McpServerList {
        let state = self.lock();
        list_of(&state)
    }

    /// 足すか直す。
    pub(crate) fn set(&self, request: SetMcpServerRequest) -> Result<McpServerList, String> {
        let mut state = self.lock();
        if let Some(broken) = &state.broken {
            return Err(broken.clone());
        }
        let mut saved = state.saved.clone();
        let previous = match &request.previous_name {
            Some(previous) => Some(
                saved
                    .servers
                    .remove(previous)
                    .ok_or_else(|| format!("{previous} というサーバーはない"))?,
            ),
            None => None,
        };
        // 前に付けた名前のまま直すのは断らない。
        if request.previous_name.as_ref() == Some(&request.name) {
            check_name(&request.name)?;
        } else {
            check_new_name(&request.name)?;
        }
        if saved.servers.contains_key(&request.name) {
            return Err(format!("{} という名前のサーバーがもうある", request.name));
        }
        if saved.servers.len() >= MCP_SERVERS_MAX as usize {
            return Err(format!("サーバーは {MCP_SERVERS_MAX} 個まで"));
        }
        let entry = entry_of(&request, previous.as_ref())?;
        saved.servers.insert(request.name.clone(), entry);
        self.write(&saved)?;
        if let Some(previous) = &request.previous_name {
            state.tests.remove(previous);
        }
        state.tests.remove(&request.name);
        state.saved = saved;
        Ok(list_of(&state))
    }

    /// 消す。
    pub(crate) fn delete(&self, name: &str) -> Result<McpServerList, String> {
        let mut state = self.lock();
        if let Some(broken) = &state.broken {
            return Err(broken.clone());
        }
        let mut saved = state.saved.clone();
        if saved.servers.remove(name).is_none() {
            return Err(format!("{name} というサーバーはない"));
        }
        self.write(&saved)?;
        state.tests.remove(name);
        state.saved = saved;
        Ok(list_of(&state))
    }

    /// つながるか試す。ロックを持たずに試し、終わってから結果を覚える。
    pub(crate) fn test(&self, name: &str, now: Timestamp) -> Result<McpServerTest, String> {
        let entry = {
            let state = self.lock();
            let entry = state
                .saved
                .servers
                .get(name)
                .ok_or_else(|| format!("{name} というサーバーはない"))?;
            if entry.transport().is_none() {
                return Err(format!("{name} は画面で扱えないつなぎ方"));
            }
            entry.clone()
        };
        let result = self.probe.run(&entry, now);
        let mut state = self.lock();
        // 試している間に直されたり消されたりしたら、古い設定の結果は覚えない。
        if state.saved.servers.get(name) == Some(&entry) {
            state.tests.insert(name.to_string(), result.clone());
        }
        Ok(result)
    }

    /// 取り込みの候補。値は返さない。
    pub(crate) fn preview_import(
        &self,
        request: &McpImportRequest,
    ) -> Result<McpImportPreview, String> {
        let names: Vec<String> = self.lock().saved.servers.keys().cloned().collect();
        let found = import::find(request, &self.claude_code, |name| {
            names.iter().any(|known| known == name)
        })?;
        Ok(McpImportPreview {
            candidates: found.into_iter().map(|found| found.candidate).collect(),
        })
    }

    /// 選んだ候補を取り込む。同じ名前のサーバーは置き換える。
    pub(crate) fn import(&self, request: &McpImportRequest) -> Result<McpServerList, String> {
        if request.keys.is_empty() {
            return Err("取り込む候補を選ぶ".into());
        }
        let found = import::find(request, &self.claude_code, |_| false)?;
        let mut state = self.lock();
        if let Some(broken) = &state.broken {
            return Err(broken.clone());
        }
        let mut saved = state.saved.clone();
        let mut names: Vec<String> = Vec::new();
        for key in &request.keys {
            let found = found
                .iter()
                .find(|found| &found.candidate.key == key)
                .ok_or("候補が変わった（もう一度読み直してから選ぶ）")?;
            let name = &found.candidate.name;
            let entry = found.entry.clone().ok_or_else(|| {
                format!(
                    "{name} は取り込めない: {}",
                    found.candidate.problem.clone().unwrap_or_default()
                )
            })?;
            if names.contains(name) {
                return Err(format!("{name} という名前を2つ選んでいる"));
            }
            names.push(name.clone());
            saved.servers.insert(name.clone(), entry);
        }
        if saved.servers.len() > MCP_SERVERS_MAX as usize {
            return Err(format!("サーバーは {MCP_SERVERS_MAX} 個まで"));
        }
        self.write(&saved)?;
        for name in &names {
            state.tests.remove(name);
        }
        state.saved = saved;
        Ok(list_of(&state))
    }

    /// 作業用のセッションに渡す設定を書き出す。渡すサーバーがない、一覧が読めない、試験用で残す先が
    /// ないときは `None`（`--mcp-config` を付けず、今までどおり起こす）。書き出せないときも、起動は
    /// 止めずに `None` にする。
    ///
    /// 書き出すのは画面で扱える `stdio` と `http` のサーバーの、決まった項目だけ（`type`・`command`・
    /// `args`・`env`・`url`・`headers`）。手で書いた知らない方式や項目は、Claude Code が設定ごと読めずに
    /// 起動に失敗するおそれがあるので渡さない。Deck 自身の窓口の名前のサーバーも渡さない。
    pub(crate) fn launch_config(&self) -> Option<LaunchMcp> {
        let file = self.file.as_ref()?.with_file_name(MCP_LAUNCH_FILE);
        let servers = self.launch_servers();
        if servers.is_empty() {
            return None;
        }
        write_launch(file, servers)
    }

    /// 利用者が足したサーバーに、Deck のサーバー `name`（`entry`）を足して、起動ごとの `file` に書き出す。
    /// 一覧が空か読めなくても、Deck のサーバーは渡す。
    pub(crate) fn launch_config_with(
        &self,
        file: PathBuf,
        name: &str,
        entry: Value,
    ) -> Option<LaunchMcp> {
        let mut servers = self.launch_servers();
        // Deck のサーバーの道具は聞かずに使えるので、まぎらわしい名前のものは一緒に渡さない。
        servers.retain(|known, _| !known.starts_with(deck_agent::SCREEN_MCP_SERVER));
        servers.insert(name.to_owned(), entry);
        write_launch(file, servers)
    }

    /// 作業用のセッションに渡せるサーバー。一覧が読めなければ空。
    fn launch_servers(&self) -> Map<String, Value> {
        let state = self.lock();
        if state.broken.is_some() {
            return Map::new();
        }
        state
            .saved
            .servers
            .iter()
            .filter(|(name, _)| *name != MCP_SERVER_RESERVED_NAME)
            .filter_map(|(name, entry)| Some((name.clone(), launch_entry(entry)?)))
            .collect()
    }

    fn write(&self, saved: &Saved) -> Result<(), String> {
        let Some(file) = &self.file else {
            return Ok(());
        };
        let text = serde_json::to_string_pretty(saved).map_err(|error| error.to_string())?;
        let tmp = file.with_extension("json.tmp");
        write_private(&tmp, text.as_bytes())
            .and_then(|()| fs::rename(&tmp, file))
            .map_err(|error| format!("{} に書けない: {error}", file.display()))
    }
}

/// `servers` を `file` に書き出す。書けなければ、知らせて `None`。
fn write_launch(file: PathBuf, servers: Map<String, Value>) -> Option<LaunchMcp> {
    let names: Vec<String> = servers.keys().cloned().collect();
    let text = serde_json::json!({ "mcpServers": servers }).to_string();
    let tmp = file.with_extension("json.tmp");
    if let Err(error) = write_private(&tmp, text.as_bytes()).and_then(|()| fs::rename(&tmp, &file))
    {
        eprintln!(
            "deck-service: 作業用のセッションに渡す MCP の設定を {} に書けない（渡さずに起こす）: {error}",
            file.display()
        );
        return None;
    }
    Some(LaunchMcp { file, names })
}

/// 作業用のセッションに渡す1項目。画面で扱えない方式なら `None`。
fn launch_entry(entry: &Entry) -> Option<Value> {
    let mut out = Map::new();
    match entry.transport()? {
        McpTransport::Stdio => {
            out.insert("type".into(), "stdio".into());
            out.insert("command".into(), entry.command.clone()?.into());
            if !entry.args.is_empty() {
                out.insert("args".into(), entry.args.clone().into());
            }
            if !entry.env.is_empty() {
                out.insert("env".into(), serde_json::to_value(&entry.env).ok()?);
            }
        }
        McpTransport::Http => {
            out.insert("type".into(), "http".into());
            out.insert("url".into(), entry.url.clone()?.into());
            if !entry.headers.is_empty() {
                out.insert("headers".into(), serde_json::to_value(&entry.headers).ok()?);
            }
        }
    }
    Some(Value::Object(out))
}

/// 持ち主だけが読み書きできる権限でファイルを作る。
fn write_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    file.sync_all()
}

fn list_of(state: &State) -> McpServerList {
    let servers = state
        .saved
        .servers
        .iter()
        .filter_map(|(name, entry)| {
            let transport = entry.transport()?;
            Some(McpServer {
                name: name.clone(),
                transport,
                command: entry.command.clone(),
                args: entry.args.clone(),
                url: entry.url.clone(),
                env: entry.env.keys().cloned().collect(),
                headers: entry.headers.keys().cloned().collect(),
                last_test: state.tests.get(name).cloned(),
            })
        })
        .collect();
    McpServerList { servers }
}

fn check_name(name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.chars().count() <= MCP_SERVER_NAME_CHARS as usize
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !ok {
        return Err(format!(
            "名前は英数字と - _ の1〜{MCP_SERVER_NAME_CHARS}文字にする"
        ));
    }
    if name == MCP_SERVER_RESERVED_NAME {
        return Err(format!(
            "{MCP_SERVER_RESERVED_NAME} は Deck 自身の窓口の名前なので使えない"
        ));
    }
    Ok(())
}

/// 新しく付ける名前。Deck は起動ごとの名前（[`deck_agent::SCREEN_MCP_SERVER`]）も作るので、`deck` で始まる
/// ものは空けておく。
fn check_new_name(name: &str) -> Result<(), String> {
    check_name(name)?;
    if name
        .to_ascii_lowercase()
        .starts_with(MCP_SERVER_RESERVED_NAME)
    {
        return Err(format!(
            "{MCP_SERVER_RESERVED_NAME} で始まる名前は、Deck 自身が使うので付けられない"
        ));
    }
    Ok(())
}

fn check_text(what: &str, text: &str) -> Result<(), String> {
    if text.trim().is_empty() {
        return Err(format!("{what}が空"));
    }
    if text.chars().count() > MAX_TEXT_CHARS {
        return Err(format!("{what}が長すぎる（{MAX_TEXT_CHARS}文字まで）"));
    }
    if text.chars().any(char::is_control) {
        return Err(format!("{what}に改行や制御文字は入れられない"));
    }
    Ok(())
}

fn env_name_ok(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// HTTP のヘッダーの名前に使える文字（RFC 9110 の token）。
fn header_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c))
}

/// 書いた項目を、前の値と合わせて決める。値を省いた項目は前の同じ名前の値。
fn entries(
    what: &str,
    given: &[McpSecretEntry],
    previous: Option<&BTreeMap<String, String>>,
    name_ok: fn(&str) -> bool,
) -> Result<BTreeMap<String, String>, String> {
    if given.len() > MAX_ENTRIES {
        return Err(format!("{what}は {MAX_ENTRIES} 個まで"));
    }
    let mut out = BTreeMap::new();
    for entry in given {
        if !name_ok(&entry.name) {
            return Err(format!("{what}の名前の形が違う: {:?}", entry.name));
        }
        let value = match &entry.value {
            Some(value) => value.clone(),
            None => previous
                .and_then(|previous| previous.get(&entry.name))
                .cloned()
                .ok_or_else(|| format!("{what} {} の値がない", entry.name))?,
        };
        if value.chars().count() > MAX_VALUE_CHARS {
            return Err(format!(
                "{what} {} の値が長すぎる（{MAX_VALUE_CHARS}文字まで）",
                entry.name
            ));
        }
        if value.chars().any(char::is_control) {
            return Err(format!(
                "{what} {} の値に改行や制御文字は入れられない",
                entry.name
            ));
        }
        if out.insert(entry.name.clone(), value).is_some() {
            return Err(format!("{what} {} が2回ある", entry.name));
        }
    }
    Ok(out)
}

fn entry_of(request: &SetMcpServerRequest, previous: Option<&Entry>) -> Result<Entry, String> {
    // 同じつなぎ方のまま直すときは、画面が知らない項目（`extra`）を残す。
    let same = previous.filter(|previous| previous.transport() == Some(request.transport));
    let mut entry = Entry {
        extra: same
            .map(|previous| previous.extra.clone())
            .unwrap_or_default(),
        ..Entry::default()
    };
    match request.transport {
        McpTransport::Stdio => {
            if request.url.is_some() || !request.headers.is_empty() {
                return Err("コマンドで起こすサーバーには URL とヘッダーを書かない".into());
            }
            let command = request.command.as_deref().unwrap_or_default();
            check_text("コマンド", command)?;
            if request.args.len() > MAX_ARGS {
                return Err(format!("引数は {MAX_ARGS} 個まで"));
            }
            for arg in &request.args {
                if arg.chars().count() > MAX_TEXT_CHARS || arg.chars().any(char::is_control) {
                    return Err("引数に改行や制御文字、長すぎる文字は入れられない".into());
                }
            }
            entry.kind = Some("stdio".into());
            entry.command = Some(command.trim().to_string());
            entry.args = request.args.clone();
            entry.env = entries(
                "環境変数",
                &request.env,
                same.map(|previous| &previous.env),
                env_name_ok,
            )?;
        }
        McpTransport::Http => {
            if request.command.is_some() || !request.args.is_empty() || !request.env.is_empty() {
                return Err("URL でつなぐサーバーにはコマンド・引数・環境変数を書かない".into());
            }
            let url = request.url.as_deref().unwrap_or_default().trim();
            check_text("URL", url)?;
            if !(url.starts_with("http://") || url.starts_with("https://")) || url.contains(' ') {
                return Err("URL は http:// か https:// で始める".into());
            }
            entry.kind = Some("http".into());
            entry.url = Some(url.to_string());
            entry.headers = entries(
                "ヘッダー",
                &request.headers,
                same.map(|previous| &previous.headers),
                header_name_ok,
            )?;
        }
    }
    Ok(entry)
}

#[cfg(test)]
mod tests;
