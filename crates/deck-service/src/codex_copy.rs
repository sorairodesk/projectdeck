//! Codex に渡す、企画のコードの専用の写し（#90）。呼ぶのは [`crate::codex_workshop`]。
//!
//! Codex には Issue の作業フォルダを渡さず、その今の commit だけの浅い clone を、会話ごとに1つ作って渡す。
//! できた中身は、作った直後に取った控え（[`Base`]）と比べて、後で取り込む。
//!
//! 使う順：[`head`] で commit を利用者に見せる → [`CodexCopies::make`] → [`compare`] で、写しに入らない変更を
//! 見せる → Codex が終わったら、[`walk`] に [`Base::ignore_rules`] を渡して写しを見る → [`CodexCopies::remove`]。
//!
//! - 写しは `<worktree_root>/.deck-codex/<Deck の印>-<会話の ID>/tree`、控えは
//!   `<data_dir>/codex-results/<会話の ID>/base.json`。フォルダは 700、控えは 600。印は [`crate::clones`] と同じで、
//!   同じ `worktree_root` を使う別の Deck の写しには触らない。
//! - 写しは仮の名前で作り、できたら名前を変える。消すときも、仮の名前に変えてから、控えと一緒に消す。
//! - `git` は [`crate::worktree_diff`] の守った呼び方だけを使う。属性は読ませないので、改行の変換も効かず、写しは
//!   commit の中身そのものになる。
//! - ここは鍵を持たない。同じ会話の [`CodexCopies::make`] と消す操作、作っている間の
//!   [`CodexCopies::remove_unfinished`] が重ならないようにするのは、呼ぶ側。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::fs;
use std::io::{self, ErrorKind};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use deck_agent::{FORBIDDEN_NAMES, private_dir};
use deck_api::{SessionId, is_plain_id};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::clones::{free_mib, owner_mark};
use crate::project_registry::write_private;
use crate::workspace::hooks::hex;
use crate::worktree_diff::{
    Git, Prepared, REQUEST_TIMEOUT, ReadError, fresh_git, is_sha, named_filters, prepare,
};

mod ignores;
mod walk;
mod wipe;

pub use ignores::IgnoreRules;
pub(crate) use walk::Reader;
pub use walk::{Found, Kind, Limits, NotSeen, Tee, walk};
use walk::{IgnoredIn, MAX_PATH_BYTES, ignored_in};
use wipe::remove_tree;

/// 写しの置き場所（`worktree_root` の中）。
const COPIES_DIR: &str = ".deck-codex";
/// 作りかけと消しかけの頭。あとに、Deck の印と乱数が続く。
const TEMP_PREFIX: &str = ".tmp-";
/// 控えの置き場所（`data_dir` の中）。
const RESULTS_DIR: &str = "codex-results";
const BASE_FILE: &str = "base.json";
/// 控えの形の版。形を変えたら上げる。知らない版の控えは、読まず、消さない（前の版の Deck に戻したとき）。
const BASE_VERSION: u32 = 1;
/// clone を待つ時間。
const CLONE_LIMIT: Duration = Duration::from_secs(120);
/// 写す元で動く `git upload-pack`。`-c` の守りは、clone の相手側には渡らない。
const UPLOAD_PACK: &str = "--upload-pack=git -c protocol.allow=never -c core.sshCommand=false \
                           -c core.hooksPath=/dev/null upload-pack";
/// commit していない変更の一覧。`--ignore-submodules=dirty` を外すと、中の別のリポジトリでも `git status` が
/// 動き、そこに書かれたフィルターが動く。
const STATUS: &[&str] = &[
    "status",
    "--porcelain=v1",
    "-z",
    "--untracked-files=all",
    "--no-renames",
    "--ignore-submodules=dirty",
];
/// 写しを作った後に残しておく空き（MiB）。
const SPARE_MIB: u64 = 20 * 1024;
/// 控えに持つ `.gitignore` の、合わせた大きさの上限。
const MAX_IGNORES: usize = 1024 * 1024;
/// 消すのを試す回数。
const WIPE_TRIES: u32 = 5;

/// 写しを作った直後の控え。取り込むときの「元」になる。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Base {
    pub commit: String,
    /// 写しの全部のファイルとリンク（`.git` を除く）。道のりの順。
    pub files: Vec<Found>,
    /// その時の `.gitignore`。Codex が書き換えても、無視するものの決まりは元のものを使う。
    pub ignores: Vec<Ignore>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ignore {
    pub path: String,
    pub text: Vec<u8>,
}

