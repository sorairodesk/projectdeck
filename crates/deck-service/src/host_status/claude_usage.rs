//! Claude の5時間の利用枠の集計（#99、`GET /v2/host-status` の `claude_usage`）。
//!
//! # 元のデータ
//!
//! サービスの PC にある Claude Code の会話の記録（`<設定のフォルダ>/projects/**/*.jsonl`）。応答の行の
//! `message.usage`（入力・出力・キャッシュの作成と読み）と `timestamp` だけを読み、発言の中身は持たない。
//! Deck が動かしたものも、Deck の外で動かしたものも数える（利用枠は区別しないため）。
//!
//! - 設定のフォルダは、`CLAUDE_CONFIG_DIR`（カンマ区切りで複数）があればそれだけ、なければ
//!   `~/.config/claude` と `~/.claude` の両方（ccusage と同じ）。
//! - 読むのは、直近 [`LOOKBACK_SECS`] に書かれたファイルの、その範囲の行だけ。ファイルごとに読んだ
//!   位置を覚え、次からは書き足された分だけを読む。
//! - 同じ応答は、記録をまたいでも1回だけ数える（`message.id` と `requestId` の組で見分ける）。
//! - シンボリックリンクは辿らない。
//!
//! # ブロック
//!
//! ccusage の `blocks`（<https://ccusage.com/guide/blocks-reports>）と同じ決まりにする。最初の使用の
//! 時刻を UTC の「時」に切り下げたところから5時間で1つ。始まりから5時間を過ぎたか、前の使用から
//! 5時間あいた後の最初の使用で、次のブロックを始める。使う速さは最初と最後の使用の間で割り、見込みは
//! その速さがブロックの終わりまで続いたときの合計。
//!
//! # 金額（#526）
//!
//! ccusage の `auto`（<https://ccusage.com/guide/cost-modes>）と同じく、記録の行に `costUSD` があれば
//! それを使い、なければトークン数と単価表（[`super::claude_prices`]）から出す。API の単価に直した目安で、
//! サブスクリプションで払う額ではない。単価の分からないモデルの応答は金額に入れず、数だけ返す。
//!
//! # Claude のアカウント（#646）
//!
//! 5時間の枠はアカウントごとに別なので、`claude-accounts.json` に書いたアカウントのフォルダ
//! （`CLAUDE_CONFIG_DIR`）の記録は、既定の置き場とは別に数える（[`ClaudeUsageReader::usage_by_account`]）。
//! ブロック・金額・速さ・見込みはアカウントの中だけで出し、同じ応答を1回だけ数える決まりもアカウントの
//! 中で守る。`GET /v2/host-status` の `claude_usage` は、今までどおり既定の置き場の分だけを返す。
//!
//! 内訳は、モデルごとと、セッションごと。セッションは記録の行の `sessionId`（なければファイルの名前）で
//! 見分け、Deck のセッション（Deck が起動するときに `--session-id` で同じ ID を渡す）なら名前・企画・
//! Track を付ける。Deck の外のセッションは1行にまとめる。

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::hash::{Hash, Hasher};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use deck_api::{
    ClaudeTokens, ClaudeUsage, ClaudeUsageBlock, ClaudeUsageBreakdown, ClaudeUsageShare,
    ClaudeUsageShareKind, SessionId, Timestamp,
};
use serde::Deserialize;

mod trace_cost;

use super::SessionInfo;
use super::claude_prices::{Billable, PriceTable};

/// ブロックの長さ（5時間）。
pub(crate) const BLOCK_SECS: i64 = 5 * 60 * 60;
/// 数える範囲（3日）。目安の上限（終わったブロックの最大）も、この範囲から選ぶ。
pub(crate) const LOOKBACK_SECS: i64 = 3 * 24 * 60 * 60;
/// 返す終わったブロックの数。
const FINISHED_KEPT: usize = 12;
/// 記録のフォルダをたどる深さ（`projects/<作業フォルダ>/<セッション>/subagents/<記録>`）。
const MAX_DEPTH: usize = 4;
/// 1回に読む大きさ。
const CHUNK: usize = 1024 * 1024;
/// 内訳に1行ずつ出すセッションの数。残りは「ほか」にまとめる。
const SESSIONS_KEPT: usize = 15;

/// 応答1つの使用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UsageEntry {
    pub at: i64,
    /// 同じ応答を見分ける値（`message.id` と `requestId` のハッシュ）。どちらかがなければ `None`。
    pub key: Option<u64>,
    pub model: Option<String>,
    pub tokens: ClaudeTokens,
    /// Claude Code のセッションの ID（行の `sessionId`、なければ記録のファイルの名前）。
    pub session: Option<String>,
    /// キャッシュの書き込みのうち、1時間の分（記録が分けていなければ 0）。
    pub cache_write_1h: i64,
    /// 高速モードの応答。
    pub fast: bool,
    /// 記録にあった金額（10億分の1ドル）。
    pub stored_cost_nano: Option<i64>,
}

impl UsageEntry {
    /// 金額（10億分の1ドル）。記録の金額か、単価表から。単価が分からなければ `None`。
    fn cost_nano(&self, prices: &PriceTable) -> Option<i64> {
        if let Some(cost) = self.stored_cost_nano {
            return Some(cost);
        }
        if self.tokens.total() == 0 {
            return Some(0);
        }
        let usage = Billable {
            input: self.tokens.input,
            output: self.tokens.output,
            cache_write_1h: self.cache_write_1h,
            cache_write: self.tokens.cache_creation,
            cache_read: self.tokens.cache_read,
            fast: self.fast,
        };
        prices.cost_nano_usd(self.model.as_deref()?, &usage)
    }
}

/// 記録1つの、読んだ位置と読んだ使用。
struct FileState {
    read_to: u64,
    entries: Vec<UsageEntry>,
}

/// アカウント1つ（既定のログインは `None`）の利用枠。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountUsage {
    /// `claude-accounts.json` に書いたアカウントの名前。既定のログインは `None`。
    pub account: Option<String>,
    /// 記録の置き場が1つもなければ `None`（この PC でそのアカウントを使っていない）。
    pub usage: Option<ClaudeUsage>,
}

