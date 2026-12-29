//! Codex が専用の写し（[`crate::codex_copy`]）の中で変えたものを、Issue の作業フォルダへ取り込む（#90）。
//! **まだどこからも呼ばない。**
//!
//! 使う順：Codex のプロセスが残っていないと確かめる → [`look`] で、変わったものを分けて、中身を Deck の側に取る →
//! [`Look`] を利用者に見せる → [`write()`] で、見せた中身を書く。途中で落ちたら、次の起動が [`unfinished`] で探し、
//! [`resume`] で続ける。
//!
//! - **書くのは、見せた中身そのもの。** [`look`] の後は写しを読まない。取った中身は、ハッシュが見せたものと同じ
//!   ときだけ書く。
//! - 書く前に、変えるものの今の姿が控えと同じかを全部確かめ、1つでも違えば何も書かない。どの道のりも、要素ごとに
//!   リンクをたどらずに開く。
//! - 計画（`plan.json`）を同期まで済ませてから、作業フォルダに触る。全部の中身を仮の名前で置いてから、名前を
//!   変えていく。
//! - ここは鍵を持たない。同じ会話の操作を重ねない、書いている間は作業フォルダをだれにも使わせない、待機の起動では
//!   触らない、の3つは呼ぶ側（`service/codex_import.rs`）が守る。
//!
//! 置き場所は [`CodexCopies::record`] のフォルダの中で、写しと一緒に消える。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use deck_agent::private_dir;
use deck_api::{DiffHunk, SessionId};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::codex_copy::{Base, CodexCopies, CopyError, Found, Kind, Limits, NotSeen, Reader, walk};
use crate::hidden::visible;
use crate::project_registry::write_private;
use crate::workspace::hooks::hex;
use crate::worktree_diff::{MAX_UNTRACKED_BYTES, Root};

mod names;
mod originals;
mod secrets;
mod text;
mod write;

use originals::Originals;
use secrets::{Quota, Seen};
pub use write::{Halt, Import, Imports, State, abandon, progress, resume, unfinished, write};

const LOOK_FILE: &str = "look.json";
/// 取り込む中身。名前は中身のハッシュ。
const AFTER_DIR: &str = "after";
/// `look.json` と `plan.json` の形の版。形を変えたら上げる。知らない版は、読まず、書かない。
const VERSION: u32 = 1;
/// Codex のログインのファイルを読む量の上限。
const MAX_LOGIN_BYTES: u64 = 1024 * 1024;
/// その中の、長い文字列の数の上限。
const MAX_LOGIN_VALUES: usize = 100;

/// 写しで変わったもの。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Look {
    /// 差分の版。見せたものが1つでも違えば変わる。[`write()`] に、見せたものの版を渡す。
    pub version: String,
    #[serde(flatten)]
    pub seen: Changes,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Changes {
    /// 写しの元の commit。
    pub commit: String,
    /// 道のりの順。
    pub changes: Vec<Change>,
    /// 控えの時の `.gitignore` で無視されるものの数（フォルダは1つと数える）。
    pub ignored: usize,
    /// 読めなかったもの。1つでもあれば、取り込めない。
    pub unread: Vec<String>,
}

impl Changes {
    /// 変わったものが、何もない。
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty() && self.unread.is_empty()
    }
}

/// 変わったもの1つ。実行の印は [`Kind::File`] の `exec`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    /// 道のりそのもの。人に見せるときは [`Change::shown`]。
    pub path: String,
    /// 控えの時の姿。足したものにはない。
    pub before: Option<Kind>,
    /// 今の姿。消したものにはない。
    pub after: Option<Kind>,
    pub sort: Sort,
    /// 行の差分。取り込めないもの、文字でないもの、大きすぎるものにはない。
    pub lines: Option<Lines>,
}