/// `base.json` の中身。
#[derive(Serialize, Deserialize)]
struct Saved<B> {
    version: u32,
    #[serde(flatten)]
    base: B,
}

/// 版の番号だけを読む。
#[derive(Deserialize)]
struct Version {
    version: u32,
}

/// 控えと違う、Issue の作業フォルダのファイル。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Differences {
    /// commit していない変更（足しただけのものも）。写しに入らない。
    pub uncommitted: Vec<String>,
    /// 変えていないのに、始めから違うもの（改行や文字の符号の変換など）。取り込めないので、始める前に断る。
    pub from_start: Vec<String>,
}

/// 消し残しを探すための一覧。どれも、この Deck のものだけ。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Leftovers {
    /// できあがった写しのある会話。
    pub copies: Vec<SessionId>,
    /// 控えのフォルダのある会話。`copies` にないものは、作っている途中で落ちた（控えを書いた後、写しの名前を
    /// 変える前）か、写しだけをなくしたもの。[`CodexCopies::remove`] で消すまで、同じ会話の
    /// [`CodexCopies::make`] は [`CopyError::Exists`] になる。
    pub records: Vec<SessionId>,
    /// 作りかけと消しかけの、写しと控え。
    pub unfinished: Vec<PathBuf>,
}

/// 初版では写しを作らない企画。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    Submodule(String),
    /// 属性でフィルターを指している（LFS など）。
    Filter(String),
    /// Codex の設定になる名前（`.codex`・`.agents`）。
    CodexFiles(String),
    /// 大文字小文字だけが違う。
    SameButCase(String, String),
    NotUtf8(String),
    /// 中身の一部を持たない clone。読むと、取りに行くプログラムを git が起こすことがある。
    PartialClone,
    /// `git` の一覧が上限で切れ、残りに何があるか分からない。
    ListCut,
    /// 写しを作った直後から作業フォルダと違う（取り込めない）。
    DiffersFromStart(Vec<String>),
}

#[derive(Debug)]
pub enum CopyError {
    Refused(Refusal),
    /// 作業フォルダが、企画の clone とは別のリポジトリのもの。
    OtherRepository,
    /// 作業フォルダの commit が、見せたものと違う。
    Moved,
    /// その会話の写しか控えが、もうある。
    Exists,
    /// この Deck の知らない形の控え。
    UnknownVersion(u32),
    NoSpace {
        free_mib: u64,
        need_mib: u64,
    },
    NotSeen(NotSeen),
    /// `detail` は記録にだけ残す（`git` の出力が入る）。
    Git {
        shown: &'static str,
        detail: String,
    },
    Failed(String),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Submodule(path) => write!(f, "サブモジュールがある: {path:?}"),
            Self::Filter(path) => write!(
                f,
                "Git LFS などのフィルターを使っている（filter=）: {path:?}"
            ),
            Self::CodexFiles(path) => write!(f, "Codex の設定になるファイルがある: {path:?}"),
            Self::SameButCase(a, b) => {
                write!(f, "大文字小文字だけが違う名前がある: {a:?} と {b:?}")
            }
            Self::NotUtf8(path) => write!(f, "UTF-8 でない名前がある: {path:?}"),
            Self::PartialClone => f.write_str("中身の一部を持たない clone（部分 clone）"),
            Self::ListCut => f.write_str("ファイルが多すぎて、一覧を最後まで読めない"),
            Self::DiffersFromStart(paths) => {
                let shown: Vec<_> = paths
                    .iter()
                    .take(5)
                    .map(|path| format!("{path:?}"))
                    .collect();
                write!(
                    f,
                    "変えていないのに、写しと中身の違うファイルが {} 件ある（改行の変換など）: {}",
                    paths.len(),
                    shown.join("、")
                )
            }
        }
    }
}

