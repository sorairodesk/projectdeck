//! クラウドのエージェント（Claude Code のクラウドセッション、Claude Duet のスレッドなど）に、Deck の
//! MCP を Track ごとの範囲で使わせる。HTTP の層は `crate::cloud`。
//!
//! # 範囲
//!
//! トークンは1つで、開けるのは「クラウドで動かす」の印を付けた Track だけ。印は
//! `<data_dir>/cloud.json` に置き、Track が Done になるか、しまうか、印を外すと、すぐに読めなくなる。
//! 同時に印を付けた Track どうしは見え合う（Track ごとにトークンを分けない）。
//!
//! Track ごとに読めるもの（[`CloudReads`]）：
//!
//! - `work`：Track につないだ Issue の本文と、PR の本文・変更ファイル（既定で ON）
//! - `track_docs`：Track につないだ書類（既定で ON）
//! - `project_docs`：企画の書類の置き場所の全部（既定で OFF）
//!
//! 書けるもの：進み具合の報告（Track のスレッドに積む）、利用者への質問（判断待ちを開く）、読める
//! 範囲の書類の作成と保存。書類は、開いたときの版と今の版が違えば上書きしない。前の中身は
//! `<data_dir>/docs/.history/` に残す。Track・マージキュー・承認は動かせない。
//!
//! # 書類の置き場所
//!
//! 企画の書類は `<data_dir>/docs/<企画の ID>/` に置く（Vault の置き場所）。パスは
//! [`check_doc_path`] を通し、symlink をたどらない。設定の `exclude_names` のフォルダを通る書類は、
//! Track につないであっても、一覧・`deck_state`・読み書きのどれにも出さず、ファイルに触れる前に断る。
//! 確かめたあとは Vault と同じく `doc_files.rs` のハンドルで開き直して読み書きするので、途中を
//! symlink へ差し替えられても置き場所の外を読み書きしない。
//! 書くときは Vault の書き込みのロックを、今の中身を読んでから置き換えるまで持つので、Deck での保存と
//! クラウドの書き込みは1つずつになり、版の確かめと置き換えの間に他の書き込みが入らない。
//!
//! # トークン
//!
//! 値は作ったときに1回だけ返し、SHA-256 だけを保存する。比べるのも SHA-256 どうしで、時間は一定に
//! する。違うトークンが続くと 429 を返し、HTTP の層は失敗した応答を遅らせる。

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::hash::{BuildHasher, RandomState};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::doc_files::{DocDir, keep_history, open_dir_beneath, split_path};
use super::dot_questions::{Ask, Prepared, ask_note, asked_reply, parse_ask, prepare_ask};
use super::dot_writes::same_repo;
use super::*;

pub(super) mod answer_line;
mod answers;
mod board;
mod gateway;
mod idea_judgments;
mod mcp_scopes;
mod oauth;
mod reads;
mod sessions;
pub use board::{
    BoardLauncher, BoardReview, BoardReviewConfig, CloudBoard, CloudBoardConfig, CommandLauncher,
};
pub(super) use gateway::invisible;
pub(crate) use gateway::{AGENT_TOKEN_PREFIX, gateway_text};
pub(crate) use mcp_scopes::is_mcp_scope_ask;
pub(crate) use oauth::{OAuthError, OAuthWait, is_connect_ask};

/// Track のトークンで使うツール。掲示板のトークンでは断る。
const TRACK_TOOLS: [&str; 9] = [
    "deck_state",
    "host_status",
    "deck_work",
    "list_docs",
    "read_doc",
    "doc_write",
    "report_progress",
    "ask_user",
    "get_answers",
];

/// クラウドのエージェントの質問の判断待ちの ID の頭。`cloud-ask:<Track の ID>:...`。
const CLOUD_ASK_PREFIX: &str = "cloud-ask:";

/// クラウドのエージェントの質問か。
pub(crate) fn is_cloud_ask(id: &AttentionId) -> bool {
    id.0.starts_with(CLOUD_ASK_PREFIX)
}
/// 報告の長さの上限（文字数）。
const REPORT_MAX_CHARS: usize = 4000;
/// 読む書類の上限（バイト）。
const DOC_READ_MAX_BYTES: u64 = 512 * 1024;
/// 書く書類の上限（バイト）。
const DOC_WRITE_MAX_BYTES: usize = 512 * 1024;
/// `list_docs` で企画の書類を並べる上限。
const LIST_DOCS_MAX: usize = 500;
/// Track ごとに覚えておく質問の数。
const ASKS_KEPT: usize = 30;
/// トークンの失敗を数える時間。
const FAILURE_WINDOW: Duration = Duration::from_secs(10 * 60);
/// [`FAILURE_WINDOW`] の間にこの回数を超えて失敗したら、違うトークンには 429 を返す。
const FAILURE_LIMIT: usize = 30;
/// トークンの頭。ログや設定で見分けやすくする。
const TOKEN_PREFIX: &str = "pdc_";
/// 報告と質問の投稿者の名前。
const AUTHOR: &str = "クラウドのエージェント";

/// Track ごとに、クラウドのエージェントが読めるもの。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudReads {
    #[serde(default = "yes")]
    pub work: bool,
    #[serde(default = "yes")]
    pub track_docs: bool,
    #[serde(default)]
    pub project_docs: bool,
}

fn yes() -> bool {
    true
}

impl Default for CloudReads {
    fn default() -> Self {
        Self {
            work: true,
            track_docs: true,
            project_docs: false,
        }
    }
}

/// クラウドで動かす Track の記録。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudTrack {
    #[serde(default)]
    pub reads: CloudReads,
    pub since: Timestamp,
    /// 報告を積むスレッド。初めての報告で作る。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<ThreadId>,
    /// 開いた質問（新しいものが後ろ）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asks: Vec<AttentionId>,
    /// 開いた質問の、頭（「［クラウド：Track 名］」）を付ける前の文（判断待ちの ID ごと）。同じ問いの
    /// 重ねを、Track の名前に左右されずに見分けるのに使う。`asks` と一緒に古いものを捨てる。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub questions: BTreeMap<String, String>,
    /// クラウドのエージェントが最後にこの Track を使った時刻。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<Timestamp>,
}

/// `cloud.json` の中身。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct CloudState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token_created_at: Option<Timestamp>,
    /// Track の ID ごと。
    #[serde(default)]
    tracks: BTreeMap<String, CloudTrack>,
    /// 掲示板。
    #[serde(default)]
    board: board::BoardState,
}

/// トークンを確かめた結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenCheck {
    /// Track のトークン。
    Ok,
    /// 掲示板のトークン。
    Board,
    /// トークンがないか違う。
    Denied,
    /// トークンが違い、失敗が続いている。
    Throttled,
}

/// クラウド接続の状態。config.json の `cloud_mcp` があるときだけ作る。
pub struct CloudAccess {
    state_file: PathBuf,
    docs_root: PathBuf,
    state: Mutex<CloudState>,
    failures: Mutex<VecDeque<Instant>>,
    /// 掲示板（config.json の `cloud_mcp.board`）。
    board: Option<board::BoardRuntime>,
    /// 窓口（`<data_dir>/gateway.json`）。
    gateway: gateway::Gateway,
    /// 窓口の `read_events` の控え（`<data_dir>/gateway-events.json`）。
    session_log: sessions::SessionLog,
    /// 窓口から読んでよい企画（`<data_dir>/gateway-reads.json`）。
    project_reads: reads::ProjectReads,
    /// 窓口から届いた答えの控え（`<data_dir>/gateway-answers.json`、#791）。
    answers: answers::AnswerLog,
}