impl Change {
    /// 見えない文字を見える形にした道のり。
    pub fn shown(&self) -> String {
        visible(&self.path, &[])
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sort {
    /// いつも取り込む。
    Plain,
    /// 利用者が1つずつ選んだときだけ取り込む。
    Marked(Vec<Mark>),
    /// 取り込めない。
    Refused(Vec<Stop>),
}

/// 目立たせるわけ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mark {
    /// あとで勝手に動くか、道具やエージェントの動きを変える。
    Runs,
    Binary,
    NotUtf8,
    /// 長すぎて、途中で切って見せる行がある。
    LongLine,
    /// 大きすぎて、行の全部は見せられない。
    Big,
    /// 調べる量の上限を超え、秘密に見える文字列があるか分からない。
    Unchecked,
    /// 消したものと同じ中身が、取り込めないか、選ばないと取り込まれないものの中にある。
    Lost,
    /// 秘密に見える文字列（種類）が、元からある。行の中では伏せる。
    Secret(String),
}

/// 取り込めないわけ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stop {
    /// エージェントや git の設定になる名前。
    Name,
    Link,
    /// ソケット・FIFO・デバイス。
    Special,
    NotUtf8Name,
    /// ファイルとフォルダが入れ替わった。
    Swapped,
    /// 大文字小文字だけが違う名前と並ぶ。区別しないディスクでは、どちらかが消える。
    SameButCase,
    /// 秘密に見える文字列（種類）が、新しく増えたか、名前に入っている。
    Secret(String),
    /// その Codex のログインの値が入っている。
    Login,
}

impl fmt::Display for Mark {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Runs => "あとで自動で動くか、道具やエージェントの動きを変えるファイル",
            Self::Binary => "文字のファイルではない",
            Self::NotUtf8 => "UTF-8 でない文字がある",
            Self::LongLine => "長すぎて、途中までしか見せられない行がある",
            Self::Big => "大きすぎて、行の全部は見せられない",
            Self::Unchecked => "大きすぎるか数が多すぎて、秘密に見える文字列がないか調べられない",
            Self::Lost => {
                "同じ中身のものが、取り込めないか、選ばないと取り込まれない所にあり、これだけを取り込むと消えてしまう"
            },
            Self::Secret(kind) => return write!(f, "秘密に見える文字列（{kind}）が元からある"),
        })
    }
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Name => "エージェントや git の設定になる名前",
            Self::Link => "リンク",
            Self::Special => "ソケットや FIFO など、普通のファイルではないもの",
            Self::NotUtf8Name => "名前が UTF-8 でない",
            Self::Swapped => "ファイルとフォルダが入れ替わった",
            Self::SameButCase => "大文字小文字だけが違う名前が、ほかにある",
            Self::Secret(kind) => {
                return write!(
                    f,
                    "秘密に見える文字列（{kind}）が、新しく増えたか、名前に入っている"
                );
            }
            Self::Login => "Codex のログインの値が入っている",
        })
    }
}

/// 1つのファイルの、行の差分。見えない文字は見える形にし、秘密に見える文字列は伏せてある。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lines {
    /// 行の終わりの CRLF は、行ごとの `cr`。
    pub hunks: Vec<DiffHunk>,
    pub additions: u32,
    pub deletions: u32,
    /// 上限で、残りの行を省いた。
    pub truncated: bool,
    /// 終わりに改行がない。
    pub open_end_before: bool,
    pub open_end_after: bool,
}

