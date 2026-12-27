//! Claude Code の会話の記録（`~/.claude/projects/<作業フォルダ>/<セッション ID>.jsonl`）を読むだけの部品。
//!
//! # 読む範囲
//!
//! 開くのは `<home>/.claude/projects/` と、[`TranscriptReader::with_accounts`] で渡した Claude の
//! アカウントのフォルダ（`CLAUDE_CONFIG_DIR`）の `projects/` の直下のフォルダにある、名前がセッション ID
//! （UUID）の `.jsonl` だけにする。フォルダもファイルもシンボリックリンクは辿らないので、
//! `sessions/` の `.key` や `.credentials.json` には届かない。書き込みはしない。
//!
//! アカウントのフォルダがない、または読めないときは、そのフォルダだけを飛ばして既定のフォルダとほかの
//! アカウントを読む。同じ ID の記録が複数の場所にあれば、どこでも同じに扱う（新しいほうを見せ、1つでも
//! 除く範囲に当たれば除く）。
//!
//! # 除くセッション
//!
//! [`Exclusions`]（Orca の窓と同じ範囲と、設定で除く名前）に当たる作業フォルダのセッションは、
//! 記録がないものとして扱う。途中で作業フォルダを移ることがあるので、記録の中のすべての `cwd` と、
//! 記録のフォルダ名を調べる。調べられない記録は除く。
//!
//! # 発言の `seq`
//!
//! 大きな記録を末尾から必要な分だけ読めるように、`seq` は行の先頭のファイル内の位置（バイト）にする。
//! 順序とページ分けには使えるが、連番ではない。記録は追記されるので、位置は変わらない。

mod exclude;
mod lines;
mod parse;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use deck_api::{
    BlockId, ContentBlock, ConversationMessage, MessagePage, MessagePageQuery, MessageRole,
    SessionId, Timestamp,
};
use serde_json::Value;

use crate::SourceError;
pub use exclude::Exclusions;
use lines::{ForwardLines, Line, ReverseLines};

/// 一覧の情報を探すときに、末尾からここまで読んだら打ち切る。
const TAIL_BYTES: usize = 256 * 1024;
/// 末尾に作業フォルダの行がないときに、先頭から見る行数。
const HEAD_LINES: usize = 200;
/// 一覧に出す最後の発言の文字数（deck-agent と同じ）。
const PREVIEW_CHARS: usize = 120;
/// `cwd` を調べるときに1度に読む大きさと、区切りをまたぐ値のために重ねて読む大きさ。
const SCAN_CHUNK: usize = 256 * 1024;
const SCAN_OVERLAP: u64 = 8 * 1024;
/// まだ調べていない分がこれより多ければ、手分けして調べる。少しの追記では分けない。
const SPLIT_ABOVE: u64 = 8 * 1024 * 1024;
/// 手分けするときのスレッドの数の上限。
const SCAN_THREADS: usize = 8;

/// 一覧に出すための、記録1つの情報。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptSummary {
    pub id: SessionId,
    /// 記録を最後に書いた時刻。
    pub modified: Timestamp,
    pub cwd: String,
    /// 作業フォルダなどから推測した表示名（「Orca の bot（名前）・件名」の形）。
    pub name: String,
    /// 最後の発言の先頭。
    pub preview: Option<String>,
}

/// 記録の中身から取った分。ファイルが変わらなければ使い回す。
#[derive(Debug, Clone)]
struct Meta {
    cwd: String,
    name: String,
    preview: Option<String>,
}

/// ファイルごとに、読んだときの大きさと更新時刻を覚える。
type Cache = HashMap<PathBuf, (u64, SystemTime, Option<Meta>)>;

/// ファイルごとの、除くかの判定と、調べ終えた大きさ。一度除いた記録は除いたままにする。
#[derive(Debug, Clone, Copy, Default)]
struct Verdict {
    scanned: u64,
    excluded: bool,
}

#[derive(Debug)]
struct Found {
    id: SessionId,
    path: PathBuf,
    modified: SystemTime,
    len: u64,
}

/// [`TranscriptReader::visibility`] の、観測しているだけのセッション1件の判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    /// 出さない（[`TranscriptReader::hides`] と同じ）。
    Hidden,
    /// 出せる記録がある。
    Recorded,
    /// 作業フォルダは出せる範囲だが、記録がない。
    Unrecorded,
}

/// 会話に出した添付（画像など）の本体。記録の中の base64 のまま返す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedAttachment {
    /// 記録に書かれた種類（`image/png` など）。
    pub media_type: String,
    /// base64 の本体。
    pub data: String,
}

/// 記録から読んだ発言の区切り1つ（[`TranscriptReader::block`]）。
#[derive(Debug, Clone, PartialEq)]
pub enum TranscriptBlock {
    /// 会話に出した添付の本体。
    Attachment(EncodedAttachment),
    /// 添付でない区切りの、その発言（呼ぶ側が区切りの本文を探す）。
    Message(ConversationMessage),
}