impl CloudAccess {
    /// `<data_dir>/cloud.json` を読み、書類の置き場所を `<data_dir>/docs` にする。
    pub fn load(data_dir: &Path) -> io::Result<Self> {
        Self::open(data_dir.join("cloud.json"), data_dir.join("docs"))
    }

    pub fn open(state_file: PathBuf, docs_root: PathBuf) -> io::Result<Self> {
        let state = match fs::read(&state_file) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => CloudState::default(),
            Err(error) => return Err(error),
        };
        let gateway = gateway::Gateway::open(state_file.with_file_name("gateway.json"))?;
        let session_log =
            sessions::SessionLog::open(state_file.with_file_name("gateway-events.json"))?;
        let project_reads =
            reads::ProjectReads::open(state_file.with_file_name("gateway-reads.json"))?;
        let answers = answers::AnswerLog::open(state_file.with_file_name("gateway-answers.json"))?;
        Ok(Self {
            state_file,
            docs_root,
            state: Mutex::new(state),
            failures: Mutex::new(VecDeque::new()),
            board: None,
            gateway,
            session_log,
            project_reads,
            answers,
        })
    }

    fn save(&self, state: &CloudState) -> Result<(), ApiError> {
        let mut text = serde_json::to_string_pretty(state).map_err(internal)?;
        text.push('\n');
        if let Some(parent) = self.state_file.parent() {
            fs::create_dir_all(parent).map_err(internal)?;
        }
        let tmp = self.state_file.with_extension("json.tmp");
        write_private(&tmp, text.as_bytes()).map_err(internal)?;
        fs::rename(&tmp, &self.state_file).map_err(internal)
    }

    /// `Authorization` の値が窓口のトークンなら、送り手の名前を返す。違えば `None`（そのあと
    /// [`Self::check_token`] で、Track・掲示板のトークンとして確かめ、失敗を数える）。
    pub fn agent_token(&self, authorization: Option<&str>, now: Timestamp) -> Option<String> {
        let token = authorization
            .and_then(|value| value.strip_prefix("Bearer "))
            .map(str::trim)
            .filter(|token| token.starts_with(gateway::AGENT_TOKEN_PREFIX))?;
        self.gateway.agent_of(token, now)
    }

    /// `Authorization` の値を確かめる。
    pub fn check_token(&self, authorization: Option<&str>) -> TokenCheck {
        let now = Instant::now();
        // ロックは1つずつ取る（state を先に読んで離してから failures）。cloud_new_token と順が
        // 逆になってデッドロックしないように、2つを同時には持たない。
        let (stored, board) = {
            let state = lock(&self.state);
            // 掲示板を設定していなければ、掲示板のトークンは通さない。
            let board = self.board.as_ref().and(state.board.token_sha256.clone());
            (state.token_sha256.clone(), board)
        };
        let mut failures = lock(&self.failures);
        while failures
            .front()
            .is_some_and(|at| now.duration_since(*at) > FAILURE_WINDOW)
        {
            failures.pop_front();
        }
        let presented = authorization
            .and_then(|value| value.strip_prefix("Bearer "))
            .map(str::trim)
            .filter(|token| !token.is_empty());
        let hashed = presented.map(|token| sha256_hex(token.as_bytes()));
        let matches = |stored: Option<String>| match (&hashed, stored) {
            (Some(hashed), Some(stored)) => same(hashed, &stored),
            _ => false,
        };
        // 正しいトークンは、失敗が続いていても通す（だれかが叩き続けても、エージェントを締め出さない）。
        if matches(stored) {
            return TokenCheck::Ok;
        }
        if matches(board) {
            return TokenCheck::Board;
        }
        let throttled = failures.len() >= FAILURE_LIMIT;
        if !throttled {
            failures.push_back(now);
        }
        match throttled {
            true => TokenCheck::Throttled,
            false => TokenCheck::Denied,
        }
    }
}

/// 時間が一定の比較。
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn new_token(prefix: &str) -> io::Result<String> {
    let mut bytes = [0u8; 32];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(format!("{prefix}{}", hex(&bytes)))
}

/// 本人だけが読めるファイルとして書く。
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(bytes)
}

fn forbidden(message: impl Into<String>) -> ApiError {
    api_error(ApiErrorKind::Forbidden, message)
}

/// 書類の版。中身の SHA-256 の頭。
fn doc_version(bytes: &[u8]) -> String {
    sha256_hex(bytes)[..16].to_string()
}

/// 企画の ID が、ファイルの名前に使えるか。
fn check_project_dir(project: &ProjectId) -> Result<(), ApiError> {
    match is_plain_id(&project.0) {
        true => Ok(()),
        false => Err(invalid(format!(
            "企画の ID {project} は書類の置き場所に使えない"
        ))),
    }
}

/// 書類のファイルの場所。途中に symlink があれば断る。ここで確かめたパスはそのまま使わず、
/// `doc_files.rs` のハンドルで開き直す。
fn doc_file(root: &Path, project: &ProjectId, path: &str) -> Result<PathBuf, ApiError> {
    check_project_dir(project)?;
    check_doc_path(path)?;
    let parts: Vec<&str> = path.split('/').collect();
    let mut current = root.join(&project.0);
    no_symlink(root)?;
    no_symlink(&current)?;
    for (index, part) in parts.iter().enumerate() {
        current.push(part);
        let last = index + 1 == parts.len();
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(forbidden(format!("{path} は symlink を通るので使えない")));
            }
            Ok(meta) if !last && !meta.is_dir() => {
                return Err(invalid(format!("{path} の途中がフォルダではない")));
            }
            Ok(meta) if last && meta.is_dir() => {
                return Err(invalid(format!("{path} はフォルダ")));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(internal(error)),
        }
    }
    Ok(current)
}

fn no_symlink(path: &Path) -> Result<(), ApiError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(forbidden(format!(
            "書類の置き場所 {} が symlink なので使えない",
            path.display()
        ))),
        _ => Ok(()),
    }
}

/// 企画の書類の一覧（相対パス、`/` 区切り）。隠しファイル、symlink、設定の `exclude_names` の
/// フォルダは出さない。
fn walk_docs(dir: &Path, prefix: &str, vault: &vault::VaultFiles, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        if out.len() >= LIST_DOCS_MAX {
            return;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        // 設定の `exclude_names` のフォルダは、画面の Vault と同じく出さない。
        if name.starts_with('.') || vault.excluded(&name) {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = match prefix {
            "" => name.clone(),
            _ => format!("{prefix}/{name}"),
        };
        if kind.is_dir() {
            walk_docs(&entry.path(), &path, vault, out);
        } else if kind.is_file() {
            out.push(path);
        }
    }
}

fn track_docs(track: &Track) -> Vec<String> {
    track
        .links
        .iter()
        .filter_map(|link| match &link.item {
            TrackItem::Doc(doc) => Some(doc.path.clone()),
            _ => None,
        })
        .collect()
}

fn track_issues(track: &Track) -> Vec<WorkRef> {
    track
        .links
        .iter()
        .filter_map(|link| match &link.item {
            TrackItem::Issue(item) => Some(WorkRef {
                project: track.project.clone(),
                repo: item.repo().clone(),
                issue: item.number(),
            }),
            _ => None,
        })
        .collect()
}

fn text_arg<'a>(arguments: &'a Value, key: &str) -> Result<&'a str, ApiError> {
    arguments[key]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| invalid(format!("{key} を指定する")))
}

fn idempotency(label: &str, now: Timestamp) -> IdempotencyKey {
    let random = RandomState::new().hash_one((label, now.unix_secs()));
    IdempotencyKey(format!("cloud-{label}-{:x}-{random:016x}", now.unix_secs()))
}

/// ツールが使う Track。
struct Scoped {
    track: Track,
    cloud: CloudTrack,
}