impl fmt::Display for CopyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(why) => write!(f, "この企画では Codex の写しを作れない。{why}"),
            Self::OtherRepository => f.write_str("作業フォルダが、この企画の clone のものではない"),
            Self::Moved => {
                f.write_str("作業フォルダの commit が変わった。もう一度確かめてから始める")
            }
            Self::Exists => f.write_str("この会話の写しは、もうある"),
            Self::UnknownVersion(version) => {
                write!(f, "写しの控えが、この Deck の知らない形（版 {version}）")
            }
            Self::NoSpace { free_mib, need_mib } => write!(
                f,
                "ディスクの空きが足りない（空き {:.1} GiB、要るのは {:.1} GiB）",
                *free_mib as f64 / 1024.0,
                *need_mib as f64 / 1024.0
            ),
            Self::NotSeen(why) => why.fmt(f),
            Self::Git { shown, .. } => f.write_str(shown),
            Self::Failed(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for CopyError {}

impl From<ReadError> for CopyError {
    fn from(error: ReadError) -> Self {
        Self::Git {
            shown: error.shown,
            detail: error.detail,
        }
    }
}

impl From<NotSeen> for CopyError {
    fn from(why: NotSeen) -> Self {
        Self::NotSeen(why)
    }
}

impl From<Refusal> for CopyError {
    fn from(why: Refusal) -> Self {
        Self::Refused(why)
    }
}

fn failed(path: &Path) -> impl Fn(io::Error) -> CopyError {
    move |error| CopyError::Failed(format!("{}: {error}", path.display()))
}

/// 作業フォルダの、今の commit。利用者に見せて、[`CodexCopies::make`] にそのまま渡す。`clone` は、企画の本体の
/// clone。
pub fn head(worktree: &Path, clone: &Path) -> Result<String, CopyError> {
    head_of(&prepare_of(worktree, clone)?.git)
}

/// commit していない変更の数。写しには入らないので、始める前に利用者に見せる。
pub fn uncommitted(worktree: &Path, clone: &Path) -> Result<usize, CopyError> {
    Ok(changed(&prepare_of(worktree, clone)?.git)?.len())
}

/// `path` が、写しの置き場所の下か。作業フォルダとして受けないために使う。
pub fn is_inside_copies(path: &Path) -> bool {
    path.components().any(|part| part.as_os_str() == COPIES_DIR)
}

/// 守りを置いた、作業フォルダの `git`。作業フォルダの `.git`（中から書き換えられる）が、企画の `clone` を指して
/// いなければ断る。
pub(crate) fn prepare_of<'a>(worktree: &'a Path, clone: &Path) -> Result<Prepared<'a>, CopyError> {
    let until = Instant::now() + REQUEST_TIMEOUT;
    let prepared = prepare(worktree, until)?;
    let common = |git: &Git<'_>, dir: &Path| {
        let found = git.text(&["rev-parse", "--git-common-dir"])?;
        let found = dir.join(found.trim_end_matches('\n'));
        fs::canonicalize(&found).map_err(failed(&found))
    };
    if common(&prepared.git, worktree)? != common(&fresh_git(clone, "sha1", until), clone)? {
        return Err(CopyError::OtherRepository);
    }
    Ok(prepared)
}

fn head_of(git: &Git<'_>) -> Result<String, CopyError> {
    let commit = git.text(&["rev-parse", "--verify", "HEAD^{commit}"])?;
    Ok(commit.trim().into())
}

/// この Deck の、Codex の写しと控え。
pub struct CodexCopies {
    root: PathBuf,
    results: PathBuf,
    mark: String,
    free: fn(&Path) -> Result<u64, String>,
    clone_limit: Duration,
}

impl CodexCopies {
    /// `data_dir` は、もうあるもの（場所から Deck の印を決める）。
    pub fn new(worktree_root: &Path, data_dir: &Path) -> Self {
        Self {
            root: worktree_root.join(COPIES_DIR),
            results: data_dir.join(RESULTS_DIR),
            mark: owner_mark(data_dir),
            free: free_mib,
            clone_limit: CLONE_LIMIT,
        }
    }

    /// Codex を動かす場所。
    pub fn tree(&self, session: &SessionId) -> Result<PathBuf, CopyError> {
        Ok(self.place(session)?.join("tree"))
    }

    /// 取り込みに要るものを置くフォルダ。中の `base.json` のほかは、取り込む側が置く。
    pub fn record(&self, session: &SessionId) -> Result<PathBuf, CopyError> {
        Ok(self.results.join(plain(session)?))
    }

    /// この Deck の印（`data_dir` の場所から決まる）。
    pub(crate) fn mark(&self) -> &str {
        &self.mark
    }

    fn place(&self, session: &SessionId) -> Result<PathBuf, CopyError> {
        Ok(self.root.join(format!("{}-{}", self.mark, plain(session)?)))
    }