/// アカウントの今のブロックの残り（#683 で、枠が切れたら別のアカウントへ回すための読み手）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeBlockLeft {
    /// 既定のログインは `None`。
    pub account: Option<String>,
    /// 今のブロックの終わり。直近の5時間に使っていなければ `None`（枠はまるごと残っている）。
    pub ends_at: Option<Timestamp>,
    /// ブロックの終わりまでの秒数。今のブロックがなければ 0。
    pub secs_left: i64,
    /// 今のブロックで使った合計のトークン。
    pub used_tokens: i64,
    /// 上限の目安（終わったブロックの最大）。終わったブロックがなければ `None`。
    pub reference_tokens: Option<i64>,
    /// 目安までの残りのトークン（0 より下にはしない）。目安がなければ `None`。
    pub tokens_left: Option<i64>,
    /// 今の速さが続いたときの、ブロックの終わりまでの合計の見込み。
    pub projected_tokens: Option<i64>,
}

impl ClaudeBlockLeft {
    /// 数えた利用枠から、今のブロックの残りを出す。
    pub fn of(account: Option<String>, usage: &ClaudeUsage, now: Timestamp) -> Self {
        let current = usage.current.as_ref();
        let used_tokens = current.map_or(0, |block| block.tokens.total());
        let reference_tokens = usage.largest_finished_tokens.filter(|tokens| *tokens > 0);
        Self {
            account,
            ends_at: current.map(|block| block.ends_at),
            secs_left: current.map_or(0, |block| {
                (block.ends_at.unix_secs() - now.unix_secs()).max(0)
            }),
            used_tokens,
            reference_tokens,
            tokens_left: reference_tokens.map(|reference| (reference - used_tokens).max(0)),
            projected_tokens: current.and_then(|block| block.projected_tokens),
        }
    }
}

/// 会話の記録から利用枠の使用を数える。サービスに1つ持ち、読んだ位置を使い回す。
pub(crate) struct ClaudeUsageReader {
    roots: Vec<PathBuf>,
    /// 既定とは別に数える、アカウントの名前と記録の置き場（`<CLAUDE_CONFIG_DIR>/projects`）。
    accounts: Vec<(String, PathBuf)>,
    prices: PriceTable,
    files: Mutex<HashMap<PathBuf, FileState>>,
}

impl ClaudeUsageReader {
    /// 記録の置き場（`<設定のフォルダ>/projects`）を直接渡す（試験用）。
    pub fn new(roots: Vec<PathBuf>) -> Self {
        Self {
            roots,
            accounts: Vec::new(),
            prices: PriceTable::default(),
            files: Mutex::new(HashMap::new()),
        }
    }

    /// 金額に使う単価表を替える。
    pub fn with_prices(mut self, prices: PriceTable) -> Self {
        self.prices = prices;
        self
    }

    /// 環境変数（`CLAUDE_CONFIG_DIR` と `HOME`）から置き場を決める。
    pub fn from_env() -> Self {
        let config = std::env::var("CLAUDE_CONFIG_DIR").ok();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        Self::new(roots(config.as_deref(), home.as_deref()))
    }

    /// 既定とは別に数えるアカウント（名前と `CLAUDE_CONFIG_DIR`）を足す。既定の置き場と同じフォルダや、
    /// 同じフォルダの2度目は足さない（同じ記録を2つの枠に数えないため）。
    pub fn with_accounts(mut self, accounts: impl IntoIterator<Item = (String, PathBuf)>) -> Self {
        for (name, dir) in accounts {
            let root = dir.join("projects");
            let taken =
                self.roots.contains(&root) || self.accounts.iter().any(|(_, kept)| kept == &root);
            if !taken {
                self.accounts.push((name, root));
            }
        }
        self
    }

    /// いまの使用を数える。置き場が1つもなければ `None`（Claude Code を使っていない PC）。
    /// `sessions` は Deck のセッション（内訳に名前・企画・Track を付ける）。既定の置き場の分だけ。
    #[cfg(test)]
    pub fn usage(&self, now: Timestamp, sessions: &[SessionInfo]) -> Option<ClaudeUsage> {
        self.usage_by_account(now, sessions)
            .into_iter()
            .next()
            .and_then(|account| account.usage)
    }

    /// アカウントごとに数える。最初が既定のログイン（`account` が `None`）で、そのあとに足した順。
    /// ブロックと同じ応答の見分けは、アカウントの中だけで行う。
    pub fn usage_by_account(&self, now: Timestamp, sessions: &[SessionInfo]) -> Vec<AccountUsage> {
        let groups: Vec<(Option<&str>, Vec<&PathBuf>)> =
            std::iter::once((None, self.roots.as_slice()))
                .chain(
                    self.accounts
                        .iter()
                        .map(|(name, root)| (Some(name.as_str()), std::slice::from_ref(root))),
                )
                .map(|(name, roots)| (name, roots.iter().filter(|root| root.is_dir()).collect()))
                .collect();
        let since = now.unix_secs() - LOOKBACK_SECS;
        let fresh_after =
            SystemTime::UNIX_EPOCH + Duration::from_secs(u64::try_from(since).unwrap_or_default());
        let paths: Vec<Vec<PathBuf>> = groups
            .iter()
            .map(|(_, roots)| {
                let mut paths = Vec::new();
                for root in roots {
                    collect_logs(root, 0, fresh_after, &mut paths);
                }
                paths
            })
            .collect();

        let mut files = self.files.lock().unwrap_or_else(PoisonError::into_inner);
        let seen: HashSet<&PathBuf> = paths.iter().flatten().collect();
        files.retain(|path, _| seen.contains(path));
        for path in paths.iter().flatten() {
            let state = files.entry(path.clone()).or_insert(FileState {
                read_to: 0,
                entries: Vec::new(),
            });
            read_new_lines(path, state);
            state.entries.retain(|entry| entry.at >= since);
        }
        groups
            .iter()
            .zip(&paths)
            .map(|((name, roots), paths)| {
                let usage = (!roots.is_empty()).then(|| {
                    let entries: Vec<&UsageEntry> = paths
                        .iter()
                        .filter_map(|path| files.get(path))
                        .flat_map(|state| &state.entries)
                        .collect();
                    summarize(entries, now, since, &self.prices, sessions)
                });
                AccountUsage {
                    account: name.map(str::to_owned),
                    usage,
                }
            })
            .collect()
    }
}