impl Service {
    /// クラウド接続を使えるようにする。1回だけ呼べる。
    pub fn enable_cloud(&self, access: CloudAccess) -> Result<(), String> {
        self.cloud
            .set(access)
            .map_err(|_| "クラウド接続はもう設定してある".to_string())?;
        self.settle_gateway_answers();
        Ok(())
    }

    /// 採用のラベル。掲示板の `adopted_label`（省くと「採用」）。Deck が採用の列の Track の Issue に付ける
    /// （`board_sync.rs`）。bot が拾う条件ではない（`dot_writes::adopted_work`）。
    pub(crate) fn pickup_label(&self) -> String {
        self.cloud
            .get()
            .and_then(CloudAccess::adopted_label)
            .unwrap_or(super::dot_writes::PICKUP_LABEL)
            .to_owned()
    }

    pub(crate) fn cloud_access(&self) -> Result<&CloudAccess, ApiError> {
        self.cloud
            .get()
            .ok_or_else(|| invalid("クラウド接続を有効にしていない（config.json の cloud_mcp）"))
    }

    /// `GET /v2/cloud`：オン・オフ、トークンの有無、クラウドで動かす Track。
    pub(crate) fn cloud_status(&self) -> Result<Value, ApiError> {
        let Some(access) = self.cloud.get() else {
            return Ok(json!({ "enabled": false, "tracks": [] }));
        };
        let tracks = lock(&self.inner).store.state()?.tracks;
        let cloud = lock(&access.state).clone();
        let list: Vec<Value> = cloud
            .tracks
            .iter()
            .map(|(id, entry)| {
                let track = tracks.iter().find(|t| t.id.0 == *id);
                json!({
                    "track": id,
                    "title": track.map(|t| t.title.clone()),
                    "project": track.map(|t| t.project.clone()),
                    "column": track.map(|t| t.column),
                    "open": track.is_some_and(open_for_cloud),
                    "reads": entry.reads,
                    "since": entry.since,
                    "thread": entry.thread,
                    "last_seen": entry.last_seen,
                })
            })
            .collect();
        Ok(json!({
            "enabled": true,
            "token": {
                "set": cloud.token_sha256.is_some(),
                "created_at": cloud.token_created_at,
            },
            "tracks": list,
            "board": self.cloud_board_status(access),
            "agents": self.cloud_agents_status(access),
        }))
    }

    /// `POST /v2/cloud/token`：トークンを作り直す。値はこの応答でだけ返す。
    pub(crate) fn cloud_new_token(&self) -> Result<Value, ApiError> {
        let access = self.cloud_access()?;
        let token = new_token(TOKEN_PREFIX).map_err(internal)?;
        let now = self.clock.now();
        let mut state = lock(&access.state);
        let mut next = state.clone();
        next.token_sha256 = Some(sha256_hex(token.as_bytes()));
        next.token_created_at = Some(now);
        access.save(&next)?;
        *state = next;
        // state を離してから failures を空にする（check_token と同じく、2つを同時に持たない）。
        drop(state);
        lock(&access.failures).clear();
        Ok(json!({
            "token": token,
            "created_at": now,
            "note": "この値はもう表示しない。クラウド環境の Network secrets（Authorization: Bearer）に貼る。前のトークンは使えなくなった。",
        }))
    }

    /// `DELETE /v2/cloud/token`：トークンを取り消す。
    pub(crate) fn cloud_revoke_token(&self) -> Result<Value, ApiError> {
        let access = self.cloud_access()?;
        let mut state = lock(&access.state);
        let mut next = state.clone();
        next.token_sha256 = None;
        next.token_created_at = None;
        access.save(&next)?;
        *state = next;
        Ok(json!({ "revoked": true }))
    }

    /// `PUT /v2/cloud/tracks/{track}`：Track に「クラウドで動かす」の印を付ける（付いていれば読めるものを
    /// 変える）。
    pub(crate) fn cloud_set_track(&self, id: &TrackId, body: &[u8]) -> Result<Value, ApiError> {
        let access = self.cloud_access()?;
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Body {
            #[serde(default)]
            reads: Option<CloudReads>,
        }
        let body: Body = match body.is_empty() {
            true => Body { reads: None },
            false => serde_json::from_slice(body)
                .map_err(|error| invalid(format!("本文が正しくない: {error}")))?,
        };
        let state = lock(&self.inner).store.state()?;
        let track = super::tracks::stored_track(&state, id)?;
        if !open_for_cloud(track) {
            return Err(invalid("Done の Track としまった Track には付けられない"));
        }
        let now = self.clock.now();
        let mut cloud = lock(&access.state);
        let mut next = cloud.clone();
        let entry = next.tracks.entry(id.0.clone()).or_insert(CloudTrack {
            reads: CloudReads::default(),
            since: now,
            thread: None,
            asks: Vec::new(),
            questions: BTreeMap::new(),
            last_seen: None,
        });
        if let Some(reads) = body.reads {
            entry.reads = reads;
        }
        let entry = entry.clone();
        access.save(&next)?;
        *cloud = next;
        Ok(json!({ "track": id, "reads": entry.reads, "since": entry.since }))
    }

    /// `DELETE /v2/cloud/tracks/{track}`：印を外す。
    pub(crate) fn cloud_clear_track(&self, id: &TrackId) -> Result<Value, ApiError> {
        let access = self.cloud_access()?;
        let mut cloud = lock(&access.state);
        let mut next = cloud.clone();
        let removed = next.tracks.remove(&id.0).is_some();
        if removed {
            access.save(&next)?;
            *cloud = next;
        }
        Ok(json!({ "track": id, "removed": removed }))
    }

    /// 印のある Track。Done になった、しまった、なくなった Track は断る。
    fn cloud_scoped(&self, arguments: &Value) -> Result<Scoped, ApiError> {
        let access = self.cloud_access()?;
        let id = TrackId(text_arg(arguments, "track")?.into());
        let entry = lock(&access.state).tracks.get(&id.0).cloned();
        let not_cloud = || {
            forbidden(format!(
                "Track {id} はクラウドで動かしている Track ではない（deck_state の tracks から選ぶ）"
            ))
        };
        let entry = entry.ok_or_else(not_cloud)?;
        let state = lock(&self.inner).store.state()?;
        let track = state
            .tracks
            .into_iter()
            .find(|t| t.id == id)
            .filter(open_for_cloud)
            .ok_or_else(not_cloud)?;
        Ok(Scoped {
            track,
            cloud: entry,
        })
    }

    /// 印のある Track の記録を書き換える。
    fn cloud_update(
        &self,
        id: &TrackId,
        change: impl FnOnce(&mut CloudTrack),
    ) -> Result<(), ApiError> {
        let access = self.cloud_access()?;
        let mut cloud = lock(&access.state);
        let mut next = cloud.clone();
        let Some(entry) = next.tracks.get_mut(&id.0) else {
            return Ok(());
        };
        change(entry);
        access.save(&next)?;
        *cloud = next;
        Ok(())
    }

    /// クラウドで動かす Track なら、その報告のスレッド（まだなければ `Some(None)`）。クラウドで動かさない
    /// Track と、クラウド接続を使っていないときは `None`（作業の節目、`tracks/progress.rs`）。
    pub(crate) fn cloud_thread(&self, id: &TrackId) -> Option<Option<ThreadId>> {
        let access = self.cloud.get()?;
        let cloud = lock(&access.state);
        cloud.tracks.get(&id.0).map(|entry| entry.thread.clone())
    }

    /// クラウドで動かす Track の報告のスレッドを覚える（作業の節目で作ったとき）。
    pub(crate) fn set_cloud_thread(&self, id: &TrackId, thread: ThreadId) -> Result<(), ApiError> {
        self.cloud_update(id, |entry| entry.thread = Some(thread))
    }