#[derive(Debug)]
pub enum ImportError {
    /// 控えか、元の commit を読めない。
    Copy(CopyError),
    NotSeen(NotSeen),
    /// まだ調べていない。
    NotLooked,
    /// 見せた後に、調べ直した。もう一度見せる。
    Stale,
    /// 読めなかったものがある。
    Unread(Vec<String>),
    /// 選べないものを選んだ。
    NotOffered(String),
    /// 取り込むものがない。
    Nothing,
    /// 作業フォルダの今の姿が、控えと違う。何も書いていない。
    Conflict(Vec<String>),
    /// もう書き始めている。
    Started,
    /// 取っておいた中身が、見せたものと違う。何も書いていない。
    Broken(String),
    /// 別の Deck の計画。
    OtherDeck,
    /// 計画の作業フォルダが、会話の今の作業フォルダと違う。
    OtherWorktree,
    /// この Deck の知らない形の記録。
    UnknownVersion(u32),
    Failed(String),
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Copy(why) => why.fmt(f),
            Self::NotSeen(why) => why.fmt(f),
            Self::NotLooked => f.write_str("Codex の変更を、まだ調べていない"),
            Self::Stale => f.write_str("見せた後に変更を調べ直した。もう一度見てから取り込む"),
            Self::Unread(paths) => {
                write!(
                    f,
                    "読めなかったものがあるので取り込めない: {}",
                    listed(paths)
                )
            }
            Self::NotOffered(path) => {
                write!(f, "選んで取り込めるものではない: {}", visible(path, &[]))
            }
            Self::Nothing => f.write_str("取り込むものがない"),
            Self::Conflict(paths) => write!(
                f,
                "作業フォルダのファイルが、Codex を始めた時から変わっているので取り込めない: {}",
                listed(paths)
            ),
            Self::Started => f.write_str("この変更は、もう取り込みを始めている"),
            Self::Broken(path) => write!(
                f,
                "取っておいた中身が見せたものと違うので取り込めない: {}",
                visible(path, &[])
            ),
            Self::OtherDeck => f.write_str("取り込みの計画が、この Deck のものではない"),
            Self::OtherWorktree => {
                f.write_str("取り込みの計画の作業フォルダが、この会話の今の作業フォルダと違う")
            }
            Self::UnknownVersion(version) => {
                write!(
                    f,
                    "取り込みの記録が、この Deck の知らない形（版 {version}）"
                )
            }
            Self::Failed(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for ImportError {}

impl From<CopyError> for ImportError {
    fn from(error: CopyError) -> Self {
        Self::Copy(error)
    }
}

impl From<NotSeen> for ImportError {
    fn from(why: NotSeen) -> Self {
        Self::NotSeen(why)
    }
}

/// 名前を並べる数の上限。残りは数だけを書く。
const LISTED: usize = 10;

fn listed(paths: &[String]) -> String {
    let shown: Vec<String> = paths.iter().take(LISTED).map(|p| visible(p, &[])).collect();
    match paths.len().saturating_sub(LISTED) {
        0 => shown.join("、"),
        rest => format!("{} ほか {rest} 件", shown.join("、")),
    }
}

fn failed(path: &Path) -> impl Fn(io::Error) -> ImportError {
    let shown = visible(&path.display().to_string(), &[]);
    move |error| ImportError::Failed(format!("{shown}: {error}"))
}

/// 記録のファイルの外側。
#[derive(Serialize, Deserialize)]
struct Saved<B> {
    version: u32,
    body: B,
}

fn save(path: &Path, body: &impl Serialize) -> Result<(), ImportError> {
    let version = VERSION;
    let text = serde_json::to_vec(&Saved { version, body })
        .map_err(|error| ImportError::Failed(error.to_string()))?;
    write_private(path, &text).map_err(failed(path))
}

fn load<B: DeserializeOwned>(path: &Path) -> Result<Option<B>, ImportError> {
    let text = match fs::read(path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(failed(path)(error)),
    };
    let broken = |error| ImportError::Failed(format!("{}: {error}", path.display()));
    // 知らない版は、中身の形も違う。先に番号だけを読む。
    let known: Saved<serde::de::IgnoredAny> = serde_json::from_slice(&text).map_err(broken)?;
    if known.version != VERSION {
        return Err(ImportError::UnknownVersion(known.version));
    }
    let saved: Saved<B> = serde_json::from_slice(&text).map_err(broken)?;
    Ok(Some(saved.body))
}

/// 前に [`look`] で調べた結果。まだなら `None`。
pub fn looked(copies: &CodexCopies, session: &SessionId) -> Result<Option<Look>, ImportError> {
    let path = copies.record(session)?.join(LOOK_FILE);
    let look: Option<Look> = load(&path)?;
    match look {
        Some(look) if look.version != look.seen.version()? => Err(ImportError::Failed(format!(
            "{}: 中身が版と合わない",
            path.display()
        ))),
        look => Ok(look),
    }
}

impl Changes {
    fn version(&self) -> Result<String, ImportError> {
        let text =
            serde_json::to_vec(self).map_err(|error| ImportError::Failed(error.to_string()))?;
        Ok(hex(&Sha256::digest(text)))
    }
}

/// 写しを控えと比べ、変わったものを分け、取り込む中身を Deck の側に取る。Codex のプロセスが残っていないと確かめて
/// から呼ぶ。前に調べたものは置き換える。書き始めた後は断る。
///
/// `worktree` と `clone` は [`CodexCopies::make`] に渡したもの（元の中身を commit から読む）。`login` は、その Codex の
/// `auth.json`。渡したのに読めなければ、ログインの値が混ざっていないと言えないので失敗にする。
pub fn look(
    copies: &CodexCopies,
    session: &SessionId,
    worktree: &Path,
    clone: &Path,
    login: Option<&Path>,
) -> Result<Look, ImportError> {
    if progress(copies, session)?.is_some() {
        return Err(ImportError::Started);
    }
    let base = copies.base(session)?;
    let tree = copies.tree(session)?;
    let record = copies.record(session)?;
    let (look_file, stash) = (record.join(LOOK_FILE), Stash(record.join(AFTER_DIR)));
    // ここから先で失敗したら、前に見せたものも取り込めない。
    match fs::remove_file(&look_file) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            return Err(failed(&look_file)(error));
        }
        _ => {}
    }
    stash.clear()?;
    let look = examine(base, &tree, &stash, worktree, clone, login)
        .and_then(|look| save(&look_file, &look).map(|()| look));
    // 増えた秘密が入っているかもしれないので、残さない。
    if look.is_err()
        && let Err(error) = stash.clear()
    {
        eprintln!(
            "deck-service: {} の取り込む中身を消せない: {error}",
            session.0
        );
    }
    look
}

