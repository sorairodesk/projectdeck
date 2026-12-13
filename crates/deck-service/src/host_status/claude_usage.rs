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

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::hash::{Hash, Hasher};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use deck_api::{ClaudeTokens, ClaudeUsage, ClaudeUsageBlock, Timestamp};
use serde::Deserialize;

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

/// 応答1つの使用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UsageEntry {
    pub at: i64,
    /// 同じ応答を見分ける値（`message.id` と `requestId` のハッシュ）。どちらかがなければ `None`。
    pub key: Option<u64>,
    pub model: Option<String>,
    pub tokens: ClaudeTokens,
}

/// 記録1つの、読んだ位置と読んだ使用。
struct FileState {
    read_to: u64,
    entries: Vec<UsageEntry>,
}

/// 会話の記録から利用枠の使用を数える。サービスに1つ持ち、読んだ位置を使い回す。
pub(crate) struct ClaudeUsageReader {
    roots: Vec<PathBuf>,
    files: Mutex<HashMap<PathBuf, FileState>>,
}

impl ClaudeUsageReader {
    /// 記録の置き場（`<設定のフォルダ>/projects`）を直接渡す（試験用）。
    pub fn new(roots: Vec<PathBuf>) -> Self {
        Self {
            roots,
            files: Mutex::new(HashMap::new()),
        }
    }

    /// 環境変数（`CLAUDE_CONFIG_DIR` と `HOME`）から置き場を決める。
    pub fn from_env() -> Self {
        let config = std::env::var("CLAUDE_CONFIG_DIR").ok();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        Self::new(roots(config.as_deref(), home.as_deref()))
    }

    /// いまの使用を数える。置き場が1つもなければ `None`（Claude Code を使っていない PC）。
    pub fn usage(&self, now: Timestamp) -> Option<ClaudeUsage> {
        let roots: Vec<&PathBuf> = self.roots.iter().filter(|root| root.is_dir()).collect();
        if roots.is_empty() {
            return None;
        }
        let since = now.unix_secs() - LOOKBACK_SECS;
        let fresh_after =
            SystemTime::UNIX_EPOCH + Duration::from_secs(u64::try_from(since).unwrap_or_default());
        let mut paths = Vec::new();
        for root in roots {
            collect_logs(root, 0, fresh_after, &mut paths);
        }

        let mut files = self.files.lock().unwrap_or_else(PoisonError::into_inner);
        let seen: HashSet<&PathBuf> = paths.iter().collect();
        files.retain(|path, _| seen.contains(path));
        for path in &paths {
            let state = files.entry(path.clone()).or_insert(FileState {
                read_to: 0,
                entries: Vec::new(),
            });
            read_new_lines(path, state);
            state.entries.retain(|entry| entry.at >= since);
        }
        let entries: Vec<&UsageEntry> = files.values().flat_map(|state| &state.entries).collect();
        Some(summarize(entries, now, since))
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
            if let Some(entry) = parse_line(line) {
                state.entries.push(entry);
            }
        }
        offset += last_newline as u64 + 1;
        pending.drain(..=last_newline);
    }
    state.read_to = offset;
}

#[derive(Deserialize)]
struct Line {
    timestamp: Option<String>,
    #[serde(rename = "requestId")]
    request_id: Option<String>,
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
    Some(UsageEntry {
        at,
        key,
        model,
        tokens: ClaudeTokens {
            input: count(input),
            output: count(output),
            cache_creation: count(usage.cache_creation_input_tokens.unwrap_or(0)),
            cache_read: count(usage.cache_read_input_tokens.unwrap_or(0)),
        },
    })
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// 読んだ使用をブロックに分けてまとめる。
pub(crate) fn summarize(mut entries: Vec<&UsageEntry>, now: Timestamp, since: i64) -> ClaudeUsage {
    entries.sort_by_key(|entry| entry.at);
    let mut seen = HashSet::new();
    entries.retain(|entry| entry.at >= since && entry.key.is_none_or(|key| seen.insert(key)));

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
            current_block = Some(block.finish(Some(now_secs)));
        } else {
            finished.push(block.finish(None));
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
    }
}

/// 組み立て中のブロック。
struct Building {
    start: i64,
    first: i64,
    last: i64,
    tokens: ClaudeTokens,
    requests: u32,
    models: BTreeSet<String>,
}

impl Building {
    fn new(entry: &UsageEntry) -> Self {
        let mut block = Self {
            start: entry.at - entry.at.rem_euclid(3600),
            first: entry.at,
            last: entry.at,
            tokens: ClaudeTokens::default(),
            requests: 0,
            models: BTreeSet::new(),
        };
        block.push(entry);
        block
    }

    fn push(&mut self, entry: &UsageEntry) {
        self.last = entry.at;
        self.tokens.add(&entry.tokens);
        self.requests = self.requests.saturating_add(1);
        if let Some(model) = &entry.model {
            self.models.insert(model.clone());
        }
    }

    /// 仕上げる。いまのブロックは `now` を渡し、使う速さと見込みを入れる。
    fn finish(self, now: Option<i64>) -> ClaudeUsageBlock {
        let end = self.start + BLOCK_SECS;
        let total = self.tokens.total();
        let elapsed_minutes = (self.last - self.first) / 60;
        let rate = now
            .filter(|_| elapsed_minutes > 0)
            .map(|now| (total / elapsed_minutes, (end - now).max(0) / 60));
        ClaudeUsageBlock {
            started_at: timestamp(self.start),
            ends_at: timestamp(end),
            first_used_at: timestamp(self.first),
            last_used_at: timestamp(self.last),
            tokens: self.tokens,
            requests: self.requests,
            models: self.models.into_iter().collect(),
            tokens_per_minute: rate.map(|(per_minute, _)| per_minute),
            projected_tokens: rate.map(|(per_minute, minutes_left)| {
                total.saturating_add(per_minute.saturating_mul(minutes_left))
            }),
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
        }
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
        let usage = summarize(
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
        let usage = summarize(entries.iter().collect(), at(base + 5 * 3600 + 1), 0);
        assert!(usage.current.is_none());
        assert_eq!(usage.finished.len(), 1);
        // 使用が1回だけなら速さは出さない。
        let usage = summarize(entries.iter().collect(), at(base + 60), 0);
        assert_eq!(usage.current.unwrap().tokens_per_minute, None);
    }

    #[test]
    fn counts_each_response_once_and_skips_old_ones() {
        let mut first = entry(5_000, 10);
        first.key = Some(1);
        let copy = first.clone();
        let old = entry(100, 99);
        let usage = summarize(vec![&first, &copy, &old], at(6_000), 1_000);
        assert_eq!(usage.current.unwrap().tokens.total(), 10);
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
        let usage = reader.usage(now).unwrap();
        // 100+5+7 と 50+5+7。
        assert_eq!(usage.current.unwrap().tokens.total(), 112 + 62);

        // 書きかけの行の続きを書き足すと、その分だけ増える。
        writeln!(file, "{}", &late[40..]).unwrap();
        drop(file);
        let usage = reader.usage(now).unwrap();
        assert_eq!(usage.current.unwrap().tokens.total(), 112 + 62 + 1012);

        // 縮んだ記録は読み直す（m1 は別の記録に残っている）。
        fs::write(&log, format!("{}\n", line(&ago(50), "m9", "r9", 1, 0))).unwrap();
        let usage = reader.usage(now).unwrap();
        assert_eq!(usage.current.unwrap().tokens.total(), 112 + 62 + 13);

        let empty = ClaudeUsageReader::new(vec![dir.path().join("missing")]);
        assert!(empty.usage(now).is_none());
    }
}
