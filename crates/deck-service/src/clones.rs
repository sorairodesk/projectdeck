//! 画面から足した企画の、手元の clone（#419）。Deck が作り、新しくし、途中のものを片付ける。
//!
//! - 置き場所は `<worktree_root>/.clones/<owner（小文字）>/<リポジトリ名>` に決め打ち。パスは画面から受け取らない。
//!   GitHub の owner は `.` で始まらないので、作業フォルダ（`<worktree_root>/<owner>/…`）とぶつからない。
//! - `.clones/.tmp-<持ち主>-<乱数>` の中で作り、できあがってから名前を変える。**その名前のフォルダがあることが、用意できた
//!   印**で、ほかには残さない。失敗と途中は覚えるだけなので、起動し直すと [`Clones::begin`] が1回ずつやり直す。
//! - 作りかけの名前に、作った Deck の印（データのフォルダの場所から決める）を入れ、片付けるのは自分の分だけにする。
//!   `worktree_root` が同じ Deck がもう1つあっても（本番と試しの Deck など）、相手の作りかけを消さない。
//! - 1度に1つずつ作る。[`Clones::begin`] を呼ぶまでは、何も作らず、消さず、新しくもしない（`--standby` の間は
//!   呼ばない。前の版がまだ作っているかもしれないため）。
//! - どの企画の分を作るかは [`targets`] が決める。外した企画と、設定のファイルに負けた企画は入らない。
//! - 認証は `gh` に任せる。clone の設定に `gh` の helper を書くので、あとの fetch と push も同じログインで動く。

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::Duration;

use deck_api::{RepoRef, is_plain_id};
use deck_sources::{
    CommandOutput, CommandRunner, GH_CONFIG_DIR, GhAccounts, ProjectConfig, SourceError,
    SystemRunner, stopping_commands,
};
use sha2::{Digest as _, Sha256};

use crate::devices::placement::MIN_FREE_DISK_MIB;
use crate::project_registry::Saved;
use crate::redact::redacted;
use crate::{WorkdirError, WorkdirFailure};

/// clone の置き場所（`worktree_root` の中）。
const CLONES_DIR: &str = ".clones";
/// 作りかけの置き場所の頭。あとに、作った Deck の印（[`owner_mark`]）と乱数が続く。
const TEMP_PREFIX: &str = ".tmp-";

/// clone を待つ時間。
const CLONE_LIMIT: Duration = Duration::from_secs(30 * 60);
/// 新しくする fetch を待つ時間。利用者は待っていないので、作業を始めるときの fetch より長い。
const FETCH_LIMIT: Duration = Duration::from_secs(5 * 60);
/// `git worktree add` を待つ時間。作業を始めるときの上限（`workspace.rs` の `GIT_TIMEOUT`）と同じにする。
const WORKTREE_LIMIT: Duration = Duration::from_secs(20);
/// ほかの git と `gh` を待つ時間。
const SHORT_LIMIT: Duration = Duration::from_secs(60);

/// `gh` のログインを使う helper を、新しい clone の設定に書く。空の値は、利用者の設定にある helper を外す。
const NO_HELPER: &str = "credential.https://github.com.helper=";
const GH_HELPER: &str = "credential.https://github.com.helper=!gh auth git-credential";

/// どの git にも付ける。clone の設定とフックは、作業のセッションが入れた道具（lefthook など）が書き足すことがある。
/// サービスから動かさない（`gh` のアカウントを渡しているのと、フックの作ったファイルで更新が止まるため）。LFS に
/// 要る `filter.*` は止めない。
const QUIET_GIT: [&str; 4] = [
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
];

/// 失敗の文に入れる、コマンドの出力の長さ。
const REASON_CHARS: usize = 300;

/// 用意する clone 1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CloneTarget {
    pub(crate) repo: RepoRef,
    /// 起点の枝。`None` は、GitHub の既定のブランチに従う。
    pub(crate) base: Option<String>,
}

/// clone の様子。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CloneState {
    Missing,
    Queued,
    Cloning,
    Ready,
    Failed(String),
}