    /// `worktree`（企画の `clone` のもの）の今の `commit` だけの写しを作り、控えを取る。失敗したら、何も残さない。
    pub fn make(
        &self,
        session: &SessionId,
        worktree: &Path,
        clone: &Path,
        commit: &str,
    ) -> Result<Base, CopyError> {
        let (place, record) = (self.place(session)?, self.record(session)?);
        // 控えだけが残っていても作らない。失敗したときに、取り込みの記録を消さないため。
        if is_own_folder(&place)? || is_own_folder(&record)? {
            return Err(CopyError::Exists);
        }
        let source = inspect(worktree, clone, commit)?;
        for dir in [self.root.parent(), self.results.parent()]
            .into_iter()
            .flatten()
        {
            fs::create_dir_all(dir).map_err(failed(dir))?;
        }
        for dir in [&self.root, &self.results] {
            private_dir(dir).map_err(failed(dir))?;
        }
        let need_mib = SPARE_MIB + source.bytes.saturating_mul(2) / (1024 * 1024);
        let free_mib = (self.free)(&self.root)
            .map_err(|why| CopyError::Failed(format!("ディスクの空きを測れない: {why}")))?;
        if free_mib < need_mib {
            return Err(CopyError::NoSpace { free_mib, need_mib });
        }
        let temp = self.temp(&self.root)?;
        let made = self.fill(&temp, &source, commit).and_then(|base| {
            private_dir(&record).map_err(failed(&record))?;
            let saved = Saved {
                version: BASE_VERSION,
                base: &base,
            };
            let text =
                serde_json::to_vec(&saved).map_err(|error| CopyError::Failed(error.to_string()))?;
            let path = record.join(BASE_FILE);
            write_private(&path, &text).map_err(failed(&path))?;
            fs::rename(&temp, &place).map_err(failed(&place))?;
            Ok(base)
        });
        if made.is_err() {
            for left in [&temp, &record] {
                if let Err(error) = wipe(left) {
                    eprintln!("deck-service: {} を消せない: {error}", left.display());
                }
            }
        }
        made
    }

    /// `dir` の中の、本人だけが使える、仮の名前の空のフォルダ。
    fn temp(&self, dir: &Path) -> Result<PathBuf, CopyError> {
        tempfile::Builder::new()
            .prefix(&self.temp_prefix())
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(dir)
            .map(tempfile::TempDir::keep)
            .map_err(failed(dir))
    }

    fn temp_prefix(&self) -> String {
        format!("{TEMP_PREFIX}{}-", self.mark)
    }

    fn fill(&self, temp: &Path, source: &Source, commit: &str) -> Result<Base, CopyError> {
        let tree = temp.join("tree");
        private_dir(&tree).map_err(failed(&tree))?;
        let mut git = fresh_git(temp, &source.format, Instant::now() + self.clone_limit);
        git.add_config("protocol.file.allow=always".into());
        // 下で設定を書き直すと、ほかの形の印が消える。
        git.add_config("init.defaultRefFormat=files".into());
        // `file://` でないと `--depth` が効かず、ほかの枝と stash も入る。
        git.text(&[
            "clone",
            "--quiet",
            "--depth=1",
            "--single-branch",
            "--no-tags",
            "--template=",
            UPLOAD_PACK,
            "--",
            &source.url,
            "tree",
        ])?;
        let git = fresh_git(&tree, &source.format, Instant::now() + REQUEST_TIMEOUT);
        // 見せてから今までに、作業フォルダが進んだかもしれない。
        if head_of(&git)? != commit {
            return Err(CopyError::Moved);
        }
        strip(&git, &tree.join(".git"), source, commit)?;

        let mut ignores: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        let mut held = 0;
        let files = walk(&tree, &Limits::default(), None, &mut |path, chunk| {
            if path.rsplit('/').next() == Some(".gitignore") {
                held += chunk.len();
                if held > MAX_IGNORES {
                    return Err(io::Error::other(".gitignore が大きすぎる"));
                }
                ignores
                    .entry(path.into())
                    .or_default()
                    .extend_from_slice(chunk);
            }
            Ok(())
        })?;
        let expected = |found: &Found| matches!(found.kind, Kind::File { .. } | Kind::Link { .. });
        if files.len() != source.files || !files.iter().all(expected) {
            return Err(CopyError::Failed("写しの中身が commit と合わない".into()));
        }
        Ok(Base {
            commit: commit.into(),
            files,
            ignores: ignores
                .into_iter()
                .map(|(path, text)| Ignore { path, text })
                .collect(),
        })
    }