/// 記録の置き場を決める。
pub(crate) fn roots(config_dir: Option<&str>, home: Option<&Path>) -> Vec<PathBuf> {
    if let Some(dirs) = config_dir.filter(|dirs| !dirs.trim().is_empty()) {
        return dirs
            .split(',')
            .map(str::trim)
            .filter(|dir| !dir.is_empty())
            .map(|dir| Path::new(dir).join("projects"))
            .collect();
    }
    match home {
        Some(home) => vec![
            home.join(".config/claude/projects"),
            home.join(".claude/projects"),
        ],
        None => Vec::new(),
    }
}

/// `fresh_after` より後に書かれた `.jsonl` を集める。シンボリックリンクは辿らない。
fn collect_logs(dir: &Path, depth: usize, fresh_after: SystemTime, out: &mut Vec<PathBuf>) {
    let Ok(read) = fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            if depth + 1 < MAX_DEPTH {
                collect_logs(&path, depth + 1, fresh_after, out);
            }
        } else if kind.is_file()
            && path.extension().is_some_and(|ext| ext == "jsonl")
            && entry
                .metadata()
                .and_then(|meta| meta.modified())
                .is_ok_and(|modified| modified >= fresh_after)
        {
            out.push(path);
        }
    }
}

/// 前に読んだところから、書き足された行を読む。ファイルが縮んでいたら初めから読み直す。
/// 最後の行が書きかけ（改行で終わっていない）なら、次の回に回す。
fn read_new_lines(path: &Path, state: &mut FileState) {
    let Ok(mut file) = File::open(path) else {
        return;
    };
    let Ok(len) = file.metadata().map(|meta| meta.len()) else {
        return;
    };
    if len < state.read_to {
        state.read_to = 0;
        state.entries.clear();
    }
    if len == state.read_to || file.seek(SeekFrom::Start(state.read_to)).is_err() {
        return;
    }
    let mut pending: Vec<u8> = Vec::new();
    let mut chunk = vec![0; CHUNK];
    let mut offset = state.read_to;
    while let Ok(read) = file.read(&mut chunk) {
        if read == 0 {
            break;
        }
        pending.extend_from_slice(&chunk[..read]);
        let Some(last_newline) = pending.iter().rposition(|byte| *byte == b'\n') else {
            continue;
        };
        for line in pending[..last_newline].split(|byte| *byte == b'\n') {
            if let Some(mut entry) = parse_line(line) {
                if entry.session.is_none() {
                    entry.session = session_of(path);
                }
                state.entries.push(entry);
            }
        }
        offset += last_newline as u64 + 1;
        pending.drain(..=last_newline);
    }
    state.read_to = offset;
}

/// 記録のファイルから、セッションの ID を決める（`<セッション>.jsonl`、サブエージェントは
/// `<セッション>/subagents/<名前>.jsonl`）。
fn session_of(path: &Path) -> Option<String> {
    let parent = path.parent()?;
    let name = if parent.file_name().is_some_and(|name| name == "subagents") {
        parent.parent()?.file_name()?
    } else {
        path.file_stem()?
    };
    name.to_str().map(str::to_owned)
}

#[derive(Deserialize)]
struct Line {
    timestamp: Option<String>,
    #[serde(rename = "requestId")]
    request_id: Option<String>,
    #[serde(rename = "sessionId")]
    session_id: Option<String>,
    #[serde(rename = "costUSD")]
    cost_usd: Option<f64>,
    message: Option<Message>,
}

#[derive(Deserialize)]
struct Message {
    id: Option<String>,
    model: Option<String>,
    usage: Option<RawUsage>,
}

#[derive(Deserialize)]
struct RawUsage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    cache_creation: Option<CacheCreation>,
    speed: Option<String>,
}

#[derive(Deserialize)]
struct CacheCreation {
    ephemeral_1h_input_tokens: Option<u64>,
}