fn examine(
    base: Base,
    tree: &Path,
    stash: &Stash,
    worktree: &Path,
    clone: &Path,
    login: Option<&Path>,
) -> Result<Look, ImportError> {
    let login = match login {
        Some(path) => login_values(path)?,
        None => Vec::new(),
    };
    let found = walk(
        tree,
        &Limits::default(),
        Some(&base.ignore_rules()?),
        &mut |_, _| Ok(()),
    )?;
    let mut seen = compare(base.commit, base.files, found);
    refuse_names(&mut seen.changes, &login);
    let originals = Originals::open(worktree, clone, &seen)?;
    let after = stash.fill(tree, &seen.changes, &login)?;
    let before = originals.examine(&seen.changes, &login)?;
    sort_out(&mut seen.changes, &before, &after, &originals.called()?);
    text::add_lines(&mut seen.changes, &before, &after, &originals, stash)?;
    mark_lost(&mut seen.changes);
    stash.keep_only(&seen.changes)?;
    // 元の中身を探し終わるまでは、そのままの名前が要る。
    mask_names(&mut seen, &login);
    Ok(Look {
        version: seen.version()?,
        seen,
    })
}

/// 名前（フォルダも）かリンクの指す先に、秘密に見える文字列かログインの値が入ったものは、取り込めない。
fn refuse_names(changes: &mut [Change], login: &[String]) {
    for change in changes {
        let sides = [&change.before, &change.after].into_iter().flatten();
        let targets = sides.filter_map(|kind| match kind {
            Kind::Link { target, .. } => Some(target),
            _ => None,
        });
        let names = targets.chain([&change.path]);
        let stops: Vec<Stop> = names.flat_map(|n| secrets::in_name(n, login)).collect();
        for stop in stops {
            change.sort.refuse(stop);
        }
    }
}

/// 記録と画面に、名前の中の秘密を残さない。取り込めるものの名前は、変わらない。
fn mask_names(seen: &mut Changes, login: &[String]) {
    let mask = |name: &mut String| *name = secrets::masked_name(name, login);
    seen.unread.iter_mut().for_each(mask);
    for change in &mut seen.changes {
        mask(&mut change.path);
        for kind in [&mut change.before, &mut change.after]
            .into_iter()
            .flatten()
        {
            if let Kind::Link { target, .. } = kind {
                mask(target);
            }
        }
    }
}