    fn cloud_seen(&self, id: &TrackId) {
        let now = self.clock.now();
        if let Err(error) = self.cloud_update(id, |entry| entry.last_seen = Some(now)) {
            eprintln!(
                "deck-service: クラウドの最後の時刻を残せない: {}",
                error.message
            );
        }
    }

    /// MCP の `tools/call`（`crate::cloud`）。
    pub(crate) fn cloud_call(
        self: &Arc<Self>,
        name: &str,
        arguments: &Value,
    ) -> Result<Value, ApiError> {
        if name.starts_with("board_") {
            return Err(forbidden(format!(
                "{name} は Track のトークンでは使えない（掲示板のトークンで使う）"
            )));
        }
        if name == "deck_state" {
            return self.cloud_state();
        }
        if name == "host_status" {
            return self.cloud_host_status();
        }
        let scoped = self.cloud_scoped(arguments)?;
        let result = match name {
            "deck_work" => self.cloud_work(&scoped, arguments),
            "list_docs" => self.cloud_list_docs(&scoped),
            "read_doc" => self.cloud_read_doc(&scoped, arguments),
            "doc_write" => self.cloud_write_doc(&scoped, arguments),
            "report_progress" => self.cloud_report(&scoped, arguments),
            "ask_user" => self.cloud_ask(&scoped, arguments),
            "get_answers" => self.cloud_answers(&scoped),
            _ => Err(not_found(format!("{name} というツール"))),
        };
        self.cloud_seen(&scoped.track.id);
        result
    }

    /// `deck_state`：印のある Track の分だけ。
    fn cloud_state(&self) -> Result<Value, ApiError> {
        let access = self.cloud_access()?;
        let cloud = lock(&access.state).tracks.clone();
        let snapshot = self.snapshot()?;
        let tracks: Vec<Value> = snapshot
            .tracks
            .iter()
            .filter(|card| open_for_cloud(&card.track))
            .filter_map(|card| {
                let entry = cloud.get(&card.track.id.0)?;
                let track = &card.track;
                let items: Vec<Value> = track
                    .links
                    .iter()
                    .filter_map(|link| match &link.item {
                        TrackItem::Issue(item) | TrackItem::Pr(item) => {
                            let kind = match link.item {
                                TrackItem::Pr(_) => "pr",
                                _ => "issue",
                            };
                            let work = snapshot.works.iter().find(|w| {
                                w.work.project == track.project
                                    && &w.work.repo == item.repo()
                                    && w.work.issue == item.number()
                            });
                            Some(json!({
                                "kind": kind,
                                "repo": format!("{}/{}", item.repo().owner, item.repo().name),
                                "number": item.number().0,
                                "title": work.map(|w| w.title.clone()),
                                "column": work.map(|w| w.column),
                                "pr": work.and_then(|w| w.pr.clone()),
                            }))
                        }
                        TrackItem::Doc(_) => None,
                    })
                    .collect();
                Some(json!({
                    "id": track.id,
                    "project": track.project,
                    "title": track.title,
                    "column": track.column,
                    "reads": entry.reads,
                    "items": items,
                    "docs": if entry.reads.track_docs || entry.reads.project_docs { json!(self.cloud_track_docs(track)) } else { json!([]) },
                    "pr": card.pr,
                    "open_attention": card.open_attention,
                    "since": entry.since,
                }))
            })
            .collect();
        Ok(json!({
            "generated_at": snapshot.generated_at,
            "note": "クラウドで動かしている Track だけを出す。ほかのツールは track に、ここの id を渡す。GitHub で見える節目と列は Deck が書く。詰まったことと GitHub に出ない進み具合は report_progress で知らせ、利用者が要る判断は ask_user で聞き、get_answers で答えを確かめる。",
            "tracks": tracks,
        }))
    }

    /// `host_status`：サービスの PC（本番・CI・bot の PC）の状態を、読み取りだけで返す。クラウドの
    /// エージェントには SSH や Tailscale の鍵を渡さず、ハードの様子は
    /// ここで見せる。ほかの企画のセッションの名前やコマンドの名前は出さず、数だけにする。マージキューは
    /// 印のある Track の PR の分だけ。
    fn cloud_host_status(&self) -> Result<Value, ApiError> {
        let access = self.cloud_access()?;
        let cloud = lock(&access.state).tracks.clone();
        let status = self.host_status()?;
        let snapshot = self.snapshot()?;
        let state = lock(&self.inner).store.state()?;
        // 印のある Track の PR：つないだ PR と、つないだ Issue の作業の PR。
        let mut prs: Vec<(ProjectId, RepoRef, u32)> = Vec::new();
        for card in snapshot
            .tracks
            .iter()
            .filter(|card| open_for_cloud(&card.track) && cloud.contains_key(&card.track.id.0))
        {
            let track = &card.track;
            for link in &track.links {
                match &link.item {
                    TrackItem::Pr(item) => {
                        prs.push((track.project.clone(), item.repo().clone(), item.number().0));
                    }
                    TrackItem::Issue(item) => {
                        let pr = snapshot.works.iter().find_map(|w| {
                            (w.work.project == track.project
                                && &w.work.repo == item.repo()
                                && w.work.issue == item.number())
                            .then_some(w.pr.as_ref())
                            .flatten()
                        });
                        if let Some(pr) = pr {
                            prs.push((track.project.clone(), item.repo().clone(), pr.number));
                        }
                    }
                    TrackItem::Doc(_) => {}
                }
            }
        }
        let queue: Vec<Value> = state
            .merge_queue
            .iter()
            .filter(|entry| {
                prs.iter().any(|(project, repo, number)| {
                    &entry.project == project
                        && same_repo(entry.pr.repo(), repo)
                        && entry.pr.number().0 == *number
                })
            })
            .map(|entry| {
                json!({
                    "repo": format!("{}/{}", entry.pr.repo().owner, entry.pr.repo().name),
                    "number": entry.pr.number().0,
                    "state": entry.state,
                    "label": entry.state_label(),
                    "message": entry.message,
                    "merge_sha": entry.merge_sha,
                    "updated_at": entry.updated_at,
                })
            })
            .collect();
        let count = |kind: HostJobKind, busy: bool| {
            status
                .jobs
                .iter()
                .filter(|job| job.kind == kind && (!busy || job.busy))
                .count()
        };
        let cpu = &status.cpu;
        Ok(json!({
            "generated_at": status.generated_at,
            "host": status.host,
            "cpu": {
                "cores": cpu.cores,
                "used_percent": cpu.used_permille / 10,
                "load_1m": cpu.load_1m_centi.map(|load| f64::from(load) / 100.0),
                "temperature_c": cpu.temperature_c,
            },
            "memory": {
                "total_mib": status.memory.total_mib,
                "used_mib": status.memory.used_mib,
                "swap_used_mib": status.memory.swap_used_mib,
            },
            "disks": status.disks.iter().map(|disk| json!({
                "mount": disk.mount,
                "total_mib": disk.total_mib,
                "used_mib": disk.used_mib,
            })).collect::<Vec<_>>(),
            "gpus": status.gpus.iter().map(|gpu| json!({
                "name": gpu.name,
                "memory_total_mib": gpu.memory_total_mib,
                "memory_used_mib": gpu.memory_used_mib,
                "utilization_percent": gpu.utilization_percent,
            })).collect::<Vec<_>>(),
            "ci": {
                "runners": count(HostJobKind::Ci, false),
                "busy": count(HostJobKind::Ci, true),
            },
            "claude_processes": {
                "live": status.live_processes,
                "max": status.max_live_processes,
            },
            "merge_queue": queue,
            "note": status.note,
            "how_to": "読み取りだけ。本番のログ、デプロイ、Mac や iPhone での Swift のビルドなど実機が要ることは、この PC の bot に任せる（Deck が起こした作業なら返答に書けば bot に届く。そうでなければ report_progress か ask_user で頼む）。",
        }))
    }