/// 記録の1行から使用を読む。使用のない行や読めない行は `None`。
pub(crate) fn parse_line(line: &[u8]) -> Option<UsageEntry> {
    // ほとんどの行は使用を持たないので、読む前に文字で見分ける。
    if !contains(line, b"\"usage\"") {
        return None;
    }
    let parsed: Line = serde_json::from_slice(line).ok()?;
    let message = parsed.message?;
    let usage = message.usage?;
    // ccusage と同じく、入力と出力の数がある行だけ数える。
    let (input, output) = (usage.input_tokens?, usage.output_tokens?);
    let at = Timestamp::parse_rfc3339(parsed.timestamp.as_deref()?)
        .ok()?
        .unix_secs();
    let model = message
        .model
        .filter(|model| !model.is_empty() && model != "<synthetic>");
    let key = match (&message.id, &parsed.request_id) {
        (Some(id), Some(request)) => {
            let mut hasher = DefaultHasher::new();
            (id, request).hash(&mut hasher);
            Some(hasher.finish())
        }
        _ => None,
    };
    let count = |value: u64| i64::try_from(value).unwrap_or(i64::MAX);
    let cache_creation = count(usage.cache_creation_input_tokens.unwrap_or(0));
    Some(UsageEntry {
        at,
        key,
        model,
        tokens: ClaudeTokens {
            input: count(input),
            output: count(output),
            cache_creation,
            cache_read: count(usage.cache_read_input_tokens.unwrap_or(0)),
        },
        session: parsed.session_id.filter(|id| !id.is_empty()),
        cache_write_1h: usage
            .cache_creation
            .and_then(|split| split.ephemeral_1h_input_tokens)
            .map_or(0, count)
            .min(cache_creation),
        fast: usage.speed.as_deref() == Some("fast"),
        stored_cost_nano: parsed
            .cost_usd
            .filter(|cost| cost.is_finite() && *cost >= 0.0)
            .map(|cost| (cost * 1e9).round() as i64),
    })
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// 読んだ使用をブロックに分けてまとめる。
pub(crate) fn summarize(
    mut entries: Vec<&UsageEntry>,
    now: Timestamp,
    since: i64,
    prices: &PriceTable,
    sessions: &[SessionInfo],
) -> ClaudeUsage {
    entries.sort_by_key(|entry| entry.at);
    let mut seen = HashSet::new();
    entries.retain(|entry| entry.at >= since && entry.key.is_none_or(|key| seen.insert(key)));
    let range = breakdown(&entries, prices, sessions);

    let mut blocks: Vec<Building> = Vec::new();
    for entry in entries {
        match blocks.last_mut() {
            Some(block)
                if entry.at - block.start <= BLOCK_SECS && entry.at - block.last <= BLOCK_SECS =>
            {
                block.push(entry);
            }
            _ => blocks.push(Building::new(entry)),
        }
    }

    let now_secs = now.unix_secs();
    let current = blocks
        .last()
        .filter(|block| now_secs - block.last < BLOCK_SECS && now_secs < block.start + BLOCK_SECS)
        .map(|_| blocks.len() - 1);
    let mut finished: Vec<ClaudeUsageBlock> = Vec::new();
    let mut current_block = None;
    for (index, block) in blocks.into_iter().enumerate() {
        if Some(index) == current {
            current_block = Some(block.finish(Some(now_secs), prices, sessions));
        } else {
            finished.push(block.finish(None, prices, sessions));
        }
    }
    let largest_finished_tokens = finished.iter().map(|block| block.tokens.total()).max();
    finished.reverse();
    finished.truncate(FINISHED_KEPT);
    ClaudeUsage {
        counted_since: timestamp(since),
        current: current_block,
        finished,
        largest_finished_tokens,
        range,
    }
}

/// 10億分の1ドルを 100万分の1ドルに丸める。
fn micro(nano: i64) -> i64 {
    nano.saturating_add(500) / 1000
}

/// 合計の途中の値。
#[derive(Default)]
struct Tally {
    tokens: ClaudeTokens,
    cost_nano: i64,
    requests: u32,
    unpriced: u32,
}

impl Tally {
    fn push(&mut self, entry: &UsageEntry, cost_nano: Option<i64>) {
        self.tokens.add(&entry.tokens);
        self.requests = self.requests.saturating_add(1);
        match cost_nano {
            Some(cost) => self.cost_nano = self.cost_nano.saturating_add(cost),
            None => self.unpriced = self.unpriced.saturating_add(1),
        }
    }

    fn merge(&mut self, other: &Tally) {
        self.tokens.add(&other.tokens);
        self.cost_nano = self.cost_nano.saturating_add(other.cost_nano);
        self.requests = self.requests.saturating_add(other.requests);
        self.unpriced = self.unpriced.saturating_add(other.unpriced);
    }

    fn share(&self, kind: ClaudeUsageShareKind, label: String) -> ClaudeUsageShare {
        ClaudeUsageShare {
            kind,
            label,
            session: None,
            project: None,
            track: None,
            tokens: self.tokens,
            cost_micro_usd: micro(self.cost_nano),
            requests: self.requests,
            unpriced_requests: self.unpriced,
        }
    }
}

/// 金額の多い順（同じならトークンの多い順、名前の順）に並べる。
fn sort_shares(shares: &mut [ClaudeUsageShare]) {
    shares.sort_by(|a, b| {
        b.cost_micro_usd
            .cmp(&a.cost_micro_usd)
            .then_with(|| b.tokens.total().cmp(&a.tokens.total()))
            .then_with(|| a.label.cmp(&b.label))
    });
}

/// 使用の合計と、モデルごと・セッションごとの内訳。
fn breakdown(
    entries: &[&UsageEntry],
    prices: &PriceTable,
    sessions: &[SessionInfo],
) -> ClaudeUsageBreakdown {
    let deck: HashMap<&str, &SessionInfo> = sessions
        .iter()
        .map(|session| (session.id.0.as_str(), session))
        .collect();
    let mut total = Tally::default();
    let mut models: HashMap<Option<&str>, Tally> = HashMap::new();
    let mut by_deck_session: HashMap<&str, Tally> = HashMap::new();
    let mut outside = Tally::default();
    for entry in entries {
        let cost = entry.cost_nano(prices);
        total.push(entry, cost);
        models
            .entry(entry.model.as_deref())
            .or_default()
            .push(entry, cost);
        match entry
            .session
            .as_deref()
            .and_then(|id| deck.get_key_value(id))
        {
            Some((id, _)) => by_deck_session.entry(id).or_default().push(entry, cost),
            None => outside.push(entry, cost),
        }
    }

    let mut by_model: Vec<ClaudeUsageShare> = models
        .into_iter()
        .map(|(model, tally)| {
            let label = model.unwrap_or("（モデル不明）").to_owned();
            tally.share(ClaudeUsageShareKind::Model, label)
        })
        .collect();
    sort_shares(&mut by_model);

    let mut deck_sessions: Vec<(&str, Tally)> = by_deck_session.into_iter().collect();
    deck_sessions.sort_by(|(a_id, a), (b_id, b)| {
        b.cost_nano
            .cmp(&a.cost_nano)
            .then_with(|| b.tokens.total().cmp(&a.tokens.total()))
            .then_with(|| a_id.cmp(b_id))
    });
    let rest = deck_sessions.split_off(deck_sessions.len().min(SESSIONS_KEPT));
    let mut by_session: Vec<ClaudeUsageShare> = deck_sessions
        .into_iter()
        .map(|(id, tally)| {
            let info = deck[id];
            ClaudeUsageShare {
                session: Some(SessionId(id.to_owned())),
                project: info.project.clone(),
                track: info.track.clone(),
                ..tally.share(ClaudeUsageShareKind::Session, info.label.clone())
            }
        })
        .collect();
    if !rest.is_empty() {
        let mut tally = Tally::default();
        for (_, share) in &rest {
            tally.merge(share);
        }
        by_session.push(tally.share(
            ClaudeUsageShareKind::Rest,
            format!("ほかの {} セッション", rest.len()),
        ));
    }
    if outside.requests > 0 {
        // 「Deck の外」は並びの最後に置く（Deck のセッションを先に見せる）。
        by_session.push(outside.share(ClaudeUsageShareKind::Outside, "Deck の外".to_owned()));
    }

    ClaudeUsageBreakdown {
        tokens: total.tokens,
        cost_micro_usd: micro(total.cost_nano),
        requests: total.requests,
        unpriced_requests: total.unpriced,
        by_model,
        by_session,
    }
}

/// 組み立て中のブロック。
struct Building<'a> {
    start: i64,
    first: i64,
    last: i64,
    entries: Vec<&'a UsageEntry>,
}