/// 記録の1行の大きさの上限。これより長い行は読み飛ばすので、その中の添付（base64 で約 16 MiB、
/// 元の大きさで約 12 MiB を超える画像）は返せない。
pub const MAX_TRANSCRIPT_LINE: usize = lines::MAX_LINE;

/// Deck が持つセッションの添付を探すときの、鍵の長さの上限（ツールの呼び出しの ID か UUID）。
const MAX_KEY: usize = 128;
/// Deck が持つセッションの添付を探すとき、記録の末尾からここまでしか読まない。記録は数百 MB に
/// なることがあり、見つからない ID のたびに全部を読むと重い。会話に出したばかりの添付は末尾の近くにある。
const KEYED_SCAN_BYTES: u64 = 64 * 1024 * 1024;
/// 見つからなかった添付を覚えておく件数。超えたら忘れる。
const KEYED_MISSES: usize = 256;

/// 見つからなかった添付。`(記録, 区切りの ID)` ごとに、探したときの記録の大きさ。記録が伸びるまでは
/// 探し直さない。
type Misses = HashMap<(PathBuf, String), u64>;

/// 会話の記録の読み取り。
#[derive(Debug)]
pub struct TranscriptReader {
    home: PathBuf,
    /// 既定（`<home>/.claude`）のほかに読む、アカウントの名前とフォルダ（`CLAUDE_CONFIG_DIR`）。
    accounts: Vec<(String, PathBuf)>,
    exclusions: Exclusions,
    cache: Mutex<Cache>,
    verdicts: Mutex<HashMap<PathBuf, Verdict>>,
    /// 記録を調べている間に持つ鍵。起動した直後は、何か所もが同時に全部の記録を求めるので、同じ記録を
    /// 重ねて調べない（[`TranscriptReader::judge`]）。
    judging: Mutex<()>,
    /// 記録を調べた回数（試験で、重ねて調べていないかを見る）。
    #[cfg(test)]
    scans: AtomicUsize,
    misses: Mutex<Misses>,
}

fn failed(error: io::Error) -> SourceError {
    SourceError::Failed(format!("会話の記録を読めない: {error}"))
}

const CWD_KEY: &[u8] = b"\"cwd\":\"";

/// `bytes` の `from` から後ろの、最初の [`CWD_KEY`] の位置。
///
/// 起動した直後は記録の全部（数 GB になる）を調べるので、ひとかたまりずつ、鍵の中の3文字の並びがあるかだけを
/// 先に見る（分岐のない繰り返しにして、まとめて比べる命令に訳させる）。
fn find_cwd(bytes: &[u8], from: usize) -> Option<usize> {
    const BLOCK: usize = 64;
    let mut at = from;
    while let Some(block) = bytes.get(at..at + BLOCK + CWD_KEY.len()) {
        let same = |offset: usize, k: usize| block[offset + k] == CWD_KEY[offset];
        let near = (0..BLOCK).fold(false, |near, k| {
            near | (same(1, k) & same(2, k) & same(3, k))
        });
        if near && let Some(k) = (0..BLOCK).find(|&k| block[k..].starts_with(CWD_KEY)) {
            return Some(at + k);
        }
        at += BLOCK;
    }
    let rest = bytes.get(at..)?;
    let found = rest.windows(CWD_KEY.len()).position(|w| w == CWD_KEY)?;
    Some(at + found)
}

/// `bytes` の先頭の JSON の文字列と、その長さ（引用符を含むバイト数）。途中で切れていれば `None`。
/// UTF-8 でない並びは置き換え文字にして読む（読めないからと、除く範囲を見落とさない）。
fn first_string(bytes: &[u8]) -> Option<(String, usize)> {
    let mut strings = serde_json::Deserializer::from_slice(bytes).into_iter::<String>();
    if let Some(Ok(value)) = strings.next() {
        return Some((value, strings.byte_offset()));
    }
    let text = String::from_utf8_lossy(bytes);
    let mut strings = serde_json::Deserializer::from_str(&text).into_iter::<String>();
    // 置き換えると長さが変わるので、並びは覚えさせない。
    strings.next()?.ok().map(|value| (value, 0))
}

/// まとめて判定する件数がこれを超えたら、1件ずつ確かめずに記録のフォルダの一覧を読む。
const LIST_ABOVE: usize = 4;

/// `folder` の直下にある名前のうち、`wanted` にあるもの。
fn names_in(folder: &Path, wanted: &HashMap<String, &SessionId>) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(folder)? {
        if let Ok(name) = entry?.file_name().into_string()
            && wanted.contains_key(&name)
        {
            names.push(name);
        }
    }
    Ok(names)
}

/// ファイル名にしてよいセッション ID（UUID の形）か。パスの区切りや `..` を通さない。
fn is_session_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// シンボリックリンクでない通常のファイルだけを開く。確かめたあとで差し替えられた場合も断る。
fn open_regular(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::MetadataExt;
    let before = fs::symlink_metadata(path)?;
    if !before.file_type().is_file() {
        return Err(io::Error::other("通常のファイルではない"));
    }
    let file = File::open(path)?;
    let after = file.metadata()?;
    if (before.dev(), before.ino()) != (after.dev(), after.ino()) {
        return Err(io::Error::other("開く間にファイルが差し替わった"));
    }
    Ok(file)
}

