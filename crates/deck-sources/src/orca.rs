//! Orca の観測（読み取りだけ）。Orca の窓が使う。
//!
//! # 呼ぶコマンド
//!
//! 呼ぶのは [`ReadCommand`] に書いた読み取りだけである。送信、Item への書き込み、承認、gate の解決、
//! `terminal`、`pair` は、このコードにない。送り主を指定する `--from` も渡さない。shell を通さず、
//! 引数の配列で呼ぶ。
//!
//! # 見せる範囲
//!
//! [`OrcaPolicy`] が workspace を絞る。設定で名前を指定した除外対象（[`OrcaPolicy::with_excluded_names`]）
//! については、`~/<名前>`、パスの要素にその名前がある workspace、git の remote がその名前を指す
//! リポジトリを、許可の設定に関係なく出さない。判定はいま Orca にある workspace で
//! 行い、会話の本文は調べない。出さないもの：
//!
//! - 除外した workspace と、同じリポジトリのほかの worktree（Orca は worktree をリポジトリの外に作る）
//! - 除外した workspace を持つ bot（そのチャット、下の worker、判断待ち）と、設定で名前を書いた bot
//! - 除外したエージェントの親と子
//! - パスが分からないエージェント、ほかのホストのエージェント
//!
//! # 記録しない
//!
//! 失敗の文に CLI の出力を入れない（会話の本文が混ざるため）。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use deck_api::{
    OrcaAgent, OrcaAgentKind, OrcaAgentRole, OrcaAgentState, OrcaBot, OrcaDecision, OrcaEntry,
    OrcaFailure, OrcaMail, OrcaMessage, OrcaQuestion, OrcaReply, OrcaRole, OrcaSessionId, OrcaTool,
    OrcaToolState, OrcaWorkspace, Timestamp,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::{CommandRunner, SourceError};

/// `agent read` が返す発言の上限。
const READ_LIMIT: &str = "100";

/// Orca の CLI で呼ぶ読み取りのコマンド。ここにないコマンドは呼べない。
#[derive(Debug, Clone, Copy)]
enum ReadCommand<'a> {
    AgentList,
    AgentRead(&'a OrcaSessionId),
    WorktreePs,
    BotList,
    BotChats(&'a str),
    /// Needs you の Item。問いと選択肢は一覧に入っているので、`item show` は呼ばない。
    BotNeedsYou(&'a str),
}

impl<'a> ReadCommand<'a> {
    fn args(self) -> Vec<&'a str> {
        let mut args = match self {
            ReadCommand::AgentList => vec!["agent", "list"],
            ReadCommand::AgentRead(id) => vec!["agent", "read", &id.0, "--limit", READ_LIMIT],
            ReadCommand::WorktreePs => vec!["worktree", "ps", "--limit", "1000"],
            ReadCommand::BotList => vec!["bot", "list"],
            ReadCommand::BotChats(bot) => vec!["bot", "chats", "--bot", bot, "--all"],
            ReadCommand::BotNeedsYou(bot) => vec![
                "bot",
                "item",
                "list",
                "--bot",
                bot,
                "--status",
                "needs_you",
                "--limit",
                "100",
            ],
        };
        // このPCの Orca だけを読む（環境変数で別の PC に向かないようにする）。
        args.extend(["--environment", "local", "--json"]);
        args
    }

    /// 失敗の文に使う名前。引数の値は入れない。
    fn label(self) -> &'static str {
        match self {
            ReadCommand::AgentList => "agent list",
            ReadCommand::AgentRead(_) => "agent read",
            ReadCommand::WorktreePs => "worktree ps",
            ReadCommand::BotList => "bot list",
            ReadCommand::BotChats(_) => "bot chats",
            ReadCommand::BotNeedsYou(_) => "bot item list",
        }
    }
}

/// 見せる workspace の決まり。
#[derive(Debug, Clone)]
pub struct OrcaPolicy {
    home: PathBuf,
    allow: Vec<PathBuf>,
    exclude: Vec<PathBuf>,
    /// パスの要素や remote の組織名として除く名前（大文字と小文字は区別しない）。
    exclude_names: Vec<String>,
    exclude_bots: BTreeSet<String>,
}

/// `path` と、シンボリックリンクをたどった先。
fn forms(path: &Path) -> Vec<PathBuf> {
    let mut forms = vec![path.to_path_buf()];
    if let Ok(real) = fs::canonicalize(path)
        && real != path
    {
        forms.push(real);
    }
    forms
}

/// worktree の `.git`（ファイル）が指す、元のリポジトリの場所。
fn git_dir_of(path: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(path.join(".git")).ok()?;
    let target = Path::new(text.strip_prefix("gitdir:")?.trim());
    Some(if target.is_absolute() {
        target.to_path_buf()
    } else {
        path.join(target)
    })
}