impl<'a> Building<'a> {
    fn new(entry: &'a UsageEntry) -> Self {
        let mut block = Self {
            start: entry.at - entry.at.rem_euclid(3600),
            first: entry.at,
            last: entry.at,
            entries: Vec::new(),
        };
        block.push(entry);
        block
    }

    fn push(&mut self, entry: &'a UsageEntry) {
        self.last = entry.at;
        self.entries.push(entry);
    }

    /// 仕上げる。いまのブロックは `now` を渡し、使う速さと見込みと内訳を入れる。
    fn finish(
        self,
        now: Option<i64>,
        prices: &PriceTable,
        sessions: &[SessionInfo],
    ) -> ClaudeUsageBlock {
        let end = self.start + BLOCK_SECS;
        let mut tally = Tally::default();
        let mut models = BTreeSet::new();
        for entry in &self.entries {
            tally.push(entry, entry.cost_nano(prices));
            if let Some(model) = &entry.model {
                models.insert(model.clone());
            }
        }
        let total = tally.tokens.total();
        let elapsed_minutes = (self.last - self.first) / 60;
        let rate = now
            .filter(|_| elapsed_minutes > 0)
            .map(|now| (elapsed_minutes, (end - now).max(0) / 60));
        let projected = |value: i64| {
            rate.map(|(elapsed, left)| value.saturating_add((value / elapsed).saturating_mul(left)))
        };
        let breakdown = now.map(|_| breakdown(&self.entries, prices, sessions));
        ClaudeUsageBlock {
            started_at: timestamp(self.start),
            ends_at: timestamp(end),
            first_used_at: timestamp(self.first),
            last_used_at: timestamp(self.last),
            requests: tally.requests,
            models: models.into_iter().collect(),
            tokens_per_minute: rate.map(|(elapsed, _)| total / elapsed),
            projected_tokens: projected(total),
            cost_micro_usd: micro(tally.cost_nano),
            projected_cost_micro_usd: projected(tally.cost_nano).map(micro),
            unpriced_requests: tally.unpriced,
            breakdown,
            tokens: tally.tokens,
        }
    }
}