fn unix_secs(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

fn timestamp(time: SystemTime) -> Option<Timestamp> {
    Timestamp::from_unix_secs(unix_secs(time))
}

impl TranscriptReader {
    /// `home` はホームフォルダ。読むのはその下の `.claude/projects/` だけ。
    pub fn for_home(home: impl Into<PathBuf>) -> Self {
        let home = home.into();
        Self {
            exclusions: Exclusions::for_home(&home),
            home,
            accounts: Vec::new(),
            cache: Mutex::new(HashMap::new()),
            verdicts: Mutex::new(HashMap::new()),
            judging: Mutex::new(()),
            #[cfg(test)]
            scans: AtomicUsize::new(0),
            misses: Mutex::new(HashMap::new()),
        }
    }

    /// 除く範囲を変える。
    pub fn with_exclusions(mut self, exclusions: Exclusions) -> Self {
        self.exclusions = exclusions;
        self
    }

    /// 既定のほかに、Claude のアカウントのフォルダ（名前と `CLAUDE_CONFIG_DIR`）の `projects/` も読む。
    /// 除く範囲は、どのフォルダの記録にも同じに効く。既定と同じフォルダや、同じフォルダの2度目は読まない。
    pub fn with_accounts(mut self, accounts: impl IntoIterator<Item = (String, PathBuf)>) -> Self {
        let default = self.home.join(".claude");
        for (name, dir) in accounts {
            if dir != default && !self.accounts.iter().any(|(_, kept)| kept == &dir) {
                self.accounts.push((name, dir));
            }
        }
        self
    }

    /// 読む場所：既定（`None`）と、アカウントごとの `projects/`。
    fn roots(&self) -> impl Iterator<Item = (Option<&str>, PathBuf)> {
        std::iter::once((None, self.home.join(".claude/projects"))).chain(
            self.accounts
                .iter()
                .map(|(name, dir)| (Some(name.as_str()), dir.join("projects"))),
        )
    }

    /// 記録のフォルダ（読む場所の直下の本物のフォルダ）。記録がまだなければ空。既定の場所を読めなければ
    /// 失敗にし、アカウントの場所を読めなければその場所だけ飛ばす。
    fn folders(&self) -> Result<Vec<PathBuf>, SourceError> {
        let mut folders = Vec::new();
        for (account, root) in self.roots() {
            let listed = match fs::read_dir(&root) {
                Ok(entries) => entries.collect::<io::Result<Vec<_>>>(),
                Err(error) => Err(error),
            };
            let entries = match listed {
                Ok(entries) => entries,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) if account.is_none() => return Err(failed(error)),
                Err(_) => continue,
            };
            for entry in entries {
                // `file_type` はリンクを辿らない。
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    folders.push(entry.path());
                }
            }
        }
        Ok(folders)
    }

    /// 記録を見つけたアカウントの名前。既定のフォルダの記録と、表示しない・記録がないセッションは `None`。
    /// 一覧の画面には出さない（sources の中で持つだけ）。
    pub fn account_of(&self, id: &SessionId) -> Option<String> {
        let found = self.find(id).ok()??;
        self.accounts
            .iter()
            .find(|(_, dir)| found.path.starts_with(dir.join("projects")))
            .map(|(name, _)| name.clone())
    }

    fn found(id: &str, path: PathBuf) -> Option<Found> {
        let metadata = fs::symlink_metadata(&path).ok()?;
        if !metadata.file_type().is_file() {
            return None;
        }
        Some(Found {
            id: SessionId(id.to_string()),
            modified: metadata.modified().ok()?,
            len: metadata.len(),
            path,
        })
    }

    /// 同じ ID の記録のすべて。
    fn copies(&self, id: &SessionId) -> Result<Vec<Found>, SourceError> {
        if !is_session_id(&id.0) {
            return Ok(Vec::new());
        }
        let name = format!("{}.jsonl", id.0);
        Ok(self
            .folders()?
            .into_iter()
            .filter_map(|folder| Self::found(&id.0, folder.join(&name)))
            .collect())
    }

    /// 表示してよいセッションの記録。同じ ID が複数のフォルダにあれば新しいほう。
    /// 1つでも除く範囲に当たれば `None`。
    fn find(&self, id: &SessionId) -> Result<Option<Found>, SourceError> {
        let copies = self.copies(id)?;
        self.judge(&copies);
        if copies.iter().any(|found| self.excluded_record(found)) {
            return Ok(None);
        }
        Ok(copies.into_iter().max_by_key(|found| found.modified))
    }

    /// 観測しているだけのセッションを、一覧にも件数にも会話にも出さないか。`cwd` は観測した作業フォルダ。
    /// 作業フォルダが分からず記録もないセッションと、調べられないセッションは除く。
    pub fn hides(&self, id: &SessionId, cwd: Option<&str>) -> bool {
        if cwd.is_some_and(|cwd| self.exclusions.excludes(Path::new(cwd))) {
            return true;
        }
        match self.copies(id) {
            Ok(copies) if copies.is_empty() => cwd.is_none(),
            Ok(copies) => {
                self.judge(&copies);
                copies.iter().any(|found| self.excluded_record(found))
            }
            Err(_) => true,
        }
    }

    /// 表示できる記録があるか。
    pub fn has_record(&self, id: &SessionId) -> bool {
        matches!(self.find(id), Ok(Some(_)))
    }

    /// `(ID, 観測した作業フォルダ)` の並びをまとめて判定し、同じ順で返す。判定は [`Self::hides`] と
    /// [`Self::has_record`] を1件ずつ呼んだ場合と同じで、記録のフォルダの読み直しと、同じ作業フォルダの
    /// 判定を1回にする（1件ずつだと、件数×フォルダ数だけファイルを調べる）。
    pub fn visibility(&self, sessions: &[(&SessionId, Option<&str>)]) -> Vec<Visibility> {
        let wanted: HashMap<String, &SessionId> = sessions
            .iter()
            .filter(|(id, _)| is_session_id(&id.0))
            .map(|(id, _)| (format!("{}.jsonl", id.0), *id))
            .collect();
        let mut copies: HashMap<&SessionId, Vec<Found>> = HashMap::new();
        // 記録がないのに調べに行かないよう、対象がなければ読まない。
        let folders = match wanted.is_empty() {
            true => Ok(Vec::new()),
            false => self.folders(),
        };
        for folder in folders.iter().flatten() {
            // 少ないときは名前で直接確かめる。多いときと違って、フォルダの中身を読むより速い。
            let listed = (wanted.len() > LIST_ABOVE).then(|| names_in(folder, &wanted));
            // 一覧を読めないフォルダも、1件ずつ確かめる。
            let names = listed
                .and_then(Result::ok)
                .unwrap_or_else(|| wanted.keys().cloned().collect());
            for name in names {
                let id = wanted[&name];
                if let Some(found) = Self::found(&id.0, folder.join(&name)) {
                    copies.entry(id).or_default().push(found);
                }
            }
        }
        let mut cwds: HashMap<&str, bool> = HashMap::new();
        let mut excluded_cwd = |cwd| {
            *cwds
                .entry(cwd)
                .or_insert_with(|| self.exclusions.excludes(Path::new(cwd)))
        };
        // 作業フォルダだけで除けるものは、記録を読まない。
        let read: HashSet<&SessionId> = sessions
            .iter()
            .filter(|(_, cwd)| !cwd.is_some_and(&mut excluded_cwd))
            .map(|(id, _)| *id)
            .collect();
        self.judge(read.iter().filter_map(|id| copies.get(id)).flatten());
        sessions
            .iter()
            .map(|&(id, cwd)| {
                let excluded_cwd = cwd.is_some_and(&mut excluded_cwd);
                if excluded_cwd || (is_session_id(&id.0) && folders.is_err()) {
                    return Visibility::Hidden;
                }
                match copies.get(id) {
                    None if cwd.is_none() => Visibility::Hidden,
                    None => Visibility::Unrecorded,
                    Some(copies) if copies.iter().any(|found| self.excluded_record(found)) => {
                        Visibility::Hidden
                    }
                    Some(_) => Visibility::Recorded,
                }
            })
            .collect()
    }

    /// 記録のフォルダ名だけで除けるか。
    fn in_excluded_folder(&self, found: &Found) -> bool {
        let folder = found.path.parent().and_then(Path::file_name);
        folder.is_some_and(|f| self.exclusions.matches_encoded(&f.to_string_lossy()))
    }

    /// まだ調べていない分の大きさ。短くなった記録は、書き直されたので全部。中を読まずに除けるものは 0。
    fn unjudged(&self, found: &Found) -> u64 {
        if self.in_excluded_folder(found) {
            return 0;
        }
        let verdicts = self.verdicts.lock().unwrap_or_else(|p| p.into_inner());
        match verdicts.get(&found.path) {
            Some(verdict) if verdict.excluded => 0,
            Some(verdict) => found.len.checked_sub(verdict.scanned).unwrap_or(found.len),
            None => found.len,
        }
    }

    /// `records` のうち、まだ調べていないものを調べておく。このあとの [`Self::excluded_record`] は覚えた
    /// 判定を返すだけになる。
    ///
    /// 記録を読む間は、サービスのほかの処理が待つ。起動した直後の1回だけは全部の記録を読むので、多ければ
    /// 手分けし、同時に求められた分は先の1回を待って使う。
    fn judge<'a>(&self, records: impl IntoIterator<Item = &'a Found>) {
        let waiting: Vec<&Found> = records
            .into_iter()
            .filter(|found| self.unjudged(found) > 0)
            .collect();
        if waiting.is_empty() {
            return;
        }
        let _judging = self.judging.lock().unwrap_or_else(|p| p.into_inner());
        // 鍵を待つ間に、ほかが調べ終えたものは外す。大きいものから配ると、終わりがそろう。
        let mut sizes: Vec<(u64, &Found)> = waiting
            .into_iter()
            .map(|found| (self.unjudged(found), found))
            .filter(|(size, _)| *size > 0)
            .collect();
        sizes.sort_by_key(|(size, _)| std::cmp::Reverse(*size));
        let threads = match sizes.iter().map(|(size, _)| size).sum::<u64>() > SPLIT_ABOVE {
            true => std::thread::available_parallelism()
                .map_or(1, usize::from)
                .min(SCAN_THREADS)
                .min(sizes.len()),
            false => 1,
        };
        let next = AtomicUsize::new(0);
        let work = || {
            while let Some((_, found)) = sizes.get(next.fetch_add(1, Ordering::Relaxed)) {
                self.excluded_record(found);
            }
        };
        std::thread::scope(|scope| {
            for _ in 1..threads {
                // 起こせなければ、残りの分は起きたものとこのスレッドで調べる。
                let _ = std::thread::Builder::new().spawn_scoped(scope, work);
            }
            work();
        });
    }

    /// 記録のフォルダ名か、記録の中の `cwd` が除く範囲に当たるか。追記された分だけを調べ直す。
    fn excluded_record(&self, found: &Found) -> bool {
        if self.in_excluded_folder(found) {
            return true;
        }
        let mut verdict = {
            let verdicts = self.verdicts.lock().unwrap_or_else(|p| p.into_inner());
            verdicts.get(&found.path).copied().unwrap_or_default()
        };
        if verdict.excluded {
            return true;
        }
        if verdict.scanned == found.len {
            return false;
        }
        // 短くなっていたら書き直されたので、最初から調べる。
        let from = match verdict.scanned <= found.len {
            true => verdict.scanned.saturating_sub(SCAN_OVERLAP),
            false => 0,
        };
        let Ok(excluded) = self.scan_cwds(&found.path, from) else {
            return true;
        };
        verdict = Verdict {
            scanned: found.len,
            excluded,
        };
        let mut verdicts = self.verdicts.lock().unwrap_or_else(|p| p.into_inner());
        let kept = verdicts.entry(found.path.clone()).or_default();
        // 並行して調べたほうが除くと判定していたら、そのままにする。
        verdict.excluded |= kept.excluded;
        *kept = verdict;
        verdict.excluded
    }

    /// `from` から後ろの `"cwd":"…"` に、除く範囲のものがあるか。行の長さによらず調べる。
    fn scan_cwds(&self, path: &Path, from: u64) -> io::Result<bool> {
        #[cfg(test)]
        self.scans.fetch_add(1, Ordering::Relaxed);
        let mut file = open_regular(path)?;
        file.seek(SeekFrom::Start(from))?;
        let mut buf = Vec::new();
        // 同じ作業フォルダは何度も出るので、1度だけ判定する。ほとんどは前の行と同じなので、引用符までの
        // 並びが前と同じなら読み解かない。
        let mut seen = HashSet::new();
        let mut last: Vec<u8> = Vec::new();
        loop {
            let read = (&mut file).take(SCAN_CHUNK as u64).read_to_end(&mut buf)?;
            if read == 0 {
                return Ok(false);
            }
            let mut from = 0;
            while let Some(start) = find_cwd(&buf, from) {
                // 値は JSON の文字列。途中で切れていれば、次の読み込みで重ねて読む。
                let value = &buf[start + CWD_KEY.len() - 1..];
                from = start + CWD_KEY.len();
                if !last.is_empty() && value.starts_with(&last) {
                    continue;
                }
                let Some((cwd, len)) = first_string(value) else {
                    continue;
                };
                last.clear();
                last.extend_from_slice(&value[..len]);
                if seen.insert(cwd.clone()) && self.exclusions.excludes(Path::new(&cwd)) {
                    return Ok(true);
                }
            }
            let keep = buf.len().saturating_sub(SCAN_OVERLAP as usize);
            buf.drain(..keep);
        }
    }

    /// `since` 以降に書かれた記録を、新しい順に `limit` 件まで返す。読めない記録は飛ばす。
    pub fn recent(
        &self,
        since: Timestamp,
        limit: usize,
    ) -> Result<Vec<TranscriptSummary>, SourceError> {
        let mut newest: BTreeMap<SessionId, Found> = BTreeMap::new();
        for folder in self.folders()? {
            let Ok(entries) = fs::read_dir(&folder) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(id) = name.to_str().and_then(|n| n.strip_suffix(".jsonl")) else {
                    continue;
                };
                if !is_session_id(id) {
                    continue;
                }
                let Some(found) = Self::found(id, entry.path()) else {
                    continue;
                };
                if unix_secs(found.modified) < since.unix_secs() {
                    continue;
                }
                if newest
                    .get(&found.id)
                    .is_none_or(|kept| kept.modified < found.modified)
                {
                    newest.insert(found.id.clone(), found);
                }
            }
        }
        self.judge(newest.values());
        let mut found = Vec::new();
        for candidate in newest.into_values() {
            // 古いほうの写しが除く範囲に当たることもあるので、`find` で確かめる。
            if let Some(shown) = self.find(&candidate.id)? {
                found.push(shown);
            }
        }
        found.sort_by_key(|f| std::cmp::Reverse(f.modified));
        Ok(found
            .iter()
            .filter_map(|f| self.summarize(f))
            .take(limit)
            .collect())
    }

    /// セッション1つの一覧の情報。記録がなければ `None`。
    pub fn summary(&self, id: &SessionId) -> Result<Option<TranscriptSummary>, SourceError> {
        Ok(self.find(id)?.and_then(|found| self.summarize(&found)))
    }

    /// 作業フォルダが分からない記録（会話がまだないもの）と、読めない記録は `None`。
    fn summarize(&self, found: &Found) -> Option<TranscriptSummary> {
        let meta = {
            let cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
            cache
                .get(&found.path)
                .filter(|(len, modified, _)| (*len, *modified) == (found.len, found.modified))
                .map(|(_, _, meta)| meta.clone())
        };
        let meta = match meta {
            Some(meta) => meta,
            None => {
                let meta = self.read_meta(found).ok()?;
                let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
                cache.insert(
                    found.path.clone(),
                    (found.len, found.modified, meta.clone()),
                );
                meta
            }
        }?;
        Some(TranscriptSummary {
            id: found.id.clone(),
            modified: timestamp(found.modified)?,
            cwd: meta.cwd,
            name: meta.name,
            preview: meta.preview,
        })
    }

    fn read_meta(&self, found: &Found) -> io::Result<Option<Meta>> {
        let mut tail = Tail::default();
        let mut read = 0;
        for line in ReverseLines::new(open_regular(&found.path)?, found.len) {
            let line = line?;
            read += line.bytes.len();
            if let Some(value) = parse::value(&line.bytes) {
                tail.collect(&found.id, &value);
            }
            if read >= TAIL_BYTES || tail.complete() {
                break;
            }
        }
        if tail.cwd.is_none() {
            // 先頭の発言は「最後の発言」ではないので、末尾から取った値を残す。
            let preview = tail.preview.clone();
            let head = ForwardLines::new(open_regular(&found.path)?, 0)?;
            for line in head.take(HEAD_LINES) {
                if let Some(value) = parse::value(&line?.bytes) {
                    tail.collect(&found.id, &value);
                }
                if tail.cwd.is_some() {
                    break;
                }
            }
            tail.preview = preview;
        }
        let Some(cwd) = tail.cwd else {
            return Ok(None);
        };
        let kind = classify(
            Path::new(&cwd),
            &self.home,
            tail.entrypoint.as_deref(),
            tail.remote_control,
        );
        let name = match tail.custom_title.or(tail.agent_name).or(tail.ai_title) {
            Some(title) => format!("{kind}・{title}"),
            None => kind,
        };
        Ok(Some(Meta {
            cwd,
            name,
            preview: tail.preview,
        }))
    }

    /// 会話の1ページ。`detail` による省略は呼ぶ側で行う（ここは本文を全部返す）。
    /// 記録がなければ `None`。
    pub fn page(
        &self,
        id: &SessionId,
        query: &MessagePageQuery,
    ) -> Result<Option<MessagePage>, SourceError> {
        let Some(found) = self.find(id)? else {
            return Ok(None);
        };
        let file = open_regular(&found.path).map_err(failed)?;
        let limit = query.limit as usize;
        let before = query.before.map(u64::from);
        // 1件多く読んで、続きがあるかを確かめる。
        let mut messages = match query.after {
            Some(after) => {
                // `after` の行そのものは含めない。
                let after = u64::from(after);
                let lines = ForwardLines::new(file, after).map_err(failed)?;
                let lines = lines
                    .filter(|line| !matches!(line, Ok(l) if l.offset <= after))
                    .take_while(|line| line.as_ref().map_or(true, |l| within(l, found.len)))
                    .take_while(
                        |line| !matches!((line, before), (Ok(l), Some(b)) if l.offset >= b),
                    );
                collect(id, lines, limit + 1)?
            }
            None => {
                let end = before.map_or(found.len, |b| b.min(found.len));
                collect(id, ReverseLines::new(file, end), limit + 1)?
            }
        };
        let has_more = messages.len() > limit;
        messages.truncate(limit);
        if query.after.is_none() {
            messages.reverse();
        }
        Ok(Some(MessagePage {
            session: id.clone(),
            messages,
            has_more,
        }))
    }

    /// `seq` の発言（省いた本文を取るときに使う）。`seq` が行の先頭でなければ `None`。
    pub fn message(
        &self,
        id: &SessionId,
        seq: u32,
    ) -> Result<Option<ConversationMessage>, SourceError> {
        Ok(self
            .line_at(id, seq)?
            .and_then(|value| parse::message(id, seq, &value)))
    }

    /// 記録から読んだ発言の区切り（`block_id` は `{seq}-{番号}`、ツールの結果の中の添付は
    /// `{seq}-{番号}-{中の番号}`）。行を1度だけ読み、会話に出した添付ならその本体を、そうでなければ
    /// その発言を返す。会話に出していない行（サブエージェントの中など）や、記録がなければ `None`。
    /// ID はファイルの場所に使わず、行の位置と番号として読むだけ。
    pub fn block(
        &self,
        id: &SessionId,
        block: &BlockId,
    ) -> Result<Option<TranscriptBlock>, SourceError> {
        let Some(seq) = parse::block_seq(&block.0) else {
            return Ok(None);
        };
        let Some(mut value) = self.line_at(id, seq)? else {
            return Ok(None);
        };
        let Some(message) = parse::message(id, seq, &value) else {
            return Ok(None);
        };
        let shown = message
            .blocks
            .iter()
            .any(|shown| matches!(shown, ContentBlock::Attachment(a) if a.block_id == *block));
        if !shown {
            return Ok(Some(TranscriptBlock::Message(message)));
        }
        Ok(parse::attachment_place(&block.0)
            .filter(|&(place, _, _)| place == seq)
            .and_then(|(_, index, inner)| parse::take_attachment_at(&mut value, index, inner))
            .map(TranscriptBlock::Attachment))
    }

    /// 記録から読んだ発言の添付（[`Self::block`] の添付だけ）。
    pub fn attachment(
        &self,
        id: &SessionId,
        block: &BlockId,
    ) -> Result<Option<EncodedAttachment>, SourceError> {
        Ok(match self.block(id, block)? {
            Some(TranscriptBlock::Attachment(attachment)) => Some(attachment),
            _ => None,
        })
    }

    /// Deck が持つセッションの添付（deck-agent が付ける `{鍵}:{番号}` の ID）を、記録の末尾から探す。
    /// 鍵はツールの呼び出しの ID か、Deck が送った発言の UUID。Deck は出来事の添付の本体を保存しない
    /// ので、CLI が書いた記録から読む。見つからなければ `None`。
    ///
    /// 読むのは末尾の [`KEYED_SCAN_BYTES`] まで。鍵を `"uuid":"…"` か `"tool_use_id":"…"` の形で
    /// 含む行だけを JSON として読む。見つからなかった ID は、記録が伸びるまで探し直さない。
    pub fn keyed_attachment(
        &self,
        id: &SessionId,
        block: &BlockId,
    ) -> Result<Option<EncodedAttachment>, SourceError> {
        let Some((key, index)) = block.0.rsplit_once(':') else {
            return Ok(None);
        };
        let Some(index) = parse::number::<usize>(Some(index)) else {
            return Ok(None);
        };
        // 鍵は ID の形（英数字と `-`・`_`）に限る。JSON の文字列を書き換えずにそのまま探せる。
        let id_like = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
        if key.is_empty() || key.len() > MAX_KEY || !key.bytes().all(id_like) {
            return Ok(None);
        }
        let Some(found) = self.find(id)? else {
            return Ok(None);
        };
        let missed = (found.path.clone(), block.0.clone());
        {
            let misses = self.misses.lock().unwrap_or_else(|p| p.into_inner());
            if misses.get(&missed) == Some(&found.len) {
                return Ok(None);
            }
        }
        let attachment = self.scan_keyed(&found, key, index)?;
        if attachment.is_none() {
            let mut misses = self.misses.lock().unwrap_or_else(|p| p.into_inner());
            if misses.len() >= KEYED_MISSES {
                misses.clear();
            }
            misses.insert(missed, found.len);
        }
        Ok(attachment)
    }

    /// [`Self::keyed_attachment`] の、記録の末尾を読む部分。
    fn scan_keyed(
        &self,
        found: &Found,
        key: &str,
        index: usize,
    ) -> Result<Option<EncodedAttachment>, SourceError> {
        let file = open_regular(&found.path).map_err(failed)?;
        // 鍵を値に持つ行のほかは、JSON として読まずに飛ばす。
        let needles = [
            format!("\"uuid\":\"{key}\""),
            format!("\"tool_use_id\":\"{key}\""),
        ];
        let floor = found.len.saturating_sub(KEYED_SCAN_BYTES);
        for line in ReverseLines::between(file, floor, found.len) {
            let line = line.map_err(failed)?;
            if !needles.iter().any(|needle| contains(&line.bytes, needle)) {
                continue;
            }
            if let Some(decided) = parse::value(&line.bytes)
                .and_then(|mut value| parse::take_keyed_attachment(&mut value, key, index))
            {
                return Ok(decided);
            }
        }
        Ok(None)
    }

    /// `seq` の行。`seq` が行の先頭でなければ `None`。
    fn line_at(&self, id: &SessionId, seq: u32) -> Result<Option<Value>, SourceError> {
        let Some(found) = self.find(id)? else {
            return Ok(None);
        };
        let mut file = open_regular(&found.path).map_err(failed)?;
        if seq > 0 {
            let mut previous = [0];
            file.seek(SeekFrom::Start(u64::from(seq) - 1))
                .map_err(failed)?;
            if file.read(&mut previous).map_err(failed)? != 1 || previous[0] != b'\n' {
                return Ok(None);
            }
        }
        let mut lines = ForwardLines::new(file, u64::from(seq)).map_err(failed)?;
        let Some(line) = lines.next().transpose().map_err(failed)? else {
            return Ok(None);
        };
        // 長すぎて飛ばされたら、次の行は別の発言になる。
        if line.offset != u64::from(seq) || !within(&line, found.len) {
            return Ok(None);
        }
        Ok(parse::value(&line.bytes))
    }
}