/// リポジトリの remote が、除外する名前の組織を指すか（除外フォルダの外に clone した場合のため）。
/// `.git` が読めなければ `false`。
fn has_excluded_remote(path: &Path, names: &[String]) -> bool {
    if names.is_empty() {
        return false;
    }
    let dot_git = path.join(".git");
    let common = if dot_git.is_dir() {
        dot_git
    } else {
        let Some(git_dir) = git_dir_of(path) else {
            return false;
        };
        // worktree の `.git` が指すフォルダは、共通のフォルダを `commondir` に持つ。
        match fs::read_to_string(git_dir.join("commondir")) {
            Ok(common) => git_dir.join(common.trim()),
            Err(_) => git_dir,
        }
    };
    let Ok(config) = fs::read_to_string(common.join("config")) else {
        return false;
    };
    config
        .lines()
        .filter(|line| line.trim_start().starts_with("url"))
        // 組織の名前は区切りの記号を挟むことがある（`my-company` など）。
        .any(|line| {
            let line = line.to_ascii_lowercase().replace(['-', '_'], "");
            names.iter().any(|name| {
                let name = name.to_ascii_lowercase().replace(['-', '_'], "");
                !name.is_empty() && line.contains(&name)
            })
        })
}

fn has_excluded_component(path: &Path, names: &[String]) -> bool {
    path.components().any(|component| {
        component
            .as_os_str()
            .to_str()
            .is_some_and(|part| names.iter().any(|name| part.eq_ignore_ascii_case(name)))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Allowed,
    /// 許可リストの外。
    Outside,
    /// 出してはいけない。
    Excluded,
}

impl OrcaPolicy {
    /// `allow` が空なら `home` の下をすべて許す。`exclude` の下は許可に関係なく出さない。
    pub fn new(home: &Path, allow: Vec<PathBuf>, exclude: Vec<PathBuf>) -> Self {
        let allow = if allow.is_empty() {
            vec![home.to_path_buf()]
        } else {
            allow
        };
        Self {
            home: home.to_path_buf(),
            allow: allow.iter().flat_map(|path| forms(path)).collect(),
            exclude: exclude.iter().flat_map(|path| forms(path)).collect(),
            exclude_names: Vec::new(),
            exclude_bots: BTreeSet::new(),
        }
    }

    /// 名前で除く対象を足す。`~/<名前>` の下、パスの要素にその名前がある場所、remote が
    /// その名前の組織を指すリポジトリ、文の中にその名前が出るものを出さない。
    /// 業務用フォルダのように、場所が移っても見せたくないものに使う。
    pub fn with_excluded_names(mut self, names: impl IntoIterator<Item = String>) -> Self {
        for name in names {
            if name.is_empty() {
                continue;
            }
            self.exclude.extend(forms(&self.home.join(&name)));
            self.exclude_names.push(name);
        }
        self
    }

    /// 名前で除く bot を足す。除く worktree を消したあとも過去のチャットを出したくない bot に使う。
    pub fn without_bots(mut self, bots: impl IntoIterator<Item = String>) -> Self {
        self.exclude_bots.extend(bots);
        self
    }

    fn excludes(&self, path: &Path) -> bool {
        has_excluded_component(path, &self.exclude_names)
            || self.exclude.iter().any(|root| path.starts_with(root))
    }

    fn verdict(&self, path: &Path) -> Verdict {
        // `..` を含むパスは場所を決められないので出さない。
        if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
            return Verdict::Excluded;
        }
        let mut paths = forms(path);
        if let Some(git_dir) = git_dir_of(path)
            && forms(&git_dir).iter().any(|dir| self.excludes(dir))
        {
            return Verdict::Excluded;
        }
        if paths.iter().any(|path| self.excludes(path))
            || has_excluded_remote(path, &self.exclude_names)
        {
            return Verdict::Excluded;
        }
        // 除外する場所を中に含む workspace（ホームそのものなど）は、そこを読めるので出さない。
        if self
            .exclude
            .iter()
            .any(|root| paths.iter().any(|path| root.starts_with(path)))
        {
            return Verdict::Outside;
        }
        // 許可は、リンクをたどった先も中にあることを求める。
        let real = paths.pop().expect("forms は1件以上返す");
        if self.allow.iter().any(|root| real.starts_with(root)) {
            Verdict::Allowed
        } else {
            Verdict::Outside
        }
    }

    /// 会話の記録の作業フォルダに、Orca の窓と同じ決まりを使う。作業フォルダはリポジトリの中の
    /// フォルダのことがあるので、リポジトリの根も確かめる。
    pub(crate) fn hides_cwd(&self, cwd: &Path) -> bool {
        self.verdict(cwd) != Verdict::Allowed
            || cwd
                .ancestors()
                .skip(1)
                // 入れ子のリポジトリの外側が除外対象のこともあるので、すべての根を見る。
                .filter(|dir| dir.join(".git").exists())
                .any(|root| self.verdict(root) == Verdict::Excluded)
    }

    /// 文の中に、除外した場所への参照があるか。
    fn mentions_excluded(&self, text: &str) -> bool {
        let lower = text.to_ascii_lowercase();
        self.exclude_names
            .iter()
            .any(|name| lower.contains(&name.to_ascii_lowercase()))
            || self
                .exclude
                .iter()
                .any(|root| root.to_str().is_some_and(|root| text.contains(root)))
    }
}

#[derive(Debug, Deserialize)]
struct Envelope {
    ok: bool,
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    error: Option<CliError>,
}

#[derive(Debug, Deserialize)]
struct CliError {
    code: String,
}

#[derive(Deserialize)]
struct AgentRows {
    agents: Vec<AgentRow>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentRow {
    orca_session_id: Option<String>,
    kind: Option<String>,
    state: Option<String>,
    worktree_id: Option<String>,
    host_id: Option<String>,
    title: Option<String>,
    last_assistant_message: Option<String>,
    updated_at: Option<i64>,
}

#[derive(Deserialize)]
struct WorktreeRows {
    worktrees: Vec<WorktreeRow>,
    #[serde(default)]
    truncated: bool,
}

/// `worktree ps` の欄のうち使うもの。ツールの入力（`toolInput`）と依頼の文は読まない。
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorktreeRow {
    worktree_id: String,
    workspace_kind: Option<String>,
    repo_id: Option<String>,
    host_id: Option<String>,
    repo: Option<String>,
    path: String,
    display_name: Option<String>,
    bot: Option<String>,
    #[serde(default)]
    bot_home: Option<bool>,
    #[serde(default)]
    agents: Vec<PaneRow>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PaneRow {
    orca_session_id: Option<String>,
    pane_key: Option<String>,
    parent_pane_key: Option<String>,
}

#[derive(Deserialize)]
struct BotRows {
    bots: Vec<BotRow>,
}

#[derive(Clone, Debug, Deserialize)]
struct BotRow {
    name: String,
    specialty: Option<String>,
    #[serde(default)]
    paused: bool,
}

#[derive(Deserialize)]
struct ChatRows {
    chats: Vec<ChatRow>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatRow {
    id: String,
    title: Option<String>,
    last_activity_at: Option<i64>,
    last_said: Option<String>,
    #[serde(default)]
    home: bool,
}

#[derive(Deserialize)]
struct ItemRows {
    items: Vec<ItemRow>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItemRow {
    number: u32,
    title: String,
    status: String,
    chat: Option<ItemChat>,
    question: Option<QuestionRow>,
    /// worker と PR への紐づけ。除外した場所を指していないかだけを見る。
    #[serde(default)]
    links: Value,
    updated_at: Option<i64>,
}

#[derive(Deserialize)]
struct ItemChat {
    id: String,
}

#[derive(Deserialize)]
struct QuestionRow {
    text: Option<String>,
    gist: Option<String>,
    #[serde(default)]
    decisions: Vec<DecisionRow>,
}

#[derive(Deserialize)]
struct DecisionRow {
    question: String,
    #[serde(default)]
    replies: Vec<ReplyRow>,
}

#[derive(Deserialize)]
struct ReplyRow {
    label: String,
    #[serde(default)]
    recommended: bool,
}

#[derive(Deserialize)]
struct ReadRows {
    entries: Vec<EntryRow>,
    #[serde(default)]
    limited: bool,
}

#[derive(Deserialize)]
struct EntryRow {
    kind: String,
    role: Option<String>,
    text: Option<String>,
    name: Option<String>,
    state: Option<String>,
    #[serde(default)]
    shortened: bool,
}

/// 1回の観測で得た、見せてよい一覧。
#[derive(Debug, Clone)]
pub struct OrcaInventory {
    pub fetched_at: Timestamp,
    pub bots: Vec<OrcaBot>,
    /// 開いているエージェントと、bot の閉じたチャット。
    pub agents: Vec<OrcaAgent>,
    /// 出さないエージェントの ID。
    hidden: BTreeSet<OrcaSessionId>,
    /// 決まりを当て直すための、CLI の応答。出さないものの題と発言は消してある。
    raw: Arc<Raw>,
}

/// 1回の観測で読んだ CLI の応答。
#[derive(Debug, Clone, Default)]
struct Raw {
    agents: Vec<AgentRow>,
    worktrees: Vec<WorktreeRow>,
    bots: Vec<BotRow>,
    /// bot の名前ごとのチャット。見せる bot の分だけ読む。
    chats: BTreeMap<String, Vec<ChatRow>>,
}

impl OrcaInventory {
    pub fn agent(&self, id: &OrcaSessionId) -> Option<&OrcaAgent> {
        self.agents.iter().find(|agent| &agent.id == id)
    }
}

/// 当て直しに持つ応答。出さないエージェントとチャットの題と発言は残さない。
fn retained(
    mut raw: Raw,
    mut chats: BTreeMap<String, Vec<ChatRow>>,
    inventory: &OrcaInventory,
) -> Raw {
    let shown = |id: Option<&str>| {
        id.and_then(OrcaSessionId::parse)
            .is_some_and(|id| inventory.agent(&id).is_some())
    };
    for agent in &mut raw.agents {
        if !shown(agent.orca_session_id.as_deref()) {
            agent.title = None;
            agent.last_assistant_message = None;
        }
    }
    for chat in chats.values_mut().flatten() {
        if !shown(Some(&chat.id)) {
            chat.title = None;
            chat.last_said = None;
        }
    }
    raw.chats = chats;
    raw
}

/// Needs you の問いと、短い要点。
#[derive(Debug, Clone)]
pub struct OrcaItemQuestion {
    /// `context` は背景の全文。
    pub question: OrcaQuestion,
    pub gist: Option<String>,
}

/// 会話の読み取りの結果。
#[derive(Debug, Clone)]
pub struct OrcaTranscript {
    pub entries: Vec<OrcaEntry>,
    pub limited: bool,
}

/// Orca の CLI を呼ぶ adapter。
pub struct OrcaCli {
    /// CLI の絶対パス。PATH の `orca` は GNOME の読み上げソフトのことがある。
    program: String,
    runner: Arc<dyn CommandRunner>,
    policy: OrcaPolicy,
}

/// Orca の時刻（ミリ秒の UNIX 時刻）。
fn time(millis: Option<i64>) -> Option<Timestamp> {
    millis.and_then(|millis| Timestamp::from_unix_secs(millis.div_euclid(1000)))
}

fn agent_kind(kind: Option<&str>) -> OrcaAgentKind {
    match kind {
        Some("chat") => OrcaAgentKind::Chat,
        Some("terminal") => OrcaAgentKind::Terminal,
        _ => OrcaAgentKind::Unknown,
    }
}

fn agent_state(state: Option<&str>) -> OrcaAgentState {
    match state {
        Some("working") => OrcaAgentState::Working,
        Some("blocked") => OrcaAgentState::Blocked,
        Some("waiting") => OrcaAgentState::Waiting,
        Some("done") => OrcaAgentState::Done,
        _ => OrcaAgentState::Unknown,
    }
}

/// CLI の引数に渡せる bot の名前。
fn is_bot_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// メールの見出し `──── From: 名前 (宛先) (種類) ────` を読む。
fn mail_header(line: &str) -> Option<(&str, &str, &str)> {
    let inner = line
        .strip_prefix("──── From: ")?
        .strip_suffix(" ────")?
        .strip_suffix(')')?;
    let (rest, mail_type) = inner.rsplit_once(" (")?;
    let (name, address) = rest.strip_suffix(')')?.rsplit_once(" (")?;
    Some((name, address, mail_type))
}

/// 送り主の表示。チャットなら一覧のタイトル、名前が宛先を大文字にしただけなら宛先の種類。
fn sender(name: &str, address: &str, titles: &BTreeMap<String, &str>) -> String {
    if let Some(id) = address.strip_prefix("orca_session_id:") {
        return titles
            .get(id)
            .map_or_else(|| "ほかのチャット".into(), |title| (*title).to_string());
    }
    if !name.eq_ignore_ascii_case(address) {
        return name.to_string();
    }
    match address.split([':', '_']).next().unwrap_or(address) {
        "structworker" | "dispatch" => "worker".into(),
        scheme => scheme.into(),
    }
}

/// Orca が本文の下に付ける案内の行。
fn is_mail_hint(line: &str) -> bool {
    [
        "[Payload: ",
        "[Reply: ",
        "[To give this worker",
        "[This worker was",
    ]
    .iter()
    .any(|prefix| line.starts_with(prefix))
}

/// 利用者の発言の形で入ってくるメールを分ける。メールでなければ `None`。
fn parse_mail(text: &str, shortened: bool, titles: &BTreeMap<String, &str>) -> Option<OrcaMail> {
    let mut lines = text.lines();
    let (name, address, mail_type) = mail_header(lines.next()?)?;
    let mut rest: Vec<&str> = lines.collect();
    let subject = rest
        .first()
        .and_then(|line| line.strip_prefix("Subject: "))
        .map(str::to_string);
    if subject.is_some() {
        rest.remove(0);
    }
    let end = rest
        .iter()
        .position(|line| line.chars().count() >= 20 && line.chars().all(|c| c == '─'));
    let mut after = String::new();
    if let Some(end) = end {
        // 区切りの下は Orca の定型文。違うものがあれば本文として残す。
        let tail = rest.split_off(end);
        let tail = tail[1..].join("\n");
        if !tail.trim().is_empty() && !tail.trim_start().starts_with("[Agent mail.") {
            after = tail;
        }
    }
    while rest
        .last()
        .is_some_and(|line| line.trim().is_empty() || is_mail_hint(line))
    {
        rest.pop();
    }
    let mut body = rest.join("\n").trim().to_string();
    if !after.is_empty() {
        body = format!("{body}\n{}", after.trim());
    }
    Some(OrcaMail {
        from: sender(name, address, titles),
        mail_type: mail_type.to_string(),
        subject,
        text: body,
        shortened,
    })
}

fn entry(row: EntryRow, titles: &BTreeMap<String, &str>) -> Option<OrcaEntry> {
    let text = row.text.unwrap_or_default();
    match row.kind.as_str() {
        "message" => {
            let role = match row.role.as_deref() {
                Some("user") => OrcaRole::User,
                Some("assistant") => OrcaRole::Assistant,
                Some("system") => OrcaRole::System,
                _ => OrcaRole::Unknown,
            };
            if role == OrcaRole::User
                && let Some(mail) = parse_mail(&text, row.shortened, titles)
            {
                return Some(OrcaEntry::Mail(mail));
            }
            Some(OrcaEntry::Message(OrcaMessage {
                role,
                text,
                shortened: row.shortened,
            }))
        }
        "tool" => Some(OrcaEntry::Tool(OrcaTool {
            name: row.name.unwrap_or_else(|| "tool".into()),
            state: match row.state.as_deref() {
                Some("running") => OrcaToolState::Running,
                Some("completed") => OrcaToolState::Completed,
                Some("failed") => OrcaToolState::Failed,
                _ => OrcaToolState::Unknown,
            },
        })),
        "error" => Some(OrcaEntry::Failure(OrcaFailure { text })),
        // 知らない種類は中身が分からないので出さない。
        _ => None,
    }
}

impl OrcaCli {
    pub fn new(
        program: impl Into<String>,
        runner: Arc<dyn CommandRunner>,
        policy: OrcaPolicy,
    ) -> Self {
        Self {
            program: program.into(),
            runner,
            policy,
        }
    }

    fn call<T: DeserializeOwned>(&self, command: ReadCommand<'_>) -> Result<T, SourceError> {
        let output = self.runner.run(&self.program, &command.args())?;
        let label = command.label();
        // serde の失敗の文は値を含むことがあるので、使わない。
        let unreadable = || {
            SourceError::Failed(format!(
                "orca {label} の応答を読めない（{:?}）",
                output.code
            ))
        };
        let envelope: Envelope = serde_json::from_str(&output.stdout).map_err(|_| unreadable())?;
        if !envelope.ok {
            let code = envelope
                .error
                .map_or_else(|| "?".into(), |error| error.code);
            return Err(SourceError::Failed(format!(
                "orca {label} が失敗した: {code}"
            )));
        }
        let result = envelope.result.ok_or_else(unreadable)?;
        serde_json::from_value(result).map_err(|_| unreadable())
    }

    /// bot、エージェント、bot のチャットの一覧を取り、見せてよいものに絞る。
    pub fn inventory(&self, now: Timestamp) -> Result<OrcaInventory, SourceError> {
        let agents: AgentRows = self.call(ReadCommand::AgentList)?;
        let worktrees: WorktreeRows = self.call(ReadCommand::WorktreePs)?;
        let bots: BotRows = self.call(ReadCommand::BotList)?;
        // 一部しかないと、除外する workspace を見落とす。
        if worktrees.truncated {
            return Err(SourceError::Failed(
                "orca worktree ps の一覧が途中で切れた".into(),
            ));
        }
        let raw = Raw {
            agents: agents.agents,
            worktrees: worktrees.worktrees,
            bots: bots.bots,
            chats: BTreeMap::new(),
        };
        let mut read = BTreeMap::new();
        let mut inventory = self.assemble(now, &raw, |bot| {
            let chats: ChatRows = self.call(ReadCommand::BotChats(bot))?;
            read.insert(bot.to_string(), chats.chats.clone());
            Ok(chats.chats)
        })?;
        inventory.raw = Arc::new(retained(raw, read, &inventory));
        Ok(inventory)
    }

    /// 決まりの基準にしているホームフォルダ。
    pub fn home(&self) -> &Path {
        &self.policy.home
    }

    /// 前に取った一覧に、いまの決まりを当て直す。CLI は呼ばない。あとから業務の remote を
    /// 指すようになった workspace などを、取り直しを待たずに除くために、持っている一覧を返すたびに呼ぶ。
    pub fn revalidate(&self, inventory: &OrcaInventory) -> OrcaInventory {
        let raw = &inventory.raw;
        let mut next = self
            .assemble(inventory.fetched_at, raw, |bot| {
                Ok(raw.chats.get(bot).cloned().unwrap_or_default())
            })
            .expect("CLI を呼ばないので失敗しない");
        // 一度除いたものは、除いたままにする。
        next.hidden.extend(inventory.hidden.iter().cloned());
        next.agents.retain(|agent| !next.hidden.contains(&agent.id));
        next.raw = raw.clone();
        next
    }

    /// 持っている問いのうち、当て直した一覧でも出せるもの。
    pub fn revalidate_questions(
        &self,
        inventory: &OrcaInventory,
        questions: &[OrcaItemQuestion],
    ) -> Vec<OrcaItemQuestion> {
        questions
            .iter()
            .filter(|item| {
                inventory.bots.iter().any(|b| b.name == item.question.bot)
                    && !item
                        .question
                        .chat
                        .as_ref()
                        .is_some_and(|id| inventory.hidden.contains(id))
            })
            .map(|item| {
                let mut item = item.clone();
                item.question.chat = item
                    .question
                    .chat
                    .filter(|id| inventory.agent(id).is_some());
                item
            })
            .collect()
    }

    /// CLI の応答から、見せてよい一覧を作る。`chats` は見せる bot のチャットを返す。
    fn assemble(
        &self,
        now: Timestamp,
        raw: &Raw,
        chats: impl FnMut(&str) -> Result<Vec<ChatRow>, SourceError>,
    ) -> Result<OrcaInventory, SourceError> {
        let screen = self.policy.screen(&raw.worktrees);
        let parents = session_parents(&raw.worktrees);
        // 出さない workspace のエージェントと、その親と子は、依頼や報告に中身が入るので出さない。
        let blocked = with_relatives(&screen.blocked_seeds, &parents);
        let mut hidden: BTreeSet<OrcaSessionId> = blocked
            .iter()
            .filter_map(|id| OrcaSessionId::parse(id))
            .collect();
        let mut shown = open_agents(&raw.agents, &screen, &parents, &blocked, &mut hidden);
        let bots = add_bot_chats(&raw.bots, &screen, &hidden, &mut shown, chats)?;
        link_parents(&mut shown, &parents);

        let mut agents: Vec<OrcaAgent> = shown.into_values().collect();
        // 開いているもの、Home Chat、新しいものの順。
        agents.sort_by(|a, b| {
            (b.open, b.home, b.updated_at)
                .cmp(&(a.open, a.home, a.updated_at))
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(OrcaInventory {
            fetched_at: now,
            bots,
            agents,
            hidden,
            raw: Arc::default(),
        })
    }

    /// 会話の最新の発言。`inventory` にないエージェントは読まずに `None`。
    pub fn conversation(
        &self,
        inventory: &OrcaInventory,
        id: &OrcaSessionId,
    ) -> Result<Option<OrcaTranscript>, SourceError> {
        if inventory.agent(id).is_none() {
            return Ok(None);
        }
        let read: ReadRows = self.call(ReadCommand::AgentRead(id))?;
        let titles: BTreeMap<String, &str> = inventory
            .agents
            .iter()
            .filter(|agent| !agent.title.is_empty())
            .map(|agent| (agent.id.0.clone(), agent.title.as_str()))
            .collect();
        Ok(Some(OrcaTranscript {
            entries: read
                .entries
                .into_iter()
                .filter_map(|row| entry(row, &titles))
                .collect(),
            limited: read.limited,
        }))
    }

    /// 見せる bot の Needs you。
    pub fn questions(
        &self,
        inventory: &OrcaInventory,
    ) -> Result<Vec<OrcaItemQuestion>, SourceError> {
        let mut questions = Vec::new();
        for bot in &inventory.bots {
            let rows: ItemRows = self.call(ReadCommand::BotNeedsYou(&bot.name))?;
            for item in rows.items {
                let chat = item.chat.and_then(|chat| OrcaSessionId::parse(&chat.id));
                if item.status != "needs_you"
                    || chat
                        .as_ref()
                        .is_some_and(|id| inventory.hidden.contains(id))
                    || self.policy.mentions_excluded(&item.links.to_string())
                {
                    continue;
                }
                let Some(question) = item.question else {
                    continue;
                };
                let gist = question.gist;
                let question = OrcaQuestion {
                    item_number: item.number,
                    bot: bot.name.clone(),
                    title: item.title,
                    context: question.text,
                    chat: chat.filter(|id| inventory.agent(id).is_some()),
                    decisions: question
                        .decisions
                        .into_iter()
                        .map(|decision| OrcaDecision {
                            question: decision.question,
                            replies: decision
                                .replies
                                .into_iter()
                                .map(|reply| OrcaReply {
                                    label: reply.label,
                                    recommended: reply.recommended,
                                })
                                .collect(),
                        })
                        .collect(),
                    updated_at: time(item.updated_at),
                };
                questions.push(OrcaItemQuestion { question, gist });
            }
        }
        questions.sort_by(|a, b| {
            (b.question.updated_at, a.question.item_number)
                .cmp(&(a.question.updated_at, b.question.item_number))
        });
        Ok(questions)
    }
}

/// workspace をふるい分けた結果。
struct Screen<'a> {
    /// 見せてよい workspace（worktree の ID ごと）。
    visible: BTreeMap<&'a str, &'a WorktreeRow>,
    /// 出さない bot。
    hidden_bots: BTreeSet<&'a str>,
    /// 出さない workspace のエージェント。親と子をたどる起点にする。
    blocked_seeds: Vec<&'a str>,
}

fn is_local(host: Option<&str>) -> bool {
    host == Some("local")
}

impl OrcaPolicy {
    /// worktree ごとに、見せるか、出さないかを決める。
    fn screen<'a>(&'a self, worktrees: &'a [WorktreeRow]) -> Screen<'a> {
        let verdicts: Vec<Verdict> = worktrees
            .iter()
            .map(|row| match self.verdict(Path::new(&row.path)) {
                // ほかのホストのパスは、このPCの決まりで確かめられないので出さない。
                Verdict::Allowed if !is_local(row.host_id.as_deref()) => Verdict::Outside,
                verdict => verdict,
            })
            .collect();
        let excluded = |verdict: &Verdict| *verdict == Verdict::Excluded;
        let excluded_repos: BTreeSet<&str> = worktrees
            .iter()
            .zip(&verdicts)
            .filter(|(row, verdict)| {
                excluded(verdict) && row.workspace_kind.as_deref() == Some("git")
            })
            .filter_map(|(row, _)| row.repo_id.as_deref())
            .collect();
        let is_excluded = |row: &WorktreeRow, verdict: &Verdict| {
            excluded(verdict)
                || row
                    .repo_id
                    .as_deref()
                    .is_some_and(|repo| excluded_repos.contains(repo))
        };
        let hidden_bots: BTreeSet<&str> = worktrees
            .iter()
            .zip(&verdicts)
            .filter(|(row, verdict)| is_excluded(row, verdict))
            .filter_map(|(row, _)| row.bot.as_deref())
            .chain(self.exclude_bots.iter().map(String::as_str))
            .collect();
        let visible = worktrees
            .iter()
            .zip(&verdicts)
            .filter(|(row, verdict)| {
                **verdict == Verdict::Allowed
                    && !is_excluded(row, verdict)
                    && row
                        .bot
                        .as_deref()
                        .is_none_or(|bot| !hidden_bots.contains(bot))
            })
            .map(|(row, _)| (row.worktree_id.as_str(), row))
            .collect();
        let blocked_seeds = worktrees
            .iter()
            .zip(&verdicts)
            .filter(|(row, verdict)| {
                is_excluded(row, verdict)
                    || row
                        .bot
                        .as_deref()
                        .is_some_and(|bot| hidden_bots.contains(bot))
            })
            .flat_map(|(row, _)| &row.agents)
            .filter_map(|pane| pane.orca_session_id.as_deref())
            .collect();
        Screen {
            visible,
            hidden_bots,
            blocked_seeds,
        }
    }
}

/// pane の親子から、セッションごとに親のセッションを引く表を作る。
fn session_parents(worktrees: &[WorktreeRow]) -> BTreeMap<&str, &str> {
    let panes: BTreeMap<&str, &PaneRow> = worktrees
        .iter()
        .flat_map(|row| &row.agents)
        .filter_map(|pane| Some((pane.pane_key.as_deref()?, pane)))
        .collect();
    panes
        .values()
        .filter_map(|pane| {
            let child = pane.orca_session_id.as_deref()?;
            let parent = panes.get(pane.parent_pane_key.as_deref()?)?;
            Some((child, parent.orca_session_id.as_deref()?))
        })
        .collect()
}

/// `seeds` と、その親と子を、たどれるだけ集める。
fn with_relatives<'a>(
    seeds: &[&'a str],
    parents: &BTreeMap<&'a str, &'a str>,
) -> BTreeSet<&'a str> {
    let mut found: BTreeSet<&str> = seeds.iter().copied().collect();
    let mut up = seeds.to_vec();
    while let Some(session) = up.pop() {
        if let Some(parent) = parents.get(session)
            && found.insert(parent)
        {
            up.push(parent);
        }
    }
    let mut down = seeds.to_vec();
    while let Some(session) = down.pop() {
        for (child, parent) in parents {
            if *parent == session && found.insert(child) {
                down.push(child);
            }
        }
    }
    found
}

fn workspace_of(row: &WorktreeRow) -> OrcaWorkspace {
    OrcaWorkspace {
        name: row.display_name.clone().unwrap_or_else(|| {
            Path::new(&row.path)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        }),
        path: row.path.clone(),
        repo: row.repo.clone(),
    }
}

/// 開いているエージェントのうち、見せるものを返す。見せないものは `hidden` に足す。
fn open_agents(
    rows: &[AgentRow],
    screen: &Screen<'_>,
    parents: &BTreeMap<&str, &str>,
    blocked: &BTreeSet<&str>,
    hidden: &mut BTreeSet<OrcaSessionId>,
) -> BTreeMap<OrcaSessionId, OrcaAgent> {
    let mut shown = BTreeMap::new();
    for row in rows.iter().cloned() {
        let Some(id) = row
            .orca_session_id
            .as_deref()
            .and_then(OrcaSessionId::parse)
        else {
            continue;
        };
        let worktree = row
            .worktree_id
            .as_deref()
            .and_then(|worktree| screen.visible.get(worktree));
        let Some(worktree) = worktree
            .filter(|_| is_local(row.host_id.as_deref()) && !blocked.contains(id.0.as_str()))
        else {
            hidden.insert(id);
            continue;
        };
        let has_parent = parents.contains_key(id.0.as_str());
        let role = if worktree.bot_home == Some(true) {
            OrcaAgentRole::BotChat
        } else if has_parent || worktree.bot.is_some() {
            OrcaAgentRole::Worker
        } else {
            OrcaAgentRole::Other
        };
        let agent = OrcaAgent {
            id: id.clone(),
            kind: agent_kind(row.kind.as_deref()),
            role,
            state: agent_state(row.state.as_deref()),
            open: true,
            home: false,
            bot: worktree.bot.clone(),
            workspace: workspace_of(worktree),
            parent: None,
            title: row.title.unwrap_or_default(),
            last_message_preview: row.last_assistant_message,
            updated_at: time(row.updated_at),
        };
        shown.insert(id, agent);
    }
    shown
}

/// 見せる bot のチャットを `shown` に足し、見せる bot を返す。
fn add_bot_chats(
    bots: &[BotRow],
    screen: &Screen<'_>,
    hidden: &BTreeSet<OrcaSessionId>,
    shown: &mut BTreeMap<OrcaSessionId, OrcaAgent>,
    mut chats: impl FnMut(&str) -> Result<Vec<ChatRow>, SourceError>,
) -> Result<Vec<OrcaBot>, SourceError> {
    let mut shown_bots = Vec::new();
    for bot in bots.iter().cloned() {
        if screen.hidden_bots.contains(bot.name.as_str()) || !is_bot_name(&bot.name) {
            continue;
        }
        // チャットは bot のホームにある。ホームを見せられない bot は出さない。
        let Some(home) = screen
            .visible
            .values()
            .find(|row| row.bot_home == Some(true) && row.bot.as_deref() == Some(&bot.name))
        else {
            continue;
        };
        for chat in chats(&bot.name)? {
            let Some(id) = OrcaSessionId::parse(&chat.id) else {
                continue;
            };
            if hidden.contains(&id) {
                continue;
            }
            let agent = shown.entry(id.clone()).or_insert_with(|| OrcaAgent {
                id,
                kind: OrcaAgentKind::Chat,
                role: OrcaAgentRole::BotChat,
                state: OrcaAgentState::Unknown,
                open: false,
                home: false,
                bot: None,
                workspace: workspace_of(home),
                parent: None,
                title: chat.title.clone().unwrap_or_default(),
                last_message_preview: chat.last_said,
                updated_at: time(chat.last_activity_at),
            });
            agent.role = OrcaAgentRole::BotChat;
            agent.home = chat.home;
            agent.bot = Some(bot.name.clone());
            if let Some(title) = chat.title {
                agent.title = title;
            }
        }
        shown_bots.push(OrcaBot {
            name: bot.name,
            specialty: bot.specialty,
            paused: bot.paused,
        });
    }
    Ok(shown_bots)
}

/// 親は、見せるエージェントだけを指す。bot の下にない worker は、親の bot の下に置く。
fn link_parents(shown: &mut BTreeMap<OrcaSessionId, OrcaAgent>, parents: &BTreeMap<&str, &str>) {
    let ids: BTreeSet<OrcaSessionId> = shown.keys().cloned().collect();
    let bot_of: BTreeMap<OrcaSessionId, String> = shown
        .values()
        .filter_map(|agent| Some((agent.id.clone(), agent.bot.clone()?)))
        .collect();
    for agent in shown.values_mut() {
        agent.parent = parents
            .get(agent.id.0.as_str())
            .map(|parent| OrcaSessionId((*parent).to_string()))
            .filter(|parent| ids.contains(parent));
        let mut ancestor = agent.parent.clone();
        // 親の連なりが輪になっていても止まるように、回数を決める。
        for _ in 0..8 {
            if agent.bot.is_some() {
                break;
            }
            let Some(current) = ancestor else { break };
            agent.bot = bot_of.get(&current).cloned();
            ancestor = parents
                .get(current.0.as_str())
                .map(|parent| OrcaSessionId((*parent).to_string()))
                .filter(|parent| ids.contains(parent));
        }
    }
}

#[cfg(test)]
mod tests;