    fn cloud_work(self: &Arc<Self>, scoped: &Scoped, arguments: &Value) -> Result<Value, ApiError> {
        if !scoped.cloud.reads.work {
            return Err(forbidden("この Track では Issue と PR を読めない"));
        }
        let issues = track_issues(&scoped.track);
        let work = match (arguments["repo"].as_str(), arguments["issue"].as_u64()) {
            (Some(repo), Some(issue)) => {
                let (owner, name) = repo
                    .split_once('/')
                    .ok_or_else(|| invalid("repo は owner/name"))?;
                issues
                    .into_iter()
                    .find(|w| {
                        w.repo.owner == owner.to_lowercase()
                            && w.repo.name == name.to_lowercase()
                            && u64::from(w.issue.0) == issue
                    })
                    .ok_or_else(|| forbidden("その Issue はこの Track につないでいない"))?
            }
            (None, None) if issues.len() == 1 => {
                issues.into_iter().next().unwrap_or_else(|| unreachable!())
            }
            (None, None) if issues.is_empty() => {
                return Err(invalid("この Track には Issue をつないでいない"));
            }
            _ => {
                return Err(invalid(
                    "Issue が複数あるので repo（owner/name）と issue を指定する",
                ));
            }
        };
        let detail = self.work_detail(&work, Detail::Full)?;
        Ok(crate::mcp::work_summary_of(detail))
    }

    /// クラウドのエージェントに見せる、Track につないだ書類。つなぐ側（`add_track_link` や dot の書き込み）は
    /// パスの形しか確かめないので、設定の `exclude_names` のフォルダを通る書類もつなげる。それらは
    /// `deck_state`・`list_docs`・読み書きの許しのどれでも、ここで除いて出さない。
    fn cloud_track_docs(&self, track: &Track) -> Vec<String> {
        track_docs(track)
            .into_iter()
            .filter(|path| !self.vault.excludes_path(path))
            .collect()
    }

    /// 書類のパスの形と、設定の `exclude_names` のフォルダを通らないかを、ファイルに触れる前に確かめる。
    /// 除くフォルダの中にファイルやフォルダがあるかどうかで、断る理由が変わらないようにする。
    fn doc_path_usable(&self, path: &str) -> Result<(), ApiError> {
        check_doc_path(path)?;
        if self.vault.excludes_path(path) {
            return Err(forbidden(format!(
                "{path} は除くフォルダを通るので使えない"
            )));
        }
        Ok(())
    }

    /// 読める書類か。`exists` が `false` なら、まだない書類を新しく作るとき。
    fn doc_allowed(&self, scoped: &Scoped, path: &str, exists: bool) -> Result<(), ApiError> {
        let reads = scoped.cloud.reads;
        if reads.project_docs {
            return Ok(());
        }
        if !reads.track_docs {
            return Err(forbidden("この Track では書類を扱えない"));
        }
        if self
            .cloud_track_docs(&scoped.track)
            .iter()
            .any(|p| p == path)
        {
            return Ok(());
        }
        match exists {
            // 新しく作る書類は、作ったあと Track につなぐ。
            false => Ok(()),
            true => Err(not_linked(path)),
        }
    }

    fn cloud_list_docs(&self, scoped: &Scoped) -> Result<Value, ApiError> {
        let access = self.cloud_access()?;
        let reads = scoped.cloud.reads;
        if !reads.track_docs && !reads.project_docs {
            return Err(forbidden("この Track では書類を扱えない"));
        }
        let project = &scoped.track.project;
        let linked: Vec<Value> = self
            .cloud_track_docs(&scoped.track)
            .into_iter()
            .map(|path| {
                let exists =
                    doc_file(&access.docs_root, project, &path).is_ok_and(|file| file.is_file());
                json!({ "path": path, "exists": exists })
            })
            .collect();
        let mut all = Vec::new();
        if reads.project_docs {
            check_project_dir(project)?;
            let dir = access.docs_root.join(&project.0);
            no_symlink(&dir)?;
            walk_docs(&dir, "", &self.vault, &mut all);
        }
        Ok(json!({
            "track_docs": linked,
            "project_docs": if reads.project_docs { json!(all) } else { Value::Null },
            "truncated": all.len() >= LIST_DOCS_MAX,
        }))
    }

    fn cloud_read_doc(&self, scoped: &Scoped, arguments: &Value) -> Result<Value, ApiError> {
        let access = self.cloud_access()?;
        let path = text_arg(arguments, "path")?;
        let project = &scoped.track.project;
        // 除くフォルダかどうかは、ファイルに触れる前に確かめる。
        self.doc_path_usable(path)?;
        doc_file(&access.docs_root, project, path)?;
        self.doc_allowed(scoped, path, true)?;
        let Some(bytes) = read_doc_checked(&access.docs_root, project, path)? else {
            return Ok(json!({ "path": path, "exists": false, "version": Value::Null }));
        };
        let text = String::from_utf8(bytes.clone())
            .map_err(|_| invalid(format!("{path} は UTF-8 の文章ではない")))?;
        Ok(json!({
            "path": path,
            "exists": true,
            "version": doc_version(&bytes),
            "text": text,
        }))
    }

    fn cloud_write_doc(&self, scoped: &Scoped, arguments: &Value) -> Result<Value, ApiError> {
        let access = self.cloud_access()?;
        let path = text_arg(arguments, "path")?;
        let text = arguments["text"]
            .as_str()
            .ok_or_else(|| invalid("text を指定する"))?;
        if text.len() > DOC_WRITE_MAX_BYTES {
            return Err(invalid(format!("text は {DOC_WRITE_MAX_BYTES} バイトまで")));
        }
        let project = &scoped.track.project;
        // 除くフォルダかどうかは、ファイルに触れる前に確かめる。
        self.doc_path_usable(path)?;
        // 先に、作らずに場所を確かめる（範囲の外にフォルダを作らない）。
        doc_file(&access.docs_root, project, path)?;
        // 中身を読む前に、書ける範囲かを確かめる。つないでいない書類は、新しく作るときだけ書ける（あるか
        // どうかは、読まずに確かめる）。
        self.doc_allowed(scoped, path, false)?;
        let may_overwrite = self.doc_allowed(scoped, path, true).is_ok();
        let now = self.clock.now();
        let created = write_doc_checked(
            &access.docs_root,
            self.vault.write_lock(),
            &DocWrite {
                project,
                path,
                text: text.as_bytes(),
                expected: arguments["version"].as_str(),
                may_overwrite,
            },
            now,
        )?;
        eprintln!(
            "deck-service: クラウドのエージェントが書類を書いた: {project}/{path}（Track {}）",
            scoped.track.id
        );
        let mut linked = false;
        let reads = scoped.cloud.reads;
        let already = track_docs(&scoped.track).iter().any(|p| p == path);
        if created && reads.track_docs && !already {
            self.add_track_link(
                &scoped.track.id,
                TrackLinkRequest {
                    item: TrackItem::Doc(DocItem { path: path.into() }),
                    idempotency_key: idempotency("doc", now),
                },
            )?;
            linked = true;
        }
        Ok(json!({
            "path": path,
            "version": doc_version(text.as_bytes()),
            "created": created,
            "linked_to_track": linked,
        }))
    }