/// 控えと、写しで見つけたものを比べる。中身を見なくても取り込めないと分かるものは、ここで分ける。
fn compare(commit: String, base: Vec<Found>, found: Vec<Found>) -> Changes {
    let mut pairs: BTreeMap<String, (Option<Kind>, Option<Kind>)> = BTreeMap::new();
    let (mut ignored, mut unread, mut bad_names) = (0, Vec::new(), Vec::new());
    let mut twins = names::Twins::default();
    for Found { path, kind } in base.iter().chain(&found) {
        if *kind != Kind::BadName {
            twins.add(path);
        }
    }
    for Found { path, kind } in found {
        match kind {
            Kind::Ignored { .. } => ignored += 1,
            Kind::Unreadable => unread.push(path),
            // 読める形に直した名前なので、ほかの物の名前と同じになることがある。
            Kind::BadName => bad_names.push((path, (None, Some(kind)))),
            kind => pairs.entry(path).or_default().1 = Some(kind),
        }
    }
    let hidden: HashSet<&str> = unread.iter().map(String::as_str).collect();
    for Found { path, kind } in base {
        // 読めなかったものを、消したとは言わない。
        if !hidden.contains(path.as_str()) && !folders_of(&path).any(|f| hidden.contains(f)) {
            pairs.entry(path).or_default().0 = Some(kind);
        }
    }
    pairs.retain(|_, (before, after)| before != after);

    let mut swapped = HashSet::new();
    for path in pairs.keys() {
        for folder in folders_of(path).filter(|folder| pairs.contains_key(*folder)) {
            swapped.extend([folder.to_string(), path.clone()]);
        }
    }
    let mut changes: Vec<Change> = pairs
        .into_iter()
        .chain(bad_names)
        .map(|(path, (before, after))| {
            let mut stops = Vec::new();
            if names::is_reserved(&path) {
                stops.push(Stop::Name);
            }
            for kind in [&before, &after].into_iter().flatten() {
                let stop = match kind {
                    Kind::Link { .. } => Stop::Link,
                    Kind::Socket | Kind::Fifo | Kind::Device => Stop::Special,
                    Kind::Git => Stop::Name,
                    Kind::BadName => Stop::NotUtf8Name,
                    Kind::File { .. } | Kind::Unreadable | Kind::Ignored { .. } => continue,
                };
                if !stops.contains(&stop) {
                    stops.push(stop);
                }
            }
            if swapped.contains(&path) {
                stops.push(Stop::Swapped);
            }
            // 名前を変えただけのときに、消す方だけが取り込まれないように、両方を止める。
            if (before.is_none() || after.is_none()) && twins.has(&path) {
                stops.push(Stop::SameButCase);
            }
            Change {
                path,
                before,
                after,
                sort: match stops.is_empty() {
                    true => Sort::Plain,
                    false => Sort::Refused(stops),
                },
                lines: None,
            }
        })
        .collect();
    changes.sort_by(|a, b| a.path.cmp(&b.path));
    Changes {
        commit,
        changes,
        ignored,
        unread,
    }
}

/// `path` の途中のフォルダ。
fn folders_of(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(|(at, _)| &path[..at])
}