    /// 前に取った控えを読む。
    pub fn base(&self, session: &SessionId) -> Result<Base, CopyError> {
        let path = self.record(session)?.join(BASE_FILE);
        let text = fs::read(&path).map_err(failed(&path))?;
        known_version(&text)?;
        serde_json::from_slice(&text)
            .map(|saved: Saved<Base>| saved.base)
            .map_err(|error| CopyError::Failed(format!("{}: {error}", path.display())))
    }

    /// この Deck の写しと控えで、残っているもの。
    pub fn leftovers(&self) -> Result<Leftovers, CopyError> {
        let mut left = Leftovers::default();
        let (own, temp) = (format!("{}-", self.mark), self.temp_prefix());
        for (name, path) in folders_in(&self.root)? {
            if name.starts_with(&temp) {
                left.unfinished.push(path);
            } else if let Some(id) = name.strip_prefix(&own).filter(|id| is_plain_id(id)) {
                left.copies.push(SessionId(id.into()));
            }
        }
        for (name, path) in folders_in(&self.results)? {
            if name.starts_with(&temp) {
                left.unfinished.push(path);
            } else if is_plain_id(&name) {
                left.records.push(SessionId(name));
            }
        }
        Ok(left)
    }

    /// 写しと、控えのフォルダ（中の取り込みの記録ごと）を消す。なければ何もしない。知らない形の控えがあれば、
    /// どちらにも触らない。Codex が残っていないと確かめてから呼ぶ。
    pub fn remove(&self, session: &SessionId) -> Result<(), CopyError> {
        let (place, record) = (self.place(session)?, self.record(session)?);
        let mut old = Vec::new();
        for (dir, folder) in [(&self.root, place), (&self.results, record)] {
            if is_own_folder(dir)? && is_own_folder(&folder)? {
                old.push((dir, folder));
            }
        }
        let base = self.record(session)?.join(BASE_FILE);
        match fs::read(&base) {
            Ok(text) => known_version(&text)?,
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(failed(&base)(error)),
        }
        let mut temps = Vec::new();
        for (dir, folder) in old {
            let temp = self.temp(dir)?;
            fs::rename(&folder, temp.join("old")).map_err(failed(&folder))?;
            temps.push(temp);
        }
        wipe_all(&temps)
    }

    /// 写しの中の、控えの `.gitignore` で無視されるもの（`target/` など）を消し、消した数を返す。フォルダは1つと
    /// 数える。件数や時間の上限に当たったら、そこまでに見つけたものだけを消す。Codex が残っていないと確かめてから
    /// 呼ぶ。
    pub fn prune_ignored(&self, session: &SessionId) -> Result<u64, CopyError> {
        self.prune_within(session, &Limits::default())
    }

    fn prune_within(&self, session: &SessionId, limits: &Limits) -> Result<u64, CopyError> {
        let tree = self.tree(session)?;
        let rules = self.base(session)?.ignore_rules()?;
        let IgnoredIn { found, stopped } = ignored_in(&tree, limits, &rules)?;
        if let Some(why) = stopped {
            eprintln!("deck-service: {session} の写しは、{why}。見つけた分だけを消す");
        }
        let mut removed = 0;
        for (path, folder) in found {
            let path = tree.join(path);
            let done = match folder {
                true => wipe(&path),
                // リンクは、指す先ではなくリンクを消す。
                false => fs::remove_file(&path),
            };
            done.map_err(failed(&path))?;
            removed += 1;
        }
        Ok(removed)
    }

    /// 前に途中で落ちた、作りかけと消しかけを消す。
    pub fn remove_unfinished(&self) -> Result<(), CopyError> {
        wipe_all(&self.leftovers()?.unfinished)
    }
}

/// 1つが消せなくても、残りは消す。
fn wipe_all(folders: &[PathBuf]) -> Result<(), CopyError> {
    let wiped: Vec<_> = folders
        .iter()
        .map(|folder| wipe(folder).map_err(failed(folder)))
        .collect();
    wiped.into_iter().collect()
}

/// 控えが、知らない形でないか。壊れていて番号を読めないものは、ここでは断らない。
fn known_version(text: &[u8]) -> Result<(), CopyError> {
    match serde_json::from_slice(text) {
        Ok(Version { version }) if version != BASE_VERSION => {
            Err(CopyError::UnknownVersion(version))
        }
        _ => Ok(()),
    }
}

fn plain(session: &SessionId) -> Result<&str, CopyError> {
    let id = session.0.as_str();
    is_plain_id(id)
        .then_some(id)
        .ok_or_else(|| CopyError::Failed(format!("会話の ID をフォルダの名前に使えない: {id:?}")))
}