fn timestamp(secs: i64) -> Timestamp {
    Timestamp::from_unix_secs(secs)
        .unwrap_or_else(|| Timestamp::from_unix_secs(0).expect("UNIX 時刻の 0 は表せる"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn line(time: &str, id: &str, request: &str, input: u64, output: u64) -> String {
        format!(
            r#"{{"type":"assistant","timestamp":"{time}","requestId":"{request}","message":{{"id":"{id}","model":"claude-opus","usage":{{"input_tokens":{input},"output_tokens":{output},"cache_creation_input_tokens":5,"cache_read_input_tokens":7}}}}}}"#
        )
    }

    fn entry(at: i64, total_input: i64) -> UsageEntry {
        UsageEntry {
            at,
            key: None,
            model: Some("m".into()),
            tokens: ClaudeTokens {
                input: total_input,
                ..ClaudeTokens::default()
            },
            session: None,
            cache_write_1h: 0,
            fast: false,
            stored_cost_nano: None,
        }
    }

    fn count(entries: Vec<&UsageEntry>, now: Timestamp, since: i64) -> ClaudeUsage {
        summarize(entries, now, since, &PriceTable::default(), &[])
    }

    #[test]
    fn reads_usage_lines_only() {
        let parsed =
            parse_line(line("2026-12-13T03:10:20.500Z", "m1", "r1", 100, 20).as_bytes()).unwrap();
        assert_eq!(parsed.at, 1_797_131_420);
        assert_eq!(parsed.model.as_deref(), Some("claude-opus"));
        assert_eq!(parsed.tokens.total(), 132);
        assert!(parsed.key.is_some());
        assert!(parse_line(br#"{"type":"user","message":{"content":"usage"}}"#).is_none());
        assert!(
            parse_line(
                br#"{"timestamp":"x","message":{"usage":{"input_tokens":1,"output_tokens":1}}}"#
            )
            .is_none()
        );
        assert!(parse_line(b"not json \"usage\"").is_none());
        let synthetic = br#"{"timestamp":"2026-12-13T03:10:20Z","message":{"model":"<synthetic>","usage":{"input_tokens":0,"output_tokens":0}}}"#;
        let synthetic = parse_line(synthetic).unwrap();
        assert_eq!(synthetic.model, None);
        assert_eq!(synthetic.key, None);
    }

    #[test]
    fn splits_blocks_like_ccusage() {
        let hour = 3600;
        let base = 1_000 * hour;
        let entries = [
            entry(base + 30 * 60, 10),        // 1つ目：base から
            entry(base + 4 * hour, 20),       // 同じブロック
            entry(base + 5 * hour + 60, 40),  // 始まりから5時間を過ぎた：2つ目（base+5h から）
            entry(base + 11 * hour + 60, 80), // 前の使用から5時間あいた：3つ目（base+11h から）
            entry(base + 11 * hour + 31 * 60, 160),
        ];
        let usage = count(
            entries.iter().collect(),
            at(base + 12 * hour),
            base - 24 * hour,
        );
        let current = usage.current.unwrap();
        assert_eq!(current.started_at, at(base + 11 * hour));
        assert_eq!(current.ends_at, at(base + 16 * hour));
        assert_eq!(current.tokens.total(), 240);
        assert_eq!(current.requests, 2);
        assert_eq!(current.models, vec!["m".to_string()]);
        // 30分で 240 → 1分あたり 8。残りは 4 時間（240 分）。
        assert_eq!(current.tokens_per_minute, Some(8));
        assert_eq!(current.projected_tokens, Some(240 + 8 * 240));
        let started: Vec<_> = usage.finished.iter().map(|b| b.started_at).collect();
        assert_eq!(started, vec![at(base + 5 * hour), at(base)]);
        assert_eq!(usage.finished[1].tokens.total(), 30);
        assert_eq!(usage.finished[0].tokens_per_minute, None);
        assert_eq!(usage.largest_finished_tokens, Some(40));
        assert_eq!(usage.counted_since, at(base - 24 * hour));
    }

    #[test]
    fn no_current_block_after_five_quiet_hours() {
        let base = 2_000 * 3600;
        let entries = [entry(base, 10)];
        let usage = count(entries.iter().collect(), at(base + 5 * 3600 + 1), 0);
        assert!(usage.current.is_none());
        assert_eq!(usage.finished.len(), 1);
        // 使用が1回だけなら速さは出さない。
        let usage = count(entries.iter().collect(), at(base + 60), 0);
        assert_eq!(usage.current.unwrap().tokens_per_minute, None);
    }

    #[test]
    fn counts_each_response_once_and_skips_old_ones() {
        let mut first = entry(5_000, 10);
        first.key = Some(1);
        let copy = first.clone();
        let old = entry(100, 99);
        let usage = count(vec![&first, &copy, &old], at(6_000), 1_000);
        assert_eq!(usage.current.unwrap().tokens.total(), 10);
    }

    #[test]
    fn reads_cost_fields_and_session() {
        let line = br#"{"timestamp":"2026-12-13T03:10:20Z","sessionId":"s-1","costUSD":0.0125,"message":{"id":"a","model":"claude-opus-5-5","usage":{"input_tokens":1,"output_tokens":2,"cache_creation_input_tokens":30,"cache_creation":{"ephemeral_5m_input_tokens":10,"ephemeral_1h_input_tokens":20},"speed":"fast"}}}"#;
        let entry = parse_line(line).unwrap();
        assert_eq!(entry.session.as_deref(), Some("s-1"));
        assert_eq!(entry.cache_write_1h, 20);
        assert!(entry.fast);
        assert_eq!(entry.stored_cost_nano, Some(12_500_000));
        // 記録に金額があればそれを使う。
        assert_eq!(entry.cost_nano(&PriceTable::default()), Some(12_500_000));
        let plain = parse_line(line_for("claude-opus-5-5").as_bytes()).unwrap();
        assert_eq!(plain.session, None);
        assert!(!plain.fast);
        assert_eq!(plain.cache_write_1h, 0);
        // 100 × $4 + 20 × $20 + 5 × $5 + 7 × $0.2（100万トークンあたり）。
        assert_eq!(
            plain.cost_nano(&PriceTable::default()),
            Some(400_000 + 400_000 + 25_000 + 1_400)
        );
        let unknown = parse_line(line_for("claude-unknown-9").as_bytes()).unwrap();
        assert_eq!(unknown.cost_nano(&PriceTable::default()), None);

        assert_eq!(
            session_of(Path::new("/p/-work/abc.jsonl")).as_deref(),
            Some("abc")
        );
        assert_eq!(
            session_of(Path::new("/p/-work/abc/subagents/agent-1.jsonl")).as_deref(),
            Some("abc")
        );
    }

    fn line_for(model: &str) -> String {
        line("2026-12-13T03:10:20Z", "m1", "r1", 100, 20).replace("claude-opus", model)
    }

    fn priced(at: i64, model: &str, session: Option<&str>, output: i64) -> UsageEntry {
        UsageEntry {
            model: Some(model.into()),
            session: session.map(str::to_owned),
            tokens: ClaudeTokens {
                output,
                ..ClaudeTokens::default()
            },
            ..entry(at, 0)
        }
    }

    fn deck_session(id: &str, track: Option<&str>) -> SessionInfo {
        SessionInfo {
            id: SessionId(id.into()),
            pid: None,
            role: None,
            state: deck_api::SessionState::Working,
            label: format!("名前-{id}"),
            project: Some(deck_api::ProjectId("p".into())),
            track: track.map(|track| deck_api::TrackId(track.into())),
            remote_host: None,
        }
    }

    #[test]
    fn costs_blocks_and_breaks_down_by_model_and_session() {
        let base = 3_000 * 3600;
        // 出力 100万トークン：Opus 5.5 は $20、Sonnet 5.5 は $10。
        let entries = [
            priced(base, "claude-opus-5-5", Some("deck-a"), 1_000_000),
            priced(base + 600, "claude-sonnet-5-5", Some("deck-a"), 1_000_000),
            priced(base + 1200, "claude-opus-5-5", Some("deck-b"), 2_000_000),
            priced(base + 1800, "claude-opus-5-5", Some("other"), 1_000_000),
            priced(base + 2400, "claude-unknown-9", None, 500),
        ];
        let sessions = [
            deck_session("deck-a", Some("t1")),
            deck_session("deck-b", None),
        ];
        let usage = summarize(
            entries.iter().collect(),
            at(base + 3600),
            0,
            &PriceTable::default(),
            &sessions,
        );
        let current = usage.current.unwrap();
        assert_eq!(current.cost_micro_usd, 90_000_000);
        assert_eq!(current.unpriced_requests, 1);
        // 40分で $90 → 1分あたり $2.25。残りは4時間（240分）。
        assert_eq!(
            current.projected_cost_micro_usd,
            Some(90_000_000 + 2_250_000 * 240)
        );
        let breakdown = current.breakdown.unwrap();
        assert_eq!(breakdown, usage.range);
        assert_eq!(breakdown.cost_micro_usd, 90_000_000);
        assert_eq!(breakdown.requests, 5);
        let models: Vec<_> = breakdown
            .by_model
            .iter()
            .map(|share| {
                (
                    share.label.as_str(),
                    share.cost_micro_usd,
                    share.unpriced_requests,
                )
            })
            .collect();
        assert_eq!(
            models,
            vec![
                ("claude-opus-5-5", 80_000_000, 0),
                ("claude-sonnet-5-5", 10_000_000, 0),
                ("claude-unknown-9", 0, 1),
            ]
        );
        let rows: Vec<_> = breakdown
            .by_session
            .iter()
            .map(|share| (share.kind, share.label.as_str(), share.cost_micro_usd))
            .collect();
        assert_eq!(
            rows,
            vec![
                (ClaudeUsageShareKind::Session, "名前-deck-b", 40_000_000),
                (ClaudeUsageShareKind::Session, "名前-deck-a", 30_000_000),
                (ClaudeUsageShareKind::Outside, "Deck の外", 20_000_000),
            ]
        );
        let first = &breakdown.by_session[1];
        assert_eq!(first.session, Some(SessionId("deck-a".into())));
        assert_eq!(first.track, Some(deck_api::TrackId("t1".into())));
        assert_eq!(first.project, Some(deck_api::ProjectId("p".into())));
        assert_eq!(breakdown.by_session[2].unpriced_requests, 1);
    }

    #[test]
    fn folds_many_sessions_into_a_rest_row() {
        let base = 4_000 * 3600;
        let entries: Vec<UsageEntry> = (0..SESSIONS_KEPT + 3)
            .map(|n| {
                priced(
                    base + n as i64,
                    "claude-opus-5-5",
                    Some(&format!("s{n}")),
                    1_000 * (n as i64 + 1),
                )
            })
            .collect();
        let sessions: Vec<SessionInfo> = (0..SESSIONS_KEPT + 3)
            .map(|n| deck_session(&format!("s{n}"), None))
            .collect();
        let usage = summarize(
            entries.iter().collect(),
            at(base + 60),
            0,
            &PriceTable::default(),
            &sessions,
        );
        let rows = &usage.range.by_session;
        assert_eq!(rows.len(), SESSIONS_KEPT + 1);
        assert_eq!(rows[0].label, format!("名前-s{}", SESSIONS_KEPT + 2));
        let rest = rows.last().unwrap();
        assert_eq!(rest.kind, ClaudeUsageShareKind::Rest);
        assert_eq!(rest.label, "ほかの 3 セッション");
        assert_eq!(rest.requests, 3);
        // s0〜s2：出力 1000+2000+3000 トークン × $20。
        assert_eq!(rest.cost_micro_usd, 120_000);
        // 終わったブロックには内訳を入れない。
        let later = summarize(
            entries.iter().collect(),
            at(base + 6 * 3600),
            0,
            &PriceTable::default(),
            &sessions,
        );
        assert!(later.current.is_none());
        assert_eq!(later.finished[0].breakdown, None);
        assert_eq!(later.finished[0].cost_micro_usd, usage.range.cost_micro_usd);
    }

    #[test]
    fn picks_config_dirs_like_ccusage() {
        let home = Path::new("/home/u");
        assert_eq!(
            roots(None, Some(home)),
            vec![
                PathBuf::from("/home/u/.config/claude/projects"),
                PathBuf::from("/home/u/.claude/projects")
            ]
        );
        assert_eq!(
            roots(Some("/a, /b"), Some(home)),
            vec![PathBuf::from("/a/projects"), PathBuf::from("/b/projects")]
        );
        assert_eq!(roots(Some(" "), None), Vec::<PathBuf>::new());
    }

    #[test]
    fn reads_appended_lines_and_dedupes_across_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("projects");
        let project = root.join("-work-app");
        let nested = project.join("session/subagents");
        fs::create_dir_all(&nested).unwrap();
        // ファイルの更新時刻で選ぶので、本物の時計に合わせる。
        let wall = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let now = at(wall);
        let ago = |minutes: i64| at(wall - minutes * 60).to_string();

        let log = project.join("a.jsonl");
        let mut file = File::create(&log).unwrap();
        writeln!(file, "{}", line(&ago(50), "m1", "r1", 100, 0)).unwrap();
        writeln!(file, r#"{{"type":"user","message":{{"content":"hi"}}}}"#).unwrap();
        // 書きかけの行は数えない。
        let late = line(&ago(30), "m2", "r2", 1000, 0);
        write!(file, "{}", &late[..40]).unwrap();
        file.flush().unwrap();
        // 別の記録に同じ応答が写っている（再開したセッションなど）。
        fs::write(
            nested.join("agent.jsonl"),
            format!(
                "{}\n{}\n",
                line(&ago(50), "m1", "r1", 100, 0),
                line(&ago(40), "m3", "r3", 50, 0)
            ),
        )
        .unwrap();
        fs::write(project.join("notes.txt"), "\"usage\"").unwrap();

        let reader = ClaudeUsageReader::new(vec![root.clone(), dir.path().join("missing")]);
        let usage = reader.usage(now, &[]).unwrap();
        // 100+5+7 と 50+5+7。
        assert_eq!(usage.current.unwrap().tokens.total(), 112 + 62);

        // 書きかけの行の続きを書き足すと、その分だけ増える。
        writeln!(file, "{}", &late[40..]).unwrap();
        drop(file);
        let usage = reader.usage(now, &[]).unwrap();
        assert_eq!(usage.current.unwrap().tokens.total(), 112 + 62 + 1012);

        // 縮んだ記録は読み直す（m1 は別の記録に残っている）。
        fs::write(&log, format!("{}\n", line(&ago(50), "m9", "r9", 1, 0))).unwrap();
        let usage = reader.usage(now, &[]).unwrap();
        assert_eq!(usage.current.unwrap().tokens.total(), 112 + 62 + 13);

        let empty = ClaudeUsageReader::new(vec![dir.path().join("missing")]);
        assert!(empty.usage(now, &[]).is_none());
    }

    /// 既定のフォルダと、2つのアカウントのフォルダ（`lab`・`team`）に見本の記録を置く。`gone` は
    /// フォルダのないアカウント。`now` は本物の時計（ファイルの更新時刻で選ぶため）。
    fn three_accounts() -> (tempfile::TempDir, ClaudeUsageReader, Timestamp) {
        let dir = tempfile::tempdir().unwrap();
        let wall = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let ago = |minutes: i64| at(wall - minutes * 60).to_string();
        let write = |config: &str, name: &str, lines: &[String]| {
            let project = dir.path().join(config).join("projects/-work-app");
            fs::create_dir_all(&project).unwrap();
            let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
            fs::write(project.join(name), body).unwrap();
        };
        // 既定：2時間前に始めた、今のブロック。
        write(
            ".claude",
            "d.jsonl",
            &[
                line(&ago(120), "d1", "r1", 100, 0),
                line(&ago(60), "d2", "r2", 200, 0),
            ],
        );
        // lab：7時間前に終わったブロックと、30分前からの今のブロック。既定と同じ応答も1つ写っている。
        write(
            ".claude-lab",
            "l.jsonl",
            &[
                line(&ago(9 * 60), "l1", "r1", 1000, 0),
                line(&ago(30), "l2", "r2", 10, 0),
                line(&ago(20), "d1", "r1", 100, 0),
            ],
        );
        write(
            ".claude-lab",
            "copy.jsonl",
            &[line(&ago(30), "l2", "r2", 10, 0)],
        );
        // team：直近の5時間に使っていない。
        write(
            ".claude-team",
            "t.jsonl",
            &[line(&ago(8 * 60), "t1", "r1", 3000, 0)],
        );
        let reader = ClaudeUsageReader::new(vec![dir.path().join(".claude/projects")])
            .with_accounts([
                ("lab".to_string(), dir.path().join(".claude-lab")),
                ("team".to_string(), dir.path().join(".claude-team")),
                ("gone".to_string(), dir.path().join(".claude-gone")),
                // 既定と同じフォルダは、2つの枠に数えない。
                ("same".to_string(), dir.path().join(".claude")),
            ]);
        (dir, reader, at(wall))
    }

    #[test]
    fn each_account_has_its_own_blocks() {
        let (_dir, reader, now) = three_accounts();
        let all = reader.usage_by_account(now, &[]);
        let names: Vec<Option<&str>> = all.iter().map(|a| a.account.as_deref()).collect();
        assert_eq!(names, [None, Some("lab"), Some("team"), Some("gone")]);

        // 既定：今のブロックは既定の2つの応答だけ（lab に写った d1 は lab の枠で数える）。
        let default = all[0].usage.as_ref().unwrap();
        let current = default.current.as_ref().unwrap();
        assert_eq!(current.tokens.total(), 112 + 212);
        assert_eq!(current.requests, 2);
        assert!(default.finished.is_empty());

        // lab：今のブロックは l2 と d1（同じ l2 は記録をまたいでも1回）。終わったブロックは l1 だけ。
        let lab = all[1].usage.as_ref().unwrap();
        assert_eq!(lab.current.as_ref().unwrap().tokens.total(), 22 + 112);
        assert_eq!(lab.current.as_ref().unwrap().requests, 2);
        assert_eq!(lab.largest_finished_tokens, Some(1012));
        assert_eq!(lab.finished.len(), 1);

        // team：今のブロックはなく、終わったブロックが1つ。
        let team = all[2].usage.as_ref().unwrap();
        assert!(team.current.is_none());
        assert_eq!(team.largest_finished_tokens, Some(3012));

        // フォルダのないアカウントは、落ちずに `None`。
        assert_eq!(all[3].usage, None);
    }

    #[test]
    fn the_default_total_is_the_same_as_without_accounts() {
        let (dir, reader, now) = three_accounts();
        let plain = ClaudeUsageReader::new(vec![dir.path().join(".claude/projects")]);
        assert_eq!(reader.usage(now, &[]), plain.usage(now, &[]));
        assert_eq!(
            reader.usage_by_account(now, &[])[0].usage,
            plain.usage(now, &[])
        );
        // 読み直しても同じ（読んだ位置をアカウントの間で取り違えない）。
        assert_eq!(reader.usage(now, &[]), plain.usage(now, &[]));
    }

    #[test]
    fn block_left_reads_the_current_block_against_the_largest_finished() {
        let (_dir, reader, now) = three_accounts();
        let all = reader.usage_by_account(now, &[]);
        let lab = ClaudeBlockLeft::of(Some("lab".into()), all[1].usage.as_ref().unwrap(), now);
        assert_eq!(lab.used_tokens, 134);
        assert_eq!(lab.reference_tokens, Some(1012));
        assert_eq!(lab.tokens_left, Some(1012 - 134));
        let ends = lab.ends_at.unwrap().unix_secs();
        assert_eq!(lab.secs_left, ends - now.unix_secs());
        assert!(lab.secs_left > 0 && lab.secs_left <= BLOCK_SECS);

        // 今のブロックがなければ、残りの時間は 0 で、目安までまるごと残っている。
        let team = ClaudeBlockLeft::of(Some("team".into()), all[2].usage.as_ref().unwrap(), now);
        assert_eq!(
            (team.ends_at, team.secs_left, team.used_tokens),
            (None, 0, 0)
        );
        assert_eq!(team.tokens_left, Some(3012));

        // 目安がなければ、残りのトークンは分からない。
        let default = ClaudeBlockLeft::of(None, all[0].usage.as_ref().unwrap(), now);
        assert_eq!(default.reference_tokens, None);
        assert_eq!(default.tokens_left, None);
    }

    #[test]
    fn no_account_folders_on_a_pc_is_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let reader = ClaudeUsageReader::new(vec![dir.path().join("missing")])
            .with_accounts([("lab".to_string(), dir.path().join(".claude-lab"))]);
        let all = reader.usage_by_account(at(1_800_000_000), &[]);
        assert_eq!(all.len(), 2);
        assert!(all.iter().all(|a| a.usage.is_none()));
    }
}