    fn cloud_report(&self, scoped: &Scoped, arguments: &Value) -> Result<Value, ApiError> {
        let text = text_arg(arguments, "text")?.trim();
        if text.chars().count() > REPORT_MAX_CHARS {
            return Err(invalid(format!("text は {REPORT_MAX_CHARS} 文字まで")));
        }
        let now = self.clock.now();
        let track = &scoped.track;
        if let Some(thread) = &scoped.cloud.thread {
            let posted = self.add_text_post(
                thread,
                &AddTextPostRequest {
                    idempotency_key: idempotency("report", now),
                    body: text.into(),
                    author: Some(AUTHOR.into()),
                },
            );
            match posted {
                Ok(post) => {
                    return Ok(json!({ "status": "posted", "thread": thread, "post": post.id }));
                }
                // スレッドが消えていれば、作り直す。
                Err(error) if error.kind == ApiErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        let created = self.create_text_thread(
            &track.project,
            &CreateTextThreadRequest {
                idempotency_key: idempotency("thread", now),
                title: format!("クラウドの作業：{}", track.title),
                body: text.into(),
                author: Some(AUTHOR.into()),
                anchor: Some(ThreadAnchor {
                    channel: ChannelRef::Track(track.id.clone()),
                    message: None,
                }),
            },
        )?;
        let thread = created.thread.clone();
        self.cloud_update(&track.id, |entry| entry.thread = Some(thread.clone()))?;
        Ok(json!({ "status": "posted", "thread": created.thread, "post": created.first_post.id }))
    }

    fn cloud_ask(&self, scoped: &Scoped, arguments: &Value) -> Result<Value, ApiError> {
        let mut input = arguments.clone();
        if let Some(object) = input.as_object_mut() {
            object.remove("track");
        }
        let now = self.clock.now();
        let track = &scoped.track;
        let ask = parse_ask(&input, now, &self.cloud_track_asker(&track.id))?;
        let note = ask_note(&ask);
        let prefix = format!("{CLOUD_ASK_PREFIX}{}:", track.id.0);
        // 判断待ちには Track の名前を頭に付けて保存するので、同じ問いかは、頭を付ける前の文を別に
        // 覚えたもの（`questions`）で比べる。Track の名前が変わっても同じ問いと分かる。覚えていない
        // 前の版の判断待ちは、今の名前の頭を付けた文とそのまま比べる（名前の中の「］」で切り違えない
        // よう、後ろが合うかでは比べない）。
        let question = ask.question.clone();
        // 問いはコードの囲みや見出しで始まることがあるので、頭は別の行にして Markdown を崩さない。
        let shown = format!("［クラウド：{}］\n\n{question}", track.title);
        let shown_before = format!("［クラウド：{}］{question}", track.title);
        let same_question = |item: &AttentionItem| match scoped.cloud.questions.get(&item.id.0) {
            Some(asked) => *asked == question,
            None => item.ask == shown || item.ask == shown_before,
        };
        let (id, superseded) = {
            let mut inner = lock(&self.inner);
            // 同じ問い・前提が変わった問いの扱いは dot と同じ（`prepare_ask`）。
            let mine = |id: &AttentionId| id.0.starts_with(&prefix);
            let Prepared {
                waiting,
                replaces,
                superseded,
                mut events,
            } = prepare_ask(inner.store.as_ref(), &ask, mine, same_question, now)?;
            let Ask {
                question: _,
                options,
                multi_select,
                recommended,
                kind,
                deadline,
                on_timeout,
                premise,
                replaces: _,
                risk,
                reversal,
                high_impact,
            } = ask;
            let id = match waiting {
                Some(id) => id,
                None => {
                    let random = RandomState::new().hash_one((&question, &options));
                    let id = AttentionId(format!("{prefix}{:x}-{random:016x}", now.unix_secs()));
                    let item = AttentionItem {
                        id: id.clone(),
                        kind,
                        status: AttentionStatus::Open,
                        ask: shown.clone(),
                        options,
                        multi_select,
                        recommended,
                        // 企画の判断待ちとして出すために、Track の Issue を付ける。
                        work: track_issues(track).into_iter().next(),
                        session: None,
                        permission: None,
                        answer: None,
                        created_at: now,
                        resolved_at: None,
                        deadline,
                        on_timeout,
                        premise,
                        replaces,
                        resolution: None,
                        risk,
                        high_impact,
                        by_policy: None,
                        reversal,
                        display: None,
                        suggestion: None,
                    };
                    events.push(DeckEvent::AttentionOpened(item));
                    id
                }
            };
            self.record_all(&mut inner, now, events)?;
            (id, superseded)
        };
        let remembered = id.clone();
        self.cloud_update(&track.id, |entry| {
            if !entry.asks.contains(&remembered) {
                entry.asks.push(remembered.clone());
            }
            entry
                .questions
                .entry(remembered.0)
                .or_insert_with(|| question.clone());
            let extra = entry.asks.len().saturating_sub(ASKS_KEPT);
            entry.asks.drain(..extra);
            let kept: BTreeSet<&str> = entry.asks.iter().map(|id| id.0.as_str()).collect();
            entry.questions.retain(|id, _| kept.contains(id.as_str()));
        })?;
        Ok(asked_reply(
            &id,
            &superseded,
            "利用者の判断待ちに出した。答えは届かないので、しばらくしてから get_answers で確かめる。待つ間は、答えに関わらない作業を進める。同じ質問を繰り返し呼ばない。",
            note,
        ))
    }

    fn cloud_answers(&self, scoped: &Scoped) -> Result<Value, ApiError> {
        let now = self.clock.now();
        let inner = lock(&self.inner);
        let answers: Vec<Value> = scoped
            .cloud
            .asks
            .iter()
            .filter_map(|id| inner.store.attention(id).ok())
            .map(|item| {
                let answer = match &item.answer {
                    Some(AttentionAnswer::Choice(choice)) => {
                        let mut answer = json!({
                            "chosen": choice
                                .indexes
                                .iter()
                                .filter_map(|&index| item.options.get(index as usize))
                                .collect::<Vec<_>>(),
                        });
                        // 修正して選んだときは、直してほしいことを添える。
                        if let Some(edits) = &choice.edits {
                            answer["edits"] = edits.trim().into();
                        }
                        answer
                    }
                    Some(AttentionAnswer::Text(text)) => json!({ "text": text.text }),
                    // 戻し方のない戻せない判断は、戻し方を付けて聞き直すよう添える（#268③）。
                    Some(AttentionAnswer::Dismiss(_))
                        if super::attention_timeout::refuses_proceeding(&item) =>
                    {
                        json!({ "dismissed": true, "reask": super::attention_timeout::ROLLBACK_REASK })
                    }
                    Some(AttentionAnswer::Dismiss(_)) => json!({ "dismissed": true }),
                    _ => Value::Null,
                };
                json!({
                    "attention": item.id,
                    "question": item.ask,
                    "options": item.options,
                    "status": item.status,
                    "answer": answer,
                    "asked_at": item.created_at,
                    "resolved_at": item.resolved_at,
                    "premise": item.premise,
                    "deadline": item.deadline,
                    "on_timeout": item.on_timeout,
                    "overdue": item.is_overdue(now),
                    "resolution": item.resolution,
                    "replaces": item.replaces,
                    "by_overnight": self.decided_overnight(&item.id),
                    "via": self.answered_via(&item.id),
                    "settled": self.settled_answer(&inner, &item.id),
                })
            })
            .collect();
        Ok(json!({
            "answers": answers,
            "note": "status が open の問いは、まだ答えがない（overdue が true なら期限を過ぎても待っている）。dismissed は答えずに閉じたもの。resolution が expired なら、利用者ではなく Deck が期限で閉じた（answered なら recommended の既定の案で進める、dismissed ならその判断が要る手順はやめる）。superseded は前提が変わって失効させたもの。answer に edits があれば、利用者はその案を直したうえで選んだ（修正して承認）ので、出し直さずに edits のとおり直して進める。by_overnight が true なら、利用者が寝ている間（おやすみモード）に、reversible の印に従って Deck が recommended を選んだ（利用者が選んだものではなく、朝に戻すよう頼まれることがある）。by_overnight は今の夜と最後の夜の分だけ持つので、それより前に答えた問いでは false になる。via があれば、窓口のエージェント（Duet など）が利用者の答えとして届けたもの（approval は届けた側が書いた根拠）。settled があれば、似た質問に違う答えが出ていたので、利用者があとから settled.answer のとおりに決めた（settled.edits は添えて直してほしいこと）。answer でなくそちらに合わせて進め、もう進めた作業は自分の判断で戻さず、戻す必要があれば ask_user で聞く。",
        }))
    }
}

/// Track につないでいない書類を断る。
fn not_linked(path: &str) -> ApiError {
    forbidden(format!("{path} はこの Track につないだ書類ではない"))
}

/// 書類のフォルダを、置き場所から symlink をたどらずに開き、最後の名前と返す。パスは [`doc_file`] で
/// 確かめ済みのもの。`create` なら、ないフォルダを作る。
fn open_doc_dir<'a>(
    root: &Path,
    project: &ProjectId,
    path: &'a str,
    create: bool,
) -> Result<(DocDir, &'a str), ApiError> {
    let (folders, name) = split_path(path);
    let mut parts = vec![project.0.as_str()];
    parts.extend(folders);
    Ok((open_dir_beneath(root, &parts, path, create)?, name))
}

/// [`Service::cloud_read_doc`] の、パスと読める範囲を確かめたあと。確かめたパスを置き場所から symlink を
/// たどらずに開き直して、[`DOC_READ_MAX_BYTES`] まで読む。なければ `None`。
fn read_doc_checked(
    root: &Path,
    project: &ProjectId,
    path: &str,
) -> Result<Option<Vec<u8>>, ApiError> {
    match open_doc_dir(root, project, path, false) {
        Ok((dir, name)) => dir.read(name, DOC_READ_MAX_BYTES),
        Err(error) if error.kind == ApiErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// クラウドから書く書類。
struct DocWrite<'a> {
    project: &'a ProjectId,
    path: &'a str,
    text: &'a [u8],
    /// 読んだときの版。新しく作るときは `None`。
    expected: Option<&'a str>,
    /// すでにある書類を上書きしてよいか（Track につないだ書類か、企画の書類を全部読めるか）。`false` なら
    /// 新しく作るときだけ書け、今の中身は読まない。
    may_overwrite: bool,
}

/// [`Service::cloud_write_doc`] の、パスと書ける範囲を確かめたあと。新しく作ったら `true`。
///
/// `writing`（Vault の書き込みのロック）を、今の中身を読んでから置き換えるまで持つので、Deck での保存や
/// 他のクラウドの書き込みと、版の確かめと置き換えの間で混ざらない。読むのも、前の中身を残すのも、置くのも
/// 開いたフォルダのハンドルの上で行う。新しい書類は `linkat` で置き、同時に作られたファイルを上書きしない。
fn write_doc_checked(
    root: &Path,
    writing: &Mutex<()>,
    doc: &DocWrite<'_>,
    now: Timestamp,
) -> Result<bool, ApiError> {
    let DocWrite {
        project,
        path,
        text,
        expected,
        may_overwrite,
    } = *doc;
    let _writing = lock(writing);
    let dir = match open_doc_dir(root, project, path, false) {
        Ok((dir, _)) => Some(dir),
        Err(error) if error.kind == ApiErrorKind::NotFound => None,
        // 上書きできない書類では、途中に何があるかを見せない。
        Err(_) if !may_overwrite => return Err(not_linked(path)),
        Err(error) => return Err(error),
    };
    let (_, name) = split_path(path);
    let current = match &dir {
        None => None,
        Some(dir) if may_overwrite => dir.read(name, DOC_READ_MAX_BYTES)?,
        // つないでいない書類は、何があるか（フォルダか、大きすぎるか など）を見せずに断る。
        Some(dir) => match dir.exists(name) {
            Ok(false) => None,
            Ok(true) | Err(_) => return Err(not_linked(path)),
        },
    };
    match (&current, expected) {
        (Some(bytes), Some(version)) if doc_version(bytes) == version => {}
        (Some(bytes), Some(_)) => {
            return Err(api_error(
                ApiErrorKind::Conflict,
                format!(
                    "{path} は読んだあとに書き換わった（今の版 {}）。read_doc で読み直して、変更を合わせてから書く",
                    doc_version(bytes)
                ),
            ));
        }
        (Some(_), None) => {
            return Err(api_error(
                ApiErrorKind::Conflict,
                format!("{path} はもうある。read_doc で読み、その version を渡して書く"),
            ));
        }
        (None, Some(_)) => {
            return Err(api_error(
                ApiErrorKind::Conflict,
                format!("{path} はない（消された）。新しく作るなら version を省く"),
            ));
        }
        (None, None) => {}
    }
    let dir = match dir {
        Some(dir) => dir,
        None => open_doc_dir(root, project, path, true)?.0,
    };
    let Some(bytes) = &current else {
        let tmp = dir.write_tmp(name, text)?;
        // `linkat` は置き先があれば失敗するので、SMB などで同時に作られたファイルを上書きしない。
        let placed = dir.link_new(&tmp, name);
        let _ = dir.remove(&tmp);
        return match placed {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Err(api_error(
                ApiErrorKind::Conflict,
                format!(
                    "{path} は作る途中に他で作られた。read_doc で読み、その version を渡して書く"
                ),
            )),
            Err(error) => Err(internal(error)),
        };
    };
    keep_history(
        root,
        &project.0,
        path,
        bytes,
        &doc_version(bytes),
        now.unix_secs(),
    )?;
    let tmp = dir.write_tmp(name, text)?;
    if let Err(error) = dir.replace(&tmp, name) {
        let _ = dir.remove(&tmp);
        return Err(internal(error));
    }
    Ok(false)
}

/// クラウドから使える Track か（Done でなく、しまっていない）。
fn open_for_cloud(track: &Track) -> bool {
    track.column != Column::Done && track.archived_at.is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_compares_whole_strings() {
        assert!(same("abc", "abc"));
        assert!(!same("abc", "abd"));
        assert!(!same("abc", "abcd"));
    }

    #[test]
    fn tokens_are_random_and_prefixed() {
        let a = new_token(TOKEN_PREFIX).unwrap();
        let b = new_token(TOKEN_PREFIX).unwrap();
        assert!(a.starts_with(TOKEN_PREFIX));
        assert_eq!(a.len(), TOKEN_PREFIX.len() + 64);
        assert_ne!(a, b);
    }

    #[test]
    fn doc_file_refuses_outside_and_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("docs");
        let project = ProjectId("PD-DEV-0001".into());
        for bad in [
            "../x.md",
            "/etc/passwd",
            "a/../../x",
            "a//b",
            "a\\b",
            "%2e%2e/x",
        ] {
            assert!(doc_file(&root, &project, bad).is_err(), "{bad}");
        }
        assert!(doc_file(&root, &ProjectId("../x".into()), "a.md").is_err());
        let ok = doc_file(&root, &project, "notes/a.md").unwrap();
        assert!(ok.starts_with(root.join("PD-DEV-0001")));
        #[cfg(unix)]
        {
            let outside = dir.path().join("outside");
            fs::create_dir_all(&outside).unwrap();
            fs::create_dir_all(root.join("PD-DEV-0001")).unwrap();
            std::os::unix::fs::symlink(&outside, root.join("PD-DEV-0001").join("link")).unwrap();
            assert!(doc_file(&root, &project, "link/x.md").is_err());
            assert!(!outside.join("x.md").exists());
        }
    }

    /// 置き場所の下の `dir` に残ったファイルの名前（並べ替え済み）。
    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[cfg(unix)]
    #[test]
    fn doc_reads_and_writes_refuse_symlinks_swapped_in_after_the_check() {
        let dir = tempfile::tempdir().unwrap();
        let docs = dir.path().join("docs");
        let root = docs.join("PD-DEV-0001");
        let project = ProjectId("PD-DEV-0001".into());
        let writing = Mutex::new(());
        let now = Timestamp::from_unix_secs(1_000).unwrap();
        fs::create_dir_all(root.join("notes")).unwrap();
        fs::write(root.join("notes/plan.md"), "inside").unwrap();
        let outside = dir.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("plan.md"), "secret").unwrap();
        let secret_version = doc_version(b"secret");
        let write = |path: &str, expected: Option<&str>, may_overwrite: bool| {
            write_doc_checked(
                &docs,
                &writing,
                &DocWrite {
                    project: &project,
                    path,
                    text: b"written",
                    expected,
                    may_overwrite,
                },
                now,
            )
        };
        assert_eq!(
            read_doc_checked(&docs, &project, "notes/plan.md").unwrap(),
            Some(b"inside".to_vec())
        );

        // パスを確かめたあと、読み書きする前に途中のフォルダを外への symlink へ差し替える。
        doc_file(&docs, &project, "notes/plan.md").unwrap();
        fs::rename(root.join("notes"), root.join("notes-old")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("notes")).unwrap();
        let error = read_doc_checked(&docs, &project, "notes/plan.md").unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::Forbidden, "{}", error.message);
        for (path, expected, may_overwrite) in [
            ("notes/plan.md", Some(secret_version.as_str()), true),
            ("notes/plan.md", Some("0000"), true),
            ("notes/new.md", None, true),
            ("notes/plan.md", Some(secret_version.as_str()), false),
            ("notes/new.md", None, false),
        ] {
            let error = write(path, expected, may_overwrite).unwrap_err();
            assert_eq!(
                error.kind,
                ApiErrorKind::Forbidden,
                "{path}: {}",
                error.message
            );
            assert!(!error.message.contains(&secret_version), "外の版を見せない");
        }
        assert_eq!(names_in(&outside), ["plan.md"], "外に書かない");
        assert_eq!(
            fs::read_to_string(outside.join("plan.md")).unwrap(),
            "secret"
        );
        assert!(!docs.join(".history").exists(), "外の中身を残さない");