/// Deck が clone を持つ企画の分。外していなくて、設定のファイルに負けていなくて、`clone` の印があり、設定の
/// ファイルの `repos`（`configured`）にパスのないものだけ。
pub(crate) fn targets(
    saved: &Saved,
    config: &[ProjectConfig],
    configured: &BTreeMap<String, PathBuf>,
) -> Vec<CloneTarget> {
    let mut found = Vec::new();
    for entry in saved.resolve(config).active {
        if !entry.clone {
            continue;
        }
        found.extend(
            entry
                .repos()
                .filter(|repo| {
                    let name = key(repo);
                    !configured.keys().any(|own| own.eq_ignore_ascii_case(&name))
                })
                .map(|repo| CloneTarget {
                    repo,
                    base: entry.base.clone(),
                }),
        );
    }
    found
}

/// 作業フォルダ `folder` で今の枝から作る PR の向き先を `base` にする。`gh pr create` は、`--base` がなければこの値を
/// 使う（知らない版の `gh` は無視する）。もう決めてあれば変えない。`origin` に `base` がなければ（始めた
/// あとで消えたなど）、決めない。書けなくても作業は始められる。
pub(crate) fn aim_prs(folder: &Path, base: &str) {
    let git = |args: &[&str]| -> Result<String, String> {
        let mut full = vec!["-C", text(folder)?];
        full.extend_from_slice(args);
        let output = SystemRunner {
            timeout: SHORT_LIMIT,
            stop_running: false,
        }
        .run("git", &full)
        .map_err(|error| error.to_string())?;
        match output.code {
            Some(0) => Ok(output.stdout.trim().to_string()),
            _ => Err(output.stderr.trim().to_string()),
        }
    };
    let remote = format!("refs/remotes/origin/{base}");
    if git(&["show-ref", "--verify", "-q", &remote]).is_err() {
        eprintln!(
            "deck-service: origin に枝 {base} がないので、{} の PR の向き先を決めない",
            folder.display()
        );
        return;
    }
    // 枝の上にいなければ（detached HEAD）、決めようがない。`--short` は、同じ名前のタグがあると違う形を返す。
    let head = git(&["symbolic-ref", "-q", "HEAD"]);
    let Some(branch) = head
        .as_ref()
        .ok()
        .and_then(|h| h.strip_prefix("refs/heads/"))
    else {
        return;
    };
    let key = format!("branch.{branch}.gh-merge-base");
    if git(&["config", "--get", &key]).is_err()
        && let Err(why) = git(&["config", &key, base])
    {
        eprintln!(
            "deck-service: {} の PR の向き先を決められない: {why}",
            folder.display()
        );
    }
}

/// `owner/name`。GitHub は大文字と小文字を区別しない。
fn key(repo: &RepoRef) -> String {
    format!("{}/{}", repo.owner, repo.name).to_ascii_lowercase()
}