/// 写す前に見た、元のリポジトリ。
struct Source {
    /// 作業フォルダの `file://` の URL。本体の clone にすると、その HEAD（たいていは既定の枝）が写る。
    url: String,
    format: String,
    /// commit のファイルの数と、大きさの合計。
    files: usize,
    bytes: u64,
}

/// 初版で扱わない企画を、写しを作る前に断る。見るのは、作業フォルダではなく commit の中身。
fn inspect(worktree: &Path, clone: &Path, commit: &str) -> Result<Source, CopyError> {
    if !is_sha(commit) {
        return Err(CopyError::Failed("commit の番号の形ではない".into()));
    }
    let Prepared { git, .. } = prepare_of(worktree, clone)?;
    // 名前が UTF-8 とは限らないので、`git` の正規表現では探さない。
    let settings = git.run(&["config", "-z", "--name-only", "--list"])?;
    if settings.cut || !settings.ok() {
        return Err(ReadError::git(format!("git config: {}", settings.stderr.trim())).into());
    }
    if settings.stdout.split(|b| *b == 0).any(is_partial) {
        return Err(Refusal::PartialClone.into());
    }
    let listed = git.run(&["ls-tree", "-r", "-l", "-z", "--full-tree", commit])?;
    if listed.cut {
        return Err(Refusal::ListCut.into());
    }
    if !listed.ok() {
        return Err(ReadError::git(format!("git ls-tree: {}", listed.stderr.trim())).into());
    }
    let limits = Limits::default();
    let (mut files, mut bytes) = (0, 0_u64);
    let mut attributes = Vec::new();
    let mut names = Names::new();
    for entry in listed.stdout.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let odd = || ReadError::git("git ls-tree の出力を読み解けない");
        let tab = entry.iter().position(|b| *b == b'\t').ok_or_else(odd)?;
        let path = std::str::from_utf8(&entry[tab + 1..])
            .map_err(|_| Refusal::NotUtf8(String::from_utf8_lossy(&entry[tab + 1..]).into()))?;
        let fields = String::from_utf8_lossy(&entry[..tab]);
        let fields: Vec<&str> = fields.split_whitespace().collect();
        let &[_, kind, object, size] = fields.as_slice() else {
            return Err(odd().into());
        };
        refuse_names(path, &mut names, &limits)?;
        if kind != "blob" {
            return Err(Refusal::Submodule(path.into()).into());
        }
        if path.rsplit('/').next() == Some(".gitattributes") {
            attributes.push((path.to_string(), object.to_string()));
        }
        files += 1;
        bytes = bytes.saturating_add(size.parse().map_err(|_| odd())?);
    }
    if files > limits.entries {
        return Err(NotSeen::TooMany.into());
    }
    if bytes > limits.bytes {
        return Err(NotSeen::TooBig.into());
    }
    for (path, object) in attributes {
        let text = git.run(&["cat-file", "blob", &object])?;
        if !text.ok() {
            return Err(ReadError::git(format!("git cat-file: {}", text.stderr.trim())).into());
        }
        if !named_filters(&text.stdout).is_empty() {
            return Err(Refusal::Filter(path).into());
        }
    }
    let place = fs::canonicalize(worktree).map_err(failed(worktree))?;
    let place = place
        .to_str()
        .ok_or_else(|| CopyError::Failed("作業フォルダの場所が UTF-8 でない".into()))?;
    let format = git.text(&["rev-parse", "--show-object-format"])?;
    Ok(Source {
        // git は `file://` の後ろの `%xx` を戻して読む。
        url: format!("file://{}", place.replace('%', "%25")),
        format: format.trim().into(),
        files,
        bytes,
    })
}

/// 部分 clone の印になる設定の名前か。`git` は、節と鍵を小文字にして出す。
fn is_partial(name: &[u8]) -> bool {
    name == b"extensions.partialclone"
        || name.starts_with(b"remote.")
            && (name.ends_with(b".promisor") || name.ends_with(b".partialclonefilter"))
}

/// 写す commit の道のりの、段の上限。
const MAX_NAMES_IN_PATH: usize = 200;

/// 見た名前：（親の番号、小文字にした名前）→（番号、元の名前）。深い道のりが続いても量が膨らまないように、
/// 道のりの全部は持たない。
type Names = HashMap<(usize, String), (usize, String)>;