        // 戻すと書け、前の中身を残す。一時のファイルは残さない。
        fs::remove_file(root.join("notes")).unwrap();
        fs::rename(root.join("notes-old"), root.join("notes")).unwrap();
        assert!(!write("notes/plan.md", Some(&doc_version(b"inside")), true).unwrap());
        assert!(write("notes/new.md", None, true).unwrap());
        assert_eq!(names_in(&root.join("notes")), ["new.md", "plan.md"]);
        assert_eq!(fs::read(root.join("notes/plan.md")).unwrap(), b"written");
        let kept = docs
            .join(".history/PD-DEV-0001/notes")
            .join(format!("plan.md@1000-{}", doc_version(b"inside")));
        assert_eq!(fs::read(kept).unwrap(), b"inside");

        // つないでいない書類は、あるものの種類を見せずに断る（フォルダでも、ファイルでも同じ）。
        fs::create_dir_all(root.join("notes/folder.md")).unwrap();
        for path in ["notes/plan.md", "notes/folder.md", "notes/plan.md/x.md"] {
            let error = write(path, None, false).unwrap_err();
            assert_eq!(error.kind, ApiErrorKind::Forbidden, "{path}");
            assert_eq!(error.message, not_linked(path).message, "{path}");
        }
        // もうある書類に version なしで書いても、上書きせずに Conflict。
        assert_eq!(
            write("notes/plan.md", None, true).unwrap_err().kind,
            ApiErrorKind::Conflict
        );
    }

    #[test]
    fn concurrent_writes_keep_one_version_and_leave_no_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let docs = dir.path().join("docs");
        let notes = docs.join("PD-DEV-0001/notes");
        let project = ProjectId("PD-DEV-0001".into());
        let writing = Mutex::new(());
        let now = Timestamp::from_unix_secs(1_000).unwrap();
        fs::create_dir_all(&notes).unwrap();
        fs::write(notes.join("plan.md"), "first").unwrap();
        let first = doc_version(b"first");
        let texts: Vec<String> = (0..8).map(|n| format!("writer {n}")).collect();

        // 同じ版を読んだ8つの書き込みを同時に走らせる。置き換えられるのは1つだけで、ほかは Conflict。
        let results: Vec<Result<bool, ApiError>> = std::thread::scope(|scope| {
            let handles: Vec<_> = texts
                .iter()
                .map(|text| {
                    let (docs, writing, project, first) = (&docs, &writing, &project, &first);
                    scope.spawn(move || {
                        write_doc_checked(
                            docs,
                            writing,
                            &DocWrite {
                                project,
                                path: "notes/plan.md",
                                text: text.as_bytes(),
                                expected: Some(first),
                                may_overwrite: true,
                            },
                            now,
                        )
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let winners: Vec<&String> = texts
            .iter()
            .zip(&results)
            .filter(|(_, result)| matches!(result, Ok(false)))
            .map(|(text, _)| text)
            .collect();
        assert_eq!(winners.len(), 1, "{results:?}");
        for result in &results {
            if let Err(error) = result {
                assert_eq!(error.kind, ApiErrorKind::Conflict, "{}", error.message);
            }
        }
        let now_text = fs::read_to_string(notes.join("plan.md")).unwrap();
        assert_eq!(&now_text, winners[0], "置き換えた中身と版が合う");

        // 新しい書類を同時に作っても、置けるのは1つだけで、ほかは上書きせずに Conflict。
        let created: Vec<Result<bool, ApiError>> = std::thread::scope(|scope| {
            let handles: Vec<_> = texts
                .iter()
                .map(|text| {
                    let (docs, writing, project) = (&docs, &writing, &project);
                    scope.spawn(move || {
                        write_doc_checked(
                            docs,
                            writing,
                            &DocWrite {
                                project,
                                path: "notes/new.md",
                                text: text.as_bytes(),
                                expected: None,
                                may_overwrite: true,
                            },
                            now,
                        )
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(
            created.iter().filter(|r| matches!(r, Ok(true))).count(),
            1,
            "{created:?}"
        );
        assert!(
            created.iter().all(|r| r.as_ref().is_ok_and(|c| *c)
                || r.as_ref().is_err_and(|e| e.kind == ApiErrorKind::Conflict)),
            "{created:?}"
        );
        assert_eq!(
            names_in(&notes),
            ["new.md", "plan.md"],
            "一時のファイルを残さない"
        );
    }

    #[test]
    fn token_check_counts_failures() {
        let dir = tempfile::tempdir().unwrap();
        let access =
            CloudAccess::open(dir.path().join("cloud.json"), dir.path().join("docs")).unwrap();
        assert_eq!(access.check_token(Some("Bearer x")), TokenCheck::Denied);
        lock(&access.state).token_sha256 = Some(sha256_hex(b"pdc_good"));
        assert_eq!(access.check_token(Some("Bearer pdc_good")), TokenCheck::Ok);
        assert_eq!(access.check_token(Some("pdc_good")), TokenCheck::Denied);
        for _ in 0..FAILURE_LIMIT {
            access.check_token(Some("Bearer bad"));
        }
        assert_eq!(
            access.check_token(Some("Bearer bad")),
            TokenCheck::Throttled
        );
        assert_eq!(access.check_token(Some("Bearer pdc_good")), TokenCheck::Ok);
    }
}