/// `haystack` に `needle` が含まれるか。標準の文字列の検索（Two-Way）を使う。記録の行はふつう
/// UTF-8 なので写さずに探し、そうでない行だけ置き換えた写しで探す。
fn contains(haystack: &[u8], needle: &str) -> bool {
    String::from_utf8_lossy(haystack).contains(needle)
}

/// 行が `len` より前で終わっているか。除くかを調べたのは `len` までなので、その後に追記された行は
/// 次に調べ直すまで返さない。
fn within(line: &Line, len: u64) -> bool {
    line.offset + line.bytes.len() as u64 <= len
}

fn collect(
    id: &SessionId,
    lines: impl Iterator<Item = io::Result<Line>>,
    limit: usize,
) -> Result<Vec<ConversationMessage>, SourceError> {
    let mut messages = Vec::new();
    for line in lines {
        let line = line.map_err(failed)?;
        // `seq` は u32 なので、4 GiB より後ろの行は扱わない。
        let Ok(seq) = u32::try_from(line.offset) else {
            continue;
        };
        if let Some(message) =
            parse::value(&line.bytes).and_then(|value| parse::message(id, seq, &value))
        {
            messages.push(message);
            if messages.len() >= limit {
                break;
            }
        }
    }
    Ok(messages)
}

/// 末尾から読んで集める情報。新しい行が先に来るので、最初に見つけた値を残す。
#[derive(Default)]
struct Tail {
    cwd: Option<String>,
    entrypoint: Option<String>,
    custom_title: Option<String>,
    agent_name: Option<String>,
    ai_title: Option<String>,
    preview: Option<String>,
    remote_control: bool,
}