/// 中身を見て分ける。`before`・`after` は道のりごと。`called` は、フックが呼ぶファイル。
fn sort_out(
    changes: &mut [Change],
    before: &HashMap<String, Seen>,
    after: &HashMap<String, Seen>,
    called: &HashSet<String>,
) {
    // 名前を変えただけで「増えた」と言わないように、木の全体で数える。変わらないファイルは、両側で同じ。
    let mut total: HashMap<&secrets::Form, i64> = HashMap::new();
    // 今の中身を全部は調べていないものから、なくなったとは言わない。
    let known = |path: &String| after.get(path).is_none_or(|seen| !seen.unchecked);
    let gone = before
        .iter()
        .filter(|(path, _)| known(path))
        .map(|(_, seen)| (seen, -1));
    for (seen, sign) in gone.chain(after.values().map(|seen| (seen, 1))) {
        for (form, count) in &seen.forms {
            *total.entry(form).or_default() += sign * i64::from(*count);
        }
    }
    let nothing = Seen::default();
    for change in &mut *changes {
        if change.is_refused() {
            continue;
        }
        let was = before.get(&change.path).unwrap_or(&nothing);
        let is = after.get(&change.path).unwrap_or(&nothing);
        let more = |(form, count): (&secrets::Form, &u32)| {
            let grew = *count > was.forms.get(form).copied().unwrap_or(0);
            (grew && total[form] > 0).then(|| form.kind.to_string())
        };
        let grown: BTreeSet<String> = is.forms.iter().filter_map(more).collect();
        let mut stops: Vec<Stop> = grown.into_iter().map(Stop::Secret).collect();
        if was.login || is.login {
            stops.push(Stop::Login);
        }
        if !stops.is_empty() {
            change.sort = Sort::Refused(stops);
            continue;
        }
        let mut marks = Vec::new();
        for (hit, mark) in [
            (
                names::runs_later(&change.path)
                    || called.contains(&change.path)
                    || was.script
                    || is.script,
                Mark::Runs,
            ),
            (was.unchecked || is.unchecked, Mark::Unchecked),
            (was.binary || is.binary, Mark::Binary),
            (was.not_utf8 || is.not_utf8, Mark::NotUtf8),
            (was.long_line || is.long_line, Mark::LongLine),
        ] {
            if hit {
                marks.push(mark);
            }
        }
        let kinds: BTreeSet<&str> = [was, is]
            .into_iter()
            .flat_map(|seen| seen.forms.keys().map(|form| form.kind))
            .collect();
        marks.extend(kinds.into_iter().map(|kind| Mark::Secret(kind.into())));
        if !marks.is_empty() {
            change.sort = Sort::Marked(marks);
        }
    }
}

/// 消したものと同じ中身が、取り込めないか、選ばないと取り込まれないものの中にあれば、消す方を目立たせる。
/// 行の差分を付けるときにも目立つものが増えるので、そのあとで呼ぶ。
fn mark_lost(changes: &mut [Change]) {
    let sha256 = |kind: &Option<Kind>| match kind {
        Some(Kind::File { sha256, .. }) => Some(sha256.clone()),
        _ => None,
    };
    let held = changes.iter().filter(|change| change.sort != Sort::Plain);
    let left: HashSet<String> = held.filter_map(|change| sha256(&change.after)).collect();
    for change in changes {
        if change.after.is_none() && sha256(&change.before).is_some_and(|was| left.contains(&was)) {
            change.mark(Mark::Lost);
        }
    }
}

impl Sort {
    fn refuse(&mut self, stop: Stop) {
        match self {
            Self::Refused(stops) if stops.contains(&stop) => {}
            Self::Refused(stops) => stops.push(stop),
            _ => *self = Self::Refused(vec![stop]),
        }
    }
}

impl Change {
    fn mark(&mut self, mark: Mark) {
        match &mut self.sort {
            Sort::Plain => self.sort = Sort::Marked(vec![mark]),
            Sort::Marked(marks) => marks.push(mark),
            Sort::Refused(_) => {}
        }
    }

    fn is_refused(&self) -> bool {
        matches!(self.sort, Sort::Refused(_))
    }

    /// 両側のファイルの大きさの、大きい方。
    fn bytes(&self) -> u64 {
        let bytes = |kind: &Kind| match kind {
            Kind::File { bytes, .. } => *bytes,
            _ => 0,
        };
        let sides = [&self.before, &self.after];
        sides.into_iter().flatten().map(bytes).max().unwrap_or(0)
    }

    fn is_big(&self) -> bool {
        self.bytes() > MAX_UNTRACKED_BYTES
    }
}