/// データのフォルダの場所から決める、同じ PC の中での Deck の印。起動し直しても変わらず、別の場所に写した Deck とは
/// 違う。データのフォルダを動かすと変わり、動かす前の作りかけは残る（手で消す）。フォルダができてから呼ぶ。
pub(crate) fn owner_mark(data_dir: &Path) -> String {
    let place = fs::canonicalize(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
    let digest = Sha256::digest(place.as_os_str().as_encoded_bytes());
    digest[..6].iter().map(|b| format!("{b:02x}")).collect()
}

/// 外とのやり取り。試験は差し替える。
trait Host: Send + Sync {
    /// `stop` なら、サービスを止めるときに途中でも打ち切る。
    fn run(
        &self,
        program: &str,
        args: &[&str],
        env: &[(&str, &OsStr)],
        limit: Duration,
        stop: bool,
    ) -> Result<CommandOutput, SourceError>;

    /// `path` のあるディスクの空き（MiB）。
    fn free_mib(&self, path: &Path) -> Result<u64, String>;

    /// サービスを止めている途中か。
    fn stopping(&self) -> bool;
}

/// `path` のあるディスクの空き（MiB）。
pub(crate) fn free_mib(path: &Path) -> Result<u64, String> {
    let stat = rustix::fs::statvfs(path).map_err(|error| error.to_string())?;
    Ok(stat.f_bavail.saturating_mul(stat.f_frsize) / (1024 * 1024))
}

struct ThisPc;

impl Host for ThisPc {
    fn run(
        &self,
        program: &str,
        args: &[&str],
        env: &[(&str, &OsStr)],
        limit: Duration,
        stop: bool,
    ) -> Result<CommandOutput, SourceError> {
        SystemRunner {
            timeout: limit,
            stop_running: stop,
        }
        .run_env(program, args, env)
    }

    fn free_mib(&self, path: &Path) -> Result<u64, String> {
        free_mib(path)
    }

    fn stopping(&self) -> bool {
        stopping_commands()
    }
}

/// まだ用意できていないものの様子。
enum Progress {
    Queued,
    Cloning,
    Failed(WorkdirError),
}

#[derive(Default)]
struct State {
    /// [`Clones::begin`] を呼んだか。
    begun: bool,
    /// 前に落ちたときの作りかけを、まだ片付けていないか。
    sweep: bool,
    /// 作るスレッドがいるか。
    working: bool,
    queue: VecDeque<CloneTarget>,
    progress: HashMap<String, Progress>,
    /// できあがったもの。[`Clones::take_made`] で取り出すまで残す。
    made: Vec<RepoRef>,
}

/// Deck が作る clone の全部。
pub(crate) struct Clones {
    worktree_root: PathBuf,
    /// この Deck の作りかけの頭（[`TEMP_PREFIX`] と印）。
    temp_prefix: String,
    accounts: GhAccounts,
    host: Box<dyn Host>,
    state: Mutex<State>,
    /// 新しくしている間だけ持つ。
    refreshing: Mutex<()>,
}

impl Clones {
    /// `data_dir` は、この Deck のデータのフォルダ。1つを同時に使う Deck は1つなので（`service_lock.rs`）、
    /// 作りかけの持ち主を見分けるのに使う。
    pub(crate) fn new(worktree_root: PathBuf, data_dir: &Path, accounts: GhAccounts) -> Arc<Self> {
        Self::with_host(worktree_root, data_dir, accounts, Box::new(ThisPc))
    }

    fn with_host(
        worktree_root: PathBuf,
        data_dir: &Path,
        accounts: GhAccounts,
        host: Box<dyn Host>,
    ) -> Arc<Self> {
        Arc::new(Self {
            temp_prefix: format!("{TEMP_PREFIX}{}-", owner_mark(data_dir)),
            worktree_root,
            accounts,
            host,
            state: Mutex::default(),
            refreshing: Mutex::default(),
        })
    }

    /// `repo` の clone の場所。まだないこともある。名前をフォルダ名にできなければ `Err`。
    pub(crate) fn path(&self, repo: &RepoRef) -> Result<PathBuf, String> {
        if !is_plain_id(&repo.owner) || !is_plain_id(&repo.name) {
            return Err(format!(
                "リポジトリ {}/{} の名前はフォルダ名にできないので、clone を用意できない",
                repo.owner, repo.name
            ));
        }
        Ok(self
            .root()
            .join(repo.owner.to_ascii_lowercase())
            .join(&repo.name))
    }

    pub(crate) fn state(&self, repo: &RepoRef) -> CloneState {
        match self.path(repo) {
            Ok(path) if path.is_dir() => return CloneState::Ready,
            Ok(_) => {}
            Err(why) => return CloneState::Failed(why),
        }
        match self.lock().progress.get(&key(repo)) {
            None => CloneState::Missing,
            Some(Progress::Queued) => CloneState::Queued,
            Some(Progress::Cloning) => CloneState::Cloning,
            Some(Progress::Failed(why)) => CloneState::Failed(why.to_string()),
        }
    }

    /// 用意に失敗したわけが、待っても直らないものなら、その種類。
    pub(crate) fn failure(&self, repo: &RepoRef) -> Option<WorkdirFailure> {
        match self.lock().progress.get(&key(repo)) {
            Some(Progress::Failed(why)) => why.failure(),
            _ => None,
        }
    }

    /// 普通の起動のときに1回だけ呼ぶ。前に落ちたときの作りかけを消し、`targets` のうちまだないものを作る。
    /// 待たずに返る。
    pub(crate) fn begin(self: &Arc<Self>, targets: Vec<CloneTarget>) {
        {
            let mut state = self.lock();
            if state.begun {
                return;
            }
            state.begun = true;
            state.sweep = true;
        }
        for target in targets {
            self.request(target);
        }
        self.wake(&mut self.lock());
    }

    /// 用意を始めるか、失敗したものをやり直す。用意できているか、待っているか、作っている途中なら、今の様子を
    /// 返すだけ（待っているものの起点の枝は、新しい方にする）。
    pub(crate) fn request(self: &Arc<Self>, target: CloneTarget) -> CloneState {
        let state = self.state(&target.repo);
        if state == CloneState::Ready || self.path(&target.repo).is_err() {
            return state;
        }
        let key = key(&target.repo);
        let mut state = self.lock();
        match state.progress.get(&key) {
            Some(Progress::Cloning) => return CloneState::Cloning,
            Some(Progress::Queued) => {
                if let Some(waiting) = state.queue.iter_mut().find(|t| self::key(&t.repo) == key) {
                    *waiting = target;
                }
            }
            None | Some(Progress::Failed(_)) => {
                state.progress.insert(key, Progress::Queued);
                state.queue.push_back(target);
            }
        }
        self.wake(&mut state);
        CloneState::Queued
    }

    /// 企画を外したときに、まだ始めていない分をやめる。作っている途中のものは、終わりまで作って残す
    /// （企画を戻したときに使う）。
    pub(crate) fn cancel_queued(&self, repo: &RepoRef) {
        let key = key(repo);
        let mut state = self.lock();
        state.queue.retain(|target| self::key(&target.repo) != key);
        if matches!(state.progress.get(&key), Some(Progress::Queued)) {
            state.progress.remove(&key);
        }
    }

    /// 前に呼んだあとにできあがったもの。
    pub(crate) fn take_made(&self) -> Vec<RepoRef> {
        std::mem::take(&mut self.lock().made)
    }

    /// 用意できている `targets` を、`origin` の今の中身まで進める。bot が読むのはこの中身なので、定期的に呼ぶ。
    /// 進められないものは触らず、ログに出す。前の回がまだ終わっていなければ、何もしない。
    pub(crate) fn refresh(self: &Arc<Self>, targets: &[CloneTarget]) {
        {
            let mut state = self.lock();
            if !state.begun {
                return;
            }
            // 前にスレッドを起こせなかった分が残っていれば、ここで始める。
            self.wake(&mut state);
        }
        let _turn = match self.refreshing.try_lock() {
            Ok(turn) => turn,
            Err(TryLockError::Poisoned(turn)) => turn.into_inner(),
            Err(TryLockError::WouldBlock) => return,
        };
        for target in targets {
            if self.state(&target.repo) != CloneState::Ready {
                continue;
            }
            if let Err(why) = self.refresh_one(target) {
                eprintln!(
                    "deck-service: {}/{} の clone を新しくできない: {why}",
                    target.repo.owner, target.repo.name
                );
            }
        }
    }

    /// `repo` の作業フォルダのうち、この clone のものでない Issue の番号。設定のファイルから移したときなどに残り、
    /// その Issue の作業だけが始められない。
    pub(crate) fn foreign_worktrees(&self, repo: &RepoRef) -> Vec<u32> {
        let Ok(clone) = self.path(repo) else {
            return Vec::new();
        };
        let own = fs::canonicalize(clone.join(".git/worktrees")).ok();
        let works = self
            .worktree_root
            .join(repo.owner.to_ascii_lowercase())
            .join(&repo.name);
        let mut numbers: Vec<u32> = fs::read_dir(works)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let number = entry.file_name().to_str()?.strip_prefix("issue-")?.parse();
                let git_dir = worktree_git_dir(&entry.path());
                let ours =
                    own.is_some() && git_dir.as_deref().and_then(Path::parent) == own.as_deref();
                number.ok().filter(|_| !ours)
            })
            .collect();
        numbers.sort_unstable();
        numbers
    }

    fn root(&self) -> PathBuf {
        self.worktree_root.join(CLONES_DIR)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// することがあれば、作るスレッドを起こす。
    fn wake(self: &Arc<Self>, state: &mut State) {
        if !state.begun || state.working || (state.queue.is_empty() && !state.sweep) {
            return;
        }
        let clones = Arc::clone(self);
        match std::thread::Builder::new()
            .name("deck-clones".into())
            .spawn(move || clones.work())
        {
            Ok(_) => state.working = true,
            // 次に頼まれたときか、更新のときに、また起こす。
            Err(error) => eprintln!("deck-service: clone を作るスレッドを起こせない: {error}"),
        }
    }

    /// 頼まれた分を、1つずつ終わりまで作る。
    fn work(&self) {
        loop {
            let mut state = self.lock();
            if std::mem::take(&mut state.sweep) {
                drop(state);
                self.sweep();
                continue;
            }
            let Some(target) = state.queue.pop_front() else {
                state.working = false;
                return;
            };
            let key = key(&target.repo);
            state.progress.insert(key.clone(), Progress::Cloning);
            drop(state);
            let made = catch_unwind(AssertUnwindSafe(|| self.make(&target)))
                .unwrap_or_else(|_| Err("用意の途中で、思わぬ失敗をした".into()));
            let mut state = self.lock();
            match made {
                Ok(()) => {
                    state.made.push(target.repo);
                    state.progress.remove(&key)
                }
                // 打ち切られただけなので、途中のままにする（次の起動でやり直す）。失敗にすると、clone を待つ作業の頼みが
                // 消える。
                Err(_) if self.host.stopping() => return,
                Err(why) => {
                    eprintln!("deck-service: {key} の clone を用意できない: {why}");
                    state.progress.insert(key, Progress::Failed(why))
                }
            };
        }
    }

    /// この Deck が前に落ちたときの作りかけを消す。
    fn sweep(&self) {
        for entry in fs::read_dir(self.root()).into_iter().flatten().flatten() {
            let name = entry.file_name();
            if name
                .to_str()
                .is_some_and(|n| n.starts_with(&self.temp_prefix))
            {
                remove_temp(&entry.path());
            }
        }
    }

    fn make(&self, target: &CloneTarget) -> Result<(), WorkdirError> {
        let place = self.path(&target.repo)?;
        if place.is_dir() {
            return Ok(());
        }
        let root = self.root();
        fs::create_dir_all(&root).map_err(|error| format!("{}: {error}", root.display()))?;
        self.check_space(&target.repo)?;
        let temp = tempfile::Builder::new()
            .prefix(&self.temp_prefix)
            .tempdir_in(&root)
            .map_err(|error| format!("{}: {error}", root.display()))?;
        let made = self.fill(target, temp.path(), &place);
        remove_temp(temp.path());
        made
    }

    /// 空きが、リポジトリの大きさの2倍（履歴と、取り出した中身）と、作業を置くのに残す分に足りるか。
    fn check_space(&self, repo: &RepoRef) -> Result<(), String> {
        let path = format!("repos/{}/{}", repo.owner, repo.name);
        let size = self
            .run(
                repo,
                "gh",
                &["api", &path, "--jq", ".size"],
                SHORT_LIMIT,
                true,
            )
            .map_err(|why| format!("リポジトリの大きさを聞けない: {why}"))?;
        // GitHub が返すのは KiB。
        let size: u64 = size
            .trim()
            .parse()
            .map_err(|_| "リポジトリの大きさを読めない".to_string())?;
        let free = self
            .host
            .free_mib(&self.root())
            .map_err(|why| format!("ディスクの空きを測れない: {why}"))?;
        let need = size.saturating_mul(2) / 1024 + u64::from(MIN_FREE_DISK_MIB);
        if free < need {
            return Err(format!(
                "ディスクの空きが足りない（空き {:.1} GiB、要るのは {:.1} GiB）",
                free as f64 / 1024.0,
                need as f64 / 1024.0
            ));
        }
        Ok(())
    }

    /// `temp` の中に clone し、作業の場所を作れることを確かめてから、`place` に移す。
    fn fill(&self, target: &CloneTarget, temp: &Path, place: &Path) -> Result<(), WorkdirError> {
        let CloneTarget { repo, base } = target;
        let (clone, trial) = (temp.join("clone"), temp.join("trial"));
        let (clone_text, trial_text) = (text(&clone)?, text(&trial)?);
        let url = format!("https://github.com/{}/{}.git", repo.owner, repo.name);
        // 利用者の `clone.defaultRemoteName` に左右されないよう、`origin` と書く。
        let mut args = vec!["clone", "--quiet", "--origin", "origin"];
        if let Some(base) = base {
            args.extend(["--branch", base]);
        }
        args.extend(["-c", NO_HELPER, "-c", GH_HELPER, "--", &url, clone_text]);
        if let Err(why) = self.run(repo, "git", &args, CLONE_LIMIT, true) {
            return Err(match base {
                Some(base) if self.lacks_branch(repo, &url, base) => {
                    WorkdirError::new(why, WorkdirFailure::MissingBase)
                }
                _ => why.into(),
            });
        }
        let list = ["for-each-ref", "--format=%(refname)"];
        if self.git(repo, &clone, &list)?.is_empty() {
            return Err(WorkdirError::new(
                "まだコミットがない。最初のコミットを入れてから、もう一度用意する",
                WorkdirFailure::Worktree,
            ));
        }
        if let Some(base) = base {
            // 同じ名前のタグしかないと、`--branch` はタグを取り出し、手元の枝はできない。
            let made = ["for-each-ref", "--format=%(refname)", "refs/heads/"];
            if self.git(repo, &clone, &made)?.trim() != format!("refs/heads/{base}") {
                return Err(WorkdirError::new(
                    format!("枝 {base} がない"),
                    WorkdirFailure::MissingBase,
                ));
            }
        }
        // clone だけできて、作業の開始が毎回時間切れになるのを、先に見つける。
        let add = [
            "-C", clone_text, "worktree", "add", "--quiet", "--detach", trial_text,
        ];
        self.run(repo, "git", &add, WORKTREE_LIMIT, true)
            .map_err(|why| {
                format!("作業の場所を試しに用意できない（大きすぎると、時間内に終わらない）: {why}")
            })?;
        self.git(repo, &clone, &["worktree", "remove", "--force", trial_text])?;
        let parent = place.parent().ok_or("clone の置き場所の親がない")?;
        fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
        sync(&clone);
        fs::rename(&clone, place).map_err(|error| format!("{}: {error}", place.display()))?;
        Ok(())
    }

    /// clone に失敗したあと、枝 `base` が GitHub にないと確かめられるか。聞けなければ `false`（分からない）。
    fn lacks_branch(&self, repo: &RepoRef, url: &str, base: &str) -> bool {
        let head = format!("refs/heads/{base}");
        let mut args = vec!["-c", NO_HELPER, "-c", GH_HELPER];
        args.extend(["ls-remote", "--heads", "--", url, head.as_str()]);
        self.run(repo, "git", &args, SHORT_LIMIT, true)
            .is_ok_and(|listed| {
                let mut names = listed.lines().filter_map(|line| line.split_once('\t'));
                !names.any(|(_, name)| name.trim() == head)
            })
    }

    fn refresh_one(&self, target: &CloneTarget) -> Result<(), String> {
        let repo = &target.repo;
        let clone = self.path(repo)?;
        // `--prune` がないと、枝 `a` が消えて `a/b` ができたときに、失敗し続ける。
        let fetch = ["-C", text(&clone)?, "fetch", "--quiet", "--prune", "origin"];
        let fetched = self.run(repo, "git", &fetch, FETCH_LIMIT, true);
        let base = match &target.base {
            Some(base) => base.clone(),
            None => {
                // 手元の origin/HEAD は clone したときのままなので、聞き直す。
                if fetched.is_ok() {
                    let ask = [
                        "-C",
                        text(&clone)?,
                        "remote",
                        "set-head",
                        "origin",
                        "--auto",
                    ];
                    self.run(repo, "git", &ask, SHORT_LIMIT, true)?;
                }
                let head = ["symbolic-ref", "refs/remotes/origin/HEAD"];
                let head = self.git(repo, &clone, &head)?;
                let name = head.trim().strip_prefix("refs/remotes/origin/");
                // 名前だけを引数に渡す所があるので、オプションに読める名前は使わない。
                name.filter(|name| !name.is_empty() && !name.starts_with('-'))
                    .ok_or_else(|| format!("既定のブランチの名前 {head:?} は使えない"))?
                    .to_string()
            }
        };
        if !self
            .git(repo, &clone, &["status", "--porcelain"])?
            .is_empty()
        {
            return Err("clone の中に変更があるので、触らない".into());
        }
        let local = format!("refs/heads/{base}");
        let remote = format!("refs/remotes/origin/{base}");
        // 枝の上にいなければ、ここで失敗にして触らない（どの枝にもないコミットを見失わないため）。`--short` は、
        // 同じ名前のタグがあると違う形を返すので使わない。
        let now = self.git(repo, &clone, &["symbolic-ref", "HEAD"])?;
        if now.trim() != local {
            let known = ["rev-parse", "--verify", "--quiet", &local];
            if self.git(repo, &clone, &known).is_ok() {
                self.git(repo, &clone, &["switch", "--quiet", &base])?;
            } else {
                // 前の起点の `a` が手元に残っていると `a/b` は作れず、失敗し続ける。まれなので、手で消してもらう。
                let new = ["switch", "--quiet", "--track", "-c", &base, &remote];
                self.git(repo, &clone, &new)?;
            }
        }
        self.git(repo, &clone, &["merge", "--quiet", "--ff-only", &remote])?;
        // 一部の枝を取れなくても、起点の枝は進める。
        fetched.map(|_| ())
    }

    /// `clone` の中で、すぐ終わる git を動かす。途中で止めると半端な状態が残るので、サービスを止めるときも待つ。
    fn git(&self, repo: &RepoRef, clone: &Path, args: &[&str]) -> Result<String, String> {
        let mut full = vec!["-C", text(clone)?];
        full.extend_from_slice(args);
        self.run(repo, "git", &full, SHORT_LIMIT, false)
    }

    /// `repo` の owner のアカウントで動かし、標準出力を返す。失敗の文は、画面に出せる形にする。
    fn run(
        &self,
        repo: &RepoRef,
        program: &str,
        args: &[&str],
        limit: Duration,
        stop: bool,
    ) -> Result<String, String> {
        let account = self.accounts.config_dir(&repo.owner);
        // 認証を聞かれても、端末にも窓にも出さずに失敗させる。
        let mut env = vec![
            ("GIT_TERMINAL_PROMPT", OsStr::new("0")),
            ("GIT_ASKPASS", OsStr::new("")),
        ];
        env.extend(account.map(|dir| (GH_CONFIG_DIR, dir.as_os_str())));
        let mut full = Vec::new();
        if program == "git" {
            full.extend(QUIET_GIT);
        }
        full.extend_from_slice(args);
        let output = self
            .host
            .run(program, &full, &env, limit, stop)
            .map_err(|error| error.to_string())?;
        if output.code == Some(0) {
            return Ok(output.stdout);
        }
        let mut why = redacted(output.stderr.trim());
        if let Some(dir) = account.and_then(Path::to_str) {
            why = why.replace(dir, "（gh のアカウントのフォルダ）");
        }
        let skipped = why.chars().count().saturating_sub(REASON_CHARS);
        let why: String = why.chars().skip(skipped).collect();
        Err(match output.code {
            _ if !why.is_empty() => why,
            Some(code) => format!("{program} が {code} で終わった"),
            None => format!("{program} が途中で止められた"),
        })
    }
}