impl Tail {
    fn collect(&mut self, id: &SessionId, line: &Value) {
        let field = |slot: &mut Option<String>, key: &str| {
            if slot.is_none() {
                *slot = line
                    .get(key)
                    .and_then(Value::as_str)
                    .filter(|v| !v.is_empty())
                    .map(String::from);
            }
        };
        field(&mut self.cwd, "cwd");
        field(&mut self.entrypoint, "entrypoint");
        match line.get("type").and_then(Value::as_str) {
            Some("custom-title") => field(&mut self.custom_title, "customTitle"),
            Some("agent-name") => field(&mut self.agent_name, "agentName"),
            Some("ai-title") => field(&mut self.ai_title, "aiTitle"),
            Some("bridge-session") => self.remote_control = true,
            _ => {}
        }
        if self.preview.is_none()
            && let Some(message) = parse::message(id, 0, line)
            && message.role != MessageRole::System
        {
            self.preview = message.blocks.iter().rev().find_map(|block| match block {
                ContentBlock::Text(text) => Some(text.text.chars().take(PREVIEW_CHARS).collect()),
                _ => None,
            });
        }
    }

    /// これ以上読んでも名前と表示が変わらないか。
    fn complete(&self) -> bool {
        self.cwd.is_some()
            && self.entrypoint.is_some()
            && self.custom_title.is_some()
            && self.preview.is_some()
    }
}