/// `auth.json` にある、長い文字列。覚えておくのは、調べている間だけ。
fn login_values(path: &Path) -> Result<Vec<String>, ImportError> {
    // 書いたのは Codex なので、リンクや FIFO かもしれない。
    let (folder, name) = (
        path.parent(),
        path.file_name().and_then(|name| name.to_str()),
    );
    let text = folder.zip(name).and_then(|(folder, name)| {
        let (file, bytes) = Root::at(folder).ok()?.open_file(name)?;
        let mut text = Vec::new();
        let read = io::Read::take(file, MAX_LOGIN_BYTES + 1);
        io::copy(&mut { read }, &mut text).ok()?;
        (bytes <= MAX_LOGIN_BYTES && text.len() as u64 <= MAX_LOGIN_BYTES).then_some(text)
    });
    // 失敗の文に、中身が混ざらないようにする。
    let value = text.and_then(|text| serde_json::from_slice(&text).ok());
    let value = value.ok_or_else(|| {
        ImportError::Failed("Codex のログインを読めないので、混ざっていないか確かめられない".into())
    })?;
    let mut values = Vec::new();
    secrets::long_texts(&value, &mut values);
    // 数だけ、全部の中身を探し直すことになる。
    if values.len() > MAX_LOGIN_VALUES {
        return Err(ImportError::Failed(
            "Codex のログインの値が多すぎて、混ざっていないか確かめられない".into(),
        ));
    }
    // 伏せるとき、短い方が長い方の一部を先に消さないように。
    values.sort_by_key(|value| std::cmp::Reverse(value.len()));
    Ok(values)
}

/// 取り込む中身の置き場所。
struct Stash(PathBuf);

impl Stash {
    fn clear(&self) -> Result<(), ImportError> {
        match fs::remove_dir_all(&self.0) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(failed(&self.0)(error)),
            _ => private_dir(&self.0).map_err(failed(&self.0)),
        }
    }

    fn place(&self, sha256: &str) -> PathBuf {
        self.0.join(sha256)
    }

    /// 写しから中身を取り、取ったものを調べる。
    fn fill(
        &self,
        tree: &Path,
        changes: &[Change],
        login: &[String],
    ) -> Result<HashMap<String, Seen>, ImportError> {
        let root = Root::at(tree).map_err(failed(tree))?;
        let mut reader = Reader::new(root, &Limits::default());
        let (mut seen, mut quota) = (HashMap::new(), Quota::default());
        for change in changes.iter().filter(|change| !change.is_refused()) {
            let Some(Kind::File { sha256, .. }) = &change.after else {
                continue;
            };
            let place = self.place(sha256);
            let mut options = fs::OpenOptions::new();
            options.write(true).create(true).truncate(true).mode(0o600);
            let mut file = options.open(&place).map_err(failed(&place))?;
            let now = reader.at(&change.path, &mut |_, chunk| file.write_all(chunk))?;
            if now != change.after {
                let why = format!("見ている間に写しが変わった: {:?}", change.path);
                return Err(NotSeen::Failed(why).into());
            }
            file.sync_all().map_err(failed(&place))?;
            let file = fs::File::open(&place).map_err(failed(&place))?;
            let found = Seen::read(file, login, &mut quota).map_err(failed(&place))?;
            seen.insert(change.path.clone(), found);
        }
        Ok(seen)
    }

    /// 取り込めないと分かったものの中身は、残さない。
    fn keep_only(&self, changes: &[Change]) -> Result<(), ImportError> {
        let used: HashSet<&str> = changes
            .iter()
            .filter(|change| !change.is_refused())
            .filter_map(|change| match &change.after {
                Some(Kind::File { sha256, .. }) => Some(sha256.as_str()),
                _ => None,
            })
            .collect();
        for entry in fs::read_dir(&self.0).map_err(failed(&self.0))? {
            let entry = entry.map_err(failed(&self.0))?;
            if !entry.file_name().to_str().is_some_and(|n| used.contains(n)) {
                fs::remove_file(entry.path()).map_err(failed(&entry.path()))?;
            }
        }
        let folder = fs::File::open(&self.0).map_err(failed(&self.0))?;
        folder.sync_all().map_err(failed(&self.0))
    }
}

#[cfg(test)]
mod tests;