/// 置いてはいけない名前と、大文字小文字だけが違う名前を、途中のフォルダでも断る。
fn refuse_names(path: &str, names: &mut Names, limits: &Limits) -> Result<(), CopyError> {
    if path.len() > MAX_PATH_BYTES {
        return Err(NotSeen::TooDeep.into());
    }
    // 深い所の `.gitignore` は、無視の決まりを置く仮のフォルダを、標準の消し方で消せなくする。
    if path.split('/').count() > MAX_NAMES_IN_PATH {
        return Err(NotSeen::TooDeep.into());
    }
    let (mut parent, mut start) = (0, 0);
    for name in path.split('/') {
        let whole = &path[..start + name.len()];
        let folded = name.to_lowercase();
        if FORBIDDEN_NAMES.contains(&folded.as_str()) {
            return Err(Refusal::CodexFiles(whole.into()).into());
        }
        if folded == ".gitmodules" {
            return Err(Refusal::Submodule(whole.into()).into());
        }
        let next = names.len() + 1;
        let (number, known) = names
            .entry((parent, folded))
            .or_insert_with(|| (next, name.into()));
        if known != name {
            let known = format!("{}{known}", &path[..start]);
            return Err(Refusal::SameButCase(known, whole.into()).into());
        }
        if *number > limits.entries {
            return Err(NotSeen::TooMany.into());
        }
        parent = *number;
        start += name.len() + 1;
    }
    Ok(())
}

/// 元の clone につながるもの（`remote`、記録）とフックを消し、設定を決めた中身だけにする。
fn strip(git: &Git<'_>, git_dir: &Path, source: &Source, commit: &str) -> Result<(), CopyError> {
    let shallow = fs::read_to_string(git_dir.join("shallow")).unwrap_or_default();
    if shallow.trim() != commit {
        return Err(CopyError::Failed("浅い clone にならなかった".into()));
    }
    // 作業フォルダが枝の上になければ、空。
    let branch = git.run(&["symbolic-ref", "--quiet", "HEAD"])?;
    let branch = String::from_utf8_lossy(&branch.stdout).trim().to_string();
    let list = ["for-each-ref", "--format=%(refname)"];
    for name in git.text(&list)?.lines().filter(|name| *name != branch) {
        git.text(&["update-ref", "--no-deref", "-d", name])?;
    }
    for name in ["logs", "hooks"] {
        let path = git_dir.join(name);
        match fs::remove_dir_all(&path) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                return Err(failed(&path)(error));
            }
            _ => {}
        }
    }
    let (version, extra) = match source.format.as_str() {
        "sha1" => (0, String::new()),
        other => (1, format!("[extensions]\n\tobjectformat = {other}\n")),
    };
    let config = format!(
        "[core]\n\trepositoryformatversion = {version}\n\tfilemode = true\n\tbare = false\n{extra}"
    );
    let path = git_dir.join("config");
    fs::write(&path, config).map_err(failed(&path))?;
    // 書き直した設定で読め、ほかの枝が残っていないか。
    if head_of(git)? != commit || git.text(&list)?.trim() != branch {
        return Err(CopyError::Failed("写しの git を整えられない".into()));
    }
    Ok(())
}

/// 控えと、Issue の作業フォルダ（企画の `clone` のもの）を比べる。中身を比べるのは、控えにある（追跡している）
/// ファイルだけ。
pub fn compare(worktree: &Path, clone: &Path, base: &Base) -> Result<Differences, CopyError> {
    compare_then(worktree, clone, base, || {})
}