/// 作業フォルダと起動元から、どこで動かした会話かを推測する。
fn classify(cwd: &Path, home: &Path, entrypoint: Option<&str>, remote_control: bool) -> String {
    let parts: Vec<&str> = cwd
        .strip_prefix(home)
        .map(|rest| rest.iter().filter_map(|p| p.to_str()).collect())
        .unwrap_or_default();
    let last = cwd
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("/");
    if let [".orca", "bots", bot, ..] = parts.as_slice() {
        return format!("Orca の bot（{bot}）");
    }
    let orca = entrypoint == Some("orca");
    // Orca の worktree は `orca/workspaces/<repo>/<名前>` か `…/worktrees/<repo>/<名前>`。
    let worktree = match parts.as_slice() {
        ["orca", "workspaces", repo, name, ..] => Some((repo, name)),
        [_, "worktrees", repo, name, ..] if orca => Some((repo, name)),
        _ => None,
    };
    if let Some((repo, name)) = worktree {
        return format!("Orca の worktree（{repo}/{name}）");
    }
    let bridge = parts
        .windows(3)
        .any(|w| w[0] == ".claude" && w[1] == "worktrees" && w[2].starts_with("bridge-"));
    if remote_control || bridge {
        return format!("Remote Control（{last}）");
    }
    if orca {
        return format!("Orca（{last}）");
    }
    format!("その他（{last}）")
}

#[cfg(test)]
mod tests;