fn text(path: &Path) -> Result<&str, String> {
    path.to_str().ok_or_else(|| "パスが UTF-8 でない".into())
}

/// worktree の git のフォルダ（`<clone>/.git/worktrees/<名前>`）。
fn worktree_git_dir(worktree: &Path) -> Option<PathBuf> {
    let link = fs::read_to_string(worktree.join(".git")).ok()?;
    let dir = link.strip_prefix("gitdir:")?.trim();
    fs::canonicalize(worktree.join(dir)).ok()
}

/// 中身をディスクに書き切る。名前を変えたあとに電源が落ちて、欠けた clone が用意できたものに見えないように。
fn sync(dir: &Path) {
    #[cfg(target_os = "linux")]
    if let Err(error) = fs::File::open(dir).and_then(|dir| Ok(rustix::fs::syncfs(dir)?)) {
        eprintln!("deck-service: {} を書き切れない: {error}", dir.display());
    }
    #[cfg(not(target_os = "linux"))]
    let _ = dir;
}

/// 作りかけを消す。時間切れで止めた git の子が、まだ少し書いていることがあるので、何回か試す。残ったら、次の
/// 起動で消す。
fn remove_temp(path: &Path) {
    let mut left = None;
    for _ in 0..5 {
        match fs::remove_dir_all(path) {
            Ok(()) => return,
            Err(error) if error.kind() == ErrorKind::NotFound => return,
            Err(error) => left = Some(error),
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    if let Some(error) = left {
        eprintln!("deck-service: {} を消せない: {error}", path.display());
    }
}

/// crate の中の試験が、`git` と `gh` を呼ばずに、用意の途中や失敗の様子を作る。
#[cfg(test)]
impl Clones {
    pub(crate) fn fail_for_test(&self, repo: &RepoRef, why: WorkdirError) {
        self.lock()
            .progress
            .insert(key(repo), Progress::Failed(why));
    }

    pub(crate) fn cloning_for_test(&self, repo: &RepoRef) {
        self.lock().progress.insert(key(repo), Progress::Cloning);
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod failure_tests {
    use super::*;

    /// `ls-remote` の答えだけを決める。
    struct Listed(Option<&'static str>);

    impl Host for Listed {
        fn run(
            &self,
            _: &str,
            _: &[&str],
            _: &[(&str, &OsStr)],
            _: Duration,
            _: bool,
        ) -> Result<CommandOutput, SourceError> {
            Ok(CommandOutput {
                code: Some(if self.0.is_some() { 0 } else { 128 }),
                stdout: self.0.unwrap_or_default().into(),
                stderr: String::new(),
            })
        }

        fn free_mib(&self, _: &Path) -> Result<u64, String> {
            Ok(u64::MAX)
        }

        fn stopping(&self) -> bool {
            false
        }
    }

    /// 枝がないと決めるのは、GitHub に聞けて、答えになかったときだけ。
    #[test]
    fn a_branch_is_missing_only_when_github_answers_without_it() {
        let repo = RepoRef {
            owner: "o".into(),
            name: "r".into(),
        };
        let lacks = |listed| {
            let dir = tempfile::tempdir().unwrap();
            let host = Box::new(Listed(listed));
            let accounts = GhAccounts::default();
            Clones::with_host(dir.path().into(), dir.path(), accounts, host)
                .lacks_branch(&repo, "url", "next")
        };
        assert!(lacks(Some("")));
        assert!(lacks(Some("abc\trefs/heads/old/next\n")));
        assert!(!lacks(Some("abc\trefs/heads/next\n")));
        assert!(!lacks(None), "つながらないときは分からない");
    }

    /// `gh` はリポジトリの大きさを答え、ディスクには空きがない。
    struct Full;

    impl Host for Full {
        fn run(
            &self,
            _: &str,
            _: &[&str],
            _: &[(&str, &OsStr)],
            _: Duration,
            _: bool,
        ) -> Result<CommandOutput, SourceError> {
            Ok(CommandOutput {
                code: Some(0),
                stdout: "100\n".into(),
                stderr: String::new(),
            })
        }

        fn free_mib(&self, _: &Path) -> Result<u64, String> {
            Ok(0)
        }

        fn stopping(&self) -> bool {
            false
        }
    }

    /// ディスクの空き不足は、待てば直りうるので、失敗の種類を付けない。
    #[test]
    fn a_full_disk_is_a_failure_without_a_kind() {
        let target = CloneTarget {
            repo: RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
            base: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let accounts = GhAccounts::default();
        let clones = Clones::with_host(dir.path().into(), dir.path(), accounts, Box::new(Full));
        let why = clones.make(&target).unwrap_err();
        assert!(
            why.to_string().contains("ディスクの空きが足りない"),
            "{why}"
        );
        assert_eq!(why.failure(), None);
    }
}