/// `read` は、ファイルを読み終えた時に呼ぶ（試験が、その間の書き換えをまねる）。
fn compare_then(
    worktree: &Path,
    clone: &Path,
    base: &Base,
    read: impl FnOnce(),
) -> Result<Differences, CopyError> {
    let Prepared { git, root } = prepare_at(worktree, clone, base)?;
    let mut uncommitted = changed(&git)?;
    let (mut from_start, mut unsure) = (Vec::new(), Vec::new());
    let mut reader = Reader::new(root, &Limits::default());
    for Found { path, kind } in &base.files {
        if reader.at(path, &mut |_, _| Ok(()))?.as_ref() == Some(kind) {
            continue;
        }
        // 属性を読ませない `git status` は、できたばかりの作業フォルダで、改行を変換して取り出したファイルを
        // 「変えた」と言う。改行だけの違いは、始めからの違いとして扱う。
        if uncommitted.contains(path) {
            let mut lf = LfHash::default();
            reader.at(path, &mut |_, chunk| {
                lf.update(chunk);
                Ok(())
            })?;
            let folded = lf.folded;
            if !folded || !matches!(kind, Kind::File { sha256, .. } if *sha256 == lf.finish()) {
                unsure.push(path);
                continue;
            }
            uncommitted.remove(path);
        }
        from_start.push(path.clone());
    }
    read();
    // ほかの変換（`ident`・`working-tree-encoding`）は、commit の属性を読ませた `git status` に聞く。フィルターを
    // 指す属性は、写しを作る前に断っている。上で読んでいる間に足されたフィルターも空にし、締め切りも数え直すため、
    // 用意からやり直す。
    if !unsure.is_empty() {
        let Prepared { mut git, .. } = prepare_at(worktree, clone, base)?;
        git.read_attributes_of(&base.commit);
        let changed = changed(&git)?;
        for path in unsure.into_iter().filter(|path| !changed.contains(*path)) {
            uncommitted.remove(path);
            from_start.push(path.clone());
        }
        from_start.sort();
    }
    Ok(Differences {
        uncommitted: uncommitted.into_iter().collect(),
        from_start,
    })
}

/// [`prepare_of`] に、作業フォルダが控えの commit のままかの確かめを足したもの。
fn prepare_at<'a>(
    worktree: &'a Path,
    clone: &Path,
    base: &Base,
) -> Result<Prepared<'a>, CopyError> {
    let prepared = prepare_of(worktree, clone)?;
    if head_of(&prepared.git)? != base.commit {
        return Err(CopyError::Moved);
    }
    Ok(prepared)
}

/// `git status` が挙げる道のり。
fn changed(git: &Git<'_>) -> Result<BTreeSet<String>, CopyError> {
    let status = git.run(STATUS)?;
    if status.cut {
        return Err(Refusal::ListCut.into());
    }
    if !status.ok() {
        return Err(ReadError::git(format!("git status: {}", status.stderr.trim())).into());
    }
    // 1件は、状態の2文字、空白、道のり。
    Ok(status
        .stdout
        .split(|byte| *byte == 0)
        .filter_map(|entry| Some(String::from_utf8_lossy(entry.get(3..)?).into_owned()))
        .collect())
}

/// CRLF を LF に直した中身のハッシュ。
#[derive(Default)]
struct LfHash {
    hasher: Sha256,
    /// 前の中身が CR で終わり、まだ数えていない。
    cr: bool,
    /// 直した所がある。
    folded: bool,
}

impl LfHash {
    fn update(&mut self, chunk: &[u8]) {
        for line in chunk.split_inclusive(|byte| *byte == b'\n') {
            if std::mem::take(&mut self.cr) {
                match line {
                    b"\n" => self.folded = true,
                    _ => self.hasher.update(b"\r"),
                }
            }
            if let Some(body) = line.strip_suffix(b"\r\n") {
                self.folded = true;
                self.hasher.update(body);
                self.hasher.update(b"\n");
            } else if let Some(body) = line.strip_suffix(b"\r") {
                self.hasher.update(body);
                self.cr = true;
            } else {
                self.hasher.update(line);
            }
        }
    }

    fn finish(mut self) -> String {
        if self.cr {
            self.hasher.update(b"\r");
        }
        hex(&self.hasher.finalize())
    }
}

/// `dir` の直下の、リンクでないフォルダの名前と場所。`dir` がなければ空。
fn folders_in(dir: &Path) -> Result<Vec<(String, PathBuf)>, CopyError> {
    if !is_own_folder(dir)? {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).map_err(failed(dir))? {
        let entry = entry.map_err(failed(dir))?;
        let is_dir = entry.file_type().map_err(failed(dir))?.is_dir();
        if let (true, Ok(name)) = (is_dir, entry.file_name().into_string()) {
            out.push((name, entry.path()));
        }
    }
    out.sort();
    Ok(out)
}

/// リンクでないフォルダか。なければ偽。リンクやファイルなら、触らずに断る。
fn is_own_folder(path: &Path) -> Result<bool, CopyError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(failed(path)(io::Error::other("フォルダではない"))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(failed(path)(error)),
    }
}

/// フォルダを消す。止めた git の子がまだ少し書いていることもあるので、何回か試す。
fn wipe(path: &Path) -> io::Result<()> {
    let mut tries = 1;
    loop {
        match remove_tree(path) {
            Err(_) if tries < WIPE_TRIES => {
                tries += 1;
                thread::sleep(Duration::from_millis(200));
            }
            done => return done,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
