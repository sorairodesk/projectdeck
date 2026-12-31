//! セッションの作業フォルダ。
//!
//! - 作業用：`<worktree_root>/<owner>/<リポジトリ名>/issue-<番号>` に `git worktree add` で作る
//!   （owner は小文字。owner が違う同じ名前のリポジトリでぶつからないように）。同じ Issue のフォルダが
//!   あれば、そのまま使う。前の版の置き場所 `<worktree_root>/<リポジトリ名>/issue-<番号>` に、この clone
//!   の worktree があれば、それも使い、片付けの対象にする。ブランチは `feature/<タイトルの英単語>`
//!   （番号は入れない）。起点は、fetch のあと、設定の merge 先（`bases`）があればそれだけ。origin に
//!   なければ、別のブランチからは始めずに断る（#1610）。origin につながらないときは、手元に取ってある
//!   ものから始める。設定がなければ、origin の既定のブランチ（`git ls-remote --symref origin HEAD` で
//!   聞く）、`origin/develop`、`origin/main` の順に、あるもの。
//!   どれもなければ断る（手元の HEAD は作業中の別のブランチのことがあるので使わない）。Issue に開いた
//!   PR があれば、新しいブランチは作らず、その PR のブランチで作る（別の機械や、Orca などほかの道具で
//!   始めた作業の続き）。
//! - 普通の会話用：`<chat_root>/<紐づけ先>` の空のフォルダ。リポジトリを書き換えない。
//!
//! PR がマージされたか閉じられた作業の worktree は、設定で頼まれていれば
//! [`Workspaces::clean_merged`] で片付ける（外すか、`target/` だけを消す）。ブランチは消さない
//! （コミットは PR の head として GitHub に残っている）。
//!
//! [`Shell::Ssh`] の作業フォルダは、別の端末（開発に使う Mac）に SSH で入って同じ手順で作る。
//! 会話用のフォルダは別の端末には作らない。
//!
//! サービスの PC に新しく作った作業用の worktree には、Deck が作業のために用意したブランチ
//! （`feature/<slug>` か PR のブランチ）を、git のフォルダ（`.git/worktrees/<名前>`）の
//! [`PUSH_BRANCH_FILE`] に書き残す。作業用のセッションを起動・再開するたびに [`push_branch_of`] で読み、
//! 確認なしに push してよいブランチとして渡す（[`deck_agent::LaunchSpec::push_branch`]）。

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use deck_agent::{SshKeys, shell_quote, ssh_args_with};
use deck_api::{
    AgentSession, BindingTarget, PrState, SessionId, SessionRole, SessionState, WorkRef,
    WorkSummary, is_plain_id,
};
use deck_sources::{CommandOutput, CommandRunner, GH_CONFIG_DIR, GhAccounts, SystemRunner};

use crate::service::executor_guard::refuse_guarded;
use crate::{WorkHint, WorkdirError, WorkdirFailure};

pub(crate) mod hooks;
pub(crate) mod preview;
mod slots;

pub use slots::slot_of;

/// `git fetch` を待つ時間。起動の要求はこのあいだ待たされる。
const GIT_TIMEOUT: Duration = Duration::from_secs(20);

/// Deck が作業のために用意したブランチを書き残す、worktree の git のフォルダの中のファイル。git の
/// フォルダは作業フォルダの外（clone の `.git/worktrees/<名前>`）にあり、作業フォルダの `.git` は
/// セッションが確認なしには書けない名前なので、セッションは確認なしには書き換えられない。worktree を
/// 外すと git のフォルダと一緒に消える。
pub const PUSH_BRANCH_FILE: &str = "deck-push-branch";

/// origin への push の送り先を変えうる git の設定（`git config --get-regexp` の正規表現。名前は git が
/// 小文字にそろえて比べる）。`remote.origin.push`・`remote.origin.pushurl`・`url.<base>.pushInsteadOf`
/// はあるだけで、`push.default` は [`REDIRECTING_PUSH_DEFAULTS`] のときだけ、名前を書いた push の行き先を
/// 変える。
const PUSH_CONFIG: &str =
    r"^remote\.origin\.(push|pushurl)$|^url\..*\.pushinsteadof$|^push\.default$";

/// `git push origin <ブランチ>` を、同じ名前ではなくそのブランチの上流（`branch.<名前>.merge`）へ送る
/// `push.default`。上流はセッションが `git branch -u origin/develop` で確認なしに変えられる。
const REDIRECTING_PUSH_DEFAULTS: [&str; 2] = ["upstream", "tracking"];

/// フォルダを作り、`git` を動かす場所。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shell {
    /// サービスの PC。
    Local,
    /// 別の端末。`program`（ふつうは `ssh`）で `destination` に入って動かす。
    Ssh {
        program: PathBuf,
        destination: String,
        keys: SshKeys,
    },
}

impl Shell {
    fn exists(&self, path: &Path) -> Result<bool, String> {
        match self {
            Shell::Local => Ok(path.exists()),
            Shell::Ssh { .. } => {
                let output = self.remote(&format!("test -e {}", quoted_path(path)?))?;
                Ok(output.code == Some(0))
            }
        }
    }

    fn create_dir_all(&self, path: &Path) -> Result<(), String> {
        match self {
            Shell::Local => {
                fs::create_dir_all(path).map_err(|error| format!("{}: {error}", path.display()))
            }
            Shell::Ssh { .. } => {
                let output = self.remote(&format!("mkdir -p {}", quoted_path(path)?))?;
                match output.code {
                    Some(0) => Ok(()),
                    _ => Err(format!("{}: {}", path.display(), output.stderr.trim())),
                }
            }
        }
    }

    /// `repo` で `git` を実行して、stdout を返す。
    fn git(&self, repo: &Path, args: &[&str]) -> Result<String, String> {
        self.git_env(repo, args, &[])
    }

    /// [`Shell::git`] に環境変数を足したもの。`origin` と話す `git`（fetch、ls-remote）に、`gh` の
    /// アカウント（`GH_CONFIG_DIR`）を渡すのに使う（`gh` を認証の helper にしている clone のため）。
    /// 別の端末では渡さない（フォルダはサービスの PC のパス）。
    fn git_env(
        &self,
        repo: &Path,
        args: &[&str],
        env: &[(&str, &OsStr)],
    ) -> Result<String, String> {
        let repo_text = repo.to_str().ok_or("リポジトリのパスが UTF-8 でない")?;
        let output = match self {
            Shell::Local => {
                let mut full = vec!["-C", repo_text];
                full.extend_from_slice(args);
                runner()
                    .run_env("git", &full, env)
                    .map_err(|error| error.to_string())?
            }
            Shell::Ssh { .. } => {
                let mut words = vec!["git".to_string(), "-C".into(), shell_quote(repo_text)];
                words.extend(args.iter().map(|arg| shell_quote(arg)));
                self.remote(&words.join(" "))?
            }
        };
        let CommandOutput {
            code,
            stdout,
            stderr,
        } = output;
        if code == Some(0) {
            Ok(stdout.trim().to_string())
        } else {
            Err(format!("git {}: {}", args.join(" "), stderr.trim()))
        }
    }

    /// `path` の中を作業フォルダ（cwd）にしているプロセスがあるか。サービスの PC では `/proc` を
    /// 読んで確かめる。見えるのはサービスと同じ利用者のプロセスだけで、cwd を読めないプロセス
    /// （ほかの利用者のものなど）は数えない。`/proc` を読めないときと別の端末では、あるとみなす
    /// （片付けない側に倒す）。
    fn in_use(&self, path: &Path) -> bool {
        if *self != Shell::Local {
            return true;
        }
        // worktree_root がシンボリックリンクを含むと、/proc の cwd（実体のパス）と比べられない。
        let Ok(path) = fs::canonicalize(path) else {
            return true;
        };
        let Ok(entries) = fs::read_dir("/proc") else {
            return true;
        };
        entries.flatten().any(|entry| {
            let is_pid = entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.bytes().all(|b| b.is_ascii_digit()));
            // ほかの利用者のプロセスや、読む間に終わったプロセスは読めない。
            is_pid
                && fs::read_link(entry.path().join("cwd")).is_ok_and(|cwd| cwd.starts_with(&path))
        })
    }

    /// 別の端末で、シェルの文字列 `command` を実行する。つながらないときは失敗にする。
    fn remote(&self, command: &str) -> Result<CommandOutput, String> {
        let Shell::Ssh {
            program,
            destination,
            keys,
        } = self
        else {
            return Err("サービスの PC では使わない".into());
        };
        let program = program.to_str().ok_or("ssh のパスが UTF-8 でない")?;
        let args = ssh_args_with(keys, destination, command).map_err(|error| error.to_string())?;
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let output = runner()
            .run(program, &args)
            .map_err(|error| error.to_string())?;
        // ssh は、つながらないときに 255 で終わる。
        if output.code == Some(255) {
            return Err(format!(
                "{destination} に SSH でつながらない: {}",
                output.stderr.trim()
            ));
        }
        Ok(output)
    }
}

fn runner() -> SystemRunner {
    SystemRunner {
        timeout: GIT_TIMEOUT,
        ..Default::default()
    }
}

fn quoted_path(path: &Path) -> Result<String, String> {
    path.to_str()
        .map(shell_quote)
        .ok_or_else(|| "パスが UTF-8 でない".to_string())
}

/// 作業フォルダを用意する。
#[derive(Debug, Clone)]
pub struct Workspaces {
    pub worktree_root: PathBuf,
    /// `owner/name`（大文字と小文字は区別しない）ごとの手元の clone。
    pub repos: BTreeMap<String, PathBuf>,
    pub chat_root: PathBuf,
    /// フォルダを作る場所。`worktree_root` と `repos` は、この場所のパス。
    pub shell: Shell,
    /// GitHub の owner ごとの `gh` のアカウント。`origin` と話す `git` に渡す（サービスの PC だけ）。
    pub gh_accounts: GhAccounts,
    /// `owner/name`（大文字と小文字は区別しない）ごとの、新しいブランチの起点にするブランチ（マージキューの
    /// `base` か、画面から足した企画で選んだ起点の枝）。書いていないリポジトリは origin の既定のブランチから
    /// 始める。
    pub bases: BTreeMap<String, String>,
}

impl Workspaces {
    pub fn resolve(
        &self,
        role: SessionRole,
        target: &BindingTarget,
        hint: WorkHint<'_>,
    ) -> Result<PathBuf, WorkdirError> {
        match (role, target) {
            (SessionRole::Chat, _) if self.shell != Shell::Local => {
                Err("会話用のセッションは別の端末で動かさない".into())
            }
            (SessionRole::Chat, target) => Ok(self.chat(target)?),
            (SessionRole::Work, BindingTarget::Work(work)) => self.work(work, hint),
            (SessionRole::Work, BindingTarget::Project(_) | BindingTarget::Track(_)) => {
                Err("作業用のセッションは Issue に紐づけて始める".into())
            }
            (SessionRole::Coordinator, _) => Err("coordinator の作業フォルダはない".into()),
        }
    }

    fn chat(&self, target: &BindingTarget) -> Result<PathBuf, String> {
        let name = match target {
            BindingTarget::Project(project) => safe_name(&project.0),
            BindingTarget::Track(track) => safe_name(&track.0),
            BindingTarget::Work(work) => safe_name(&format!(
                "{}-{}-{}-{}",
                work.project, work.repo.owner, work.repo.name, work.issue.0
            )),
        };
        let path = self.chat_root.join(name);
        fs::create_dir_all(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        Ok(path)
    }

    /// 作業用の worktree を用意する。片付けと同時に動かないよう [`HANDED_OUT`] の鍵を取り、渡した
    /// フォルダと時刻を残す（セッションが起きて状態に載るまでのあいだ、片付けに外させないため）。
    fn work(&self, work: &WorkRef, hint: WorkHint<'_>) -> Result<PathBuf, WorkdirError> {
        let mut handed_out = handed_out();
        let path = self.prepare_work(work, hint)?;
        self.record_slot(work, &path);
        handed_out.insert(path.clone(), Instant::now());
        Ok(path)
    }

    /// サービスの PC の worktree `path` に、ポートの帯と DB 名を記録し（[`slots`]。記録があれば
    /// 変えない）、コミットのフックの shim を合わせる（[`hooks::sync_commit_shims`]）。鍵のブランチは、今 checkout されているブランチ（detached HEAD なら `HEAD`）。
    /// 書けなくても作業フォルダは使う。[`HANDED_OUT`] の鍵を持って呼ぶので、同時に用意している
    /// ほかの worktree と同じ帯を選ばない。
    fn record_slot(&self, work: &WorkRef, path: &Path) {
        if self.shell != Shell::Local {
            return;
        }
        let branch = self
            .shell
            .git(path, &["symbolic-ref", "--short", "-q", "HEAD"])
            .ok()
            .filter(|branch| !branch.is_empty())
            .unwrap_or_else(|| "HEAD".into());
        let key = slots::slot_key(&work.repo.owner, &work.repo.name, &branch);
        slots::ensure_slot(
            path,
            &key,
            &branch,
            self.repos.values().map(PathBuf::as_path),
        );
        // コミットの前後のフックの shim を、起こす前に今の承認済みの中身に合わせる（セッションの
        // `core.hooksPath` は起こすときの shim のありなしで決まる）。
        if let Err(error) = hooks::sync_commit_shims(path) {
            eprintln!(
                "deck-service: {} のコミットのフックを用意できない: {error}",
                path.display()
            );
        }
    }

    fn prepare_work(&self, work: &WorkRef, hint: WorkHint<'_>) -> Result<PathBuf, WorkdirError> {
        let name = format!("{}/{}", work.repo.owner, work.repo.name);
        let (_, repo) = self
            .repos
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(&name))
            .ok_or_else(|| {
                let message = format!("{name} の手元の clone が設定にない");
                WorkdirError::new(message, WorkdirFailure::Worktree)
            })?;
        if safe_name(&work.repo.name) != work.repo.name {
            return Err(format!("リポジトリ名 {} はフォルダ名にできない", work.repo.name).into());
        }
        if safe_name(&work.repo.owner) != work.repo.owner {
            return Err(format!("owner {} はフォルダ名にできない", work.repo.owner).into());
        }
        let path = self.work_path(work);
        refuse_guarded(hint.guarded, &path)?;
        let shell = &self.shell;
        if shell.exists(&path)? {
            let ours = common_dir(shell, repo)?;
            let foreign = || {
                let message = format!("{} は {name} の worktree ではない", path.display());
                WorkdirError::new(message, WorkdirFailure::Worktree)
            };
            return match common_dir(shell, &path) {
                Ok(found) if found == ours => Ok(path),
                Ok(_) => Err(foreign()),
                // git の管理の印がないフォルダは、何度試しても worktree にならない。ほかの失敗は分からない。
                Err(error) if *shell == Shell::Local && !path.join(".git").exists() => {
                    Err(WorkdirError::new(error, WorkdirFailure::Worktree))
                }
                Err(error) => Err(error.into()),
            };
        }
        // 前の版の置き場所（owner なし）に、この clone の worktree があれば、それを使い続ける。
        // ほかの owner の同じ名前のリポジトリのものなら、触らずに新しい置き場所に作る。
        let legacy = self.legacy_work_path(work);
        if shell.exists(&legacy)?
            && common_dir(shell, &legacy).ok() == Some(common_dir(shell, repo)?)
        {
            refuse_guarded(hint.guarded, &legacy)?;
            return Ok(legacy);
        }
        let gh_dir = self.gh_accounts.config_dir(&work.repo.owner);
        let env: Vec<(&str, &OsStr)> = gh_dir
            .map(|dir| (GH_CONFIG_DIR, dir.as_os_str()))
            .into_iter()
            .collect();
        // 取れなくても、手元にある最新から作る（オフラインでも起動できるように）。
        let fetched = shell.git_env(repo, &["fetch", "--quiet", "origin"], &env);
        if let Err(error) = &fetched {
            eprintln!("deck-service: {name} を fetch できない: {error}");
        }
        let parent = path.parent().ok_or("worktree の親がない")?;
        shell.create_dir_all(parent)?;
        let path_text = path.to_str().ok_or("worktree のパスが UTF-8 でない")?;
        if let Some(number) = hint.pr {
            match pr_branch(shell, repo, number, &env) {
                // `pr_branch` は `check_branch` に通る名前だけを返す。
                Some(branch) => {
                    // 手元に同じ名前のブランチがあれば、まだ push していないコミットごと使う。
                    // ブランチ名は GitHub から来るので、`--end-of-options` のあとに置き、`-` で始まる
                    // 名前を git のオプションとして読ませない。
                    if exists(shell, repo, &format!("refs/heads/{branch}")) {
                        shell
                            .git(
                                repo,
                                &["worktree", "add", "--end-of-options", path_text, &branch],
                            )
                            .map_err(|error| add_failed(shell, repo, &path, &branch, error))?;
                    } else {
                        let remote = format!("origin/{branch}");
                        shell
                            .git(
                                repo,
                                &[
                                    "worktree",
                                    "add",
                                    "--track",
                                    "-b",
                                    &branch,
                                    "--end-of-options",
                                    path_text,
                                    &remote,
                                ],
                            )
                            .map_err(|error| add_failed(shell, repo, &path, &branch, error))?;
                    }
                    let default = default_branch(shell, repo, &env);
                    self.record_push_branch(&name, &path, &branch, default.as_deref());
                    return Ok(path);
                }
                None => eprintln!(
                    "deck-service: {name}#{number} の PR のブランチが origin に見つからない。新しいブランチで始める"
                ),
            }
        }
        // 起点は origin のブランチだけから選ぶ。手元の HEAD（作業中の別のブランチや detached HEAD の
        // ことがある）や、clone したときのままかもしれない origin/HEAD は使わない。
        let configured = self
            .bases
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(&name))
            .map(|(_, base)| base.as_str());
        let listed = list_origin(shell, repo, configured, &env);
        let default_name = listed.as_deref().and_then(default_in);
        let base = match configured {
            Some(base) => configured_base(shell, repo, &name, base, listed.as_deref())?,
            None => default_name
                .iter()
                .map(|branch| format!("origin/{branch}"))
                .chain(["origin/develop".to_string(), "origin/main".to_string()])
                .find(|base| exists(shell, repo, base))
                .ok_or_else(|| {
                    let message = format!(
                        "{name} の新しいブランチの起点が見つからない（origin の既定のブランチ、origin/develop、\
                         origin/main のどれもない）。手元の HEAD からは始めない"
                    );
                    // origin につながって取り込めたときだけ、ないと決める。
                    match listed.is_some() && fetched.is_ok() {
                        true => WorkdirError::new(message, WorkdirFailure::MissingBase),
                        false => message.into(),
                    }
                })?,
        };
        let slug = slug(hint.title.unwrap_or_default());
        let branch = (1..100)
            .map(|n| match n {
                1 => format!("feature/{slug}"),
                n => format!("feature/{slug}-{n}"),
            })
            .find(|branch| {
                !exists(shell, repo, &format!("refs/heads/{branch}"))
                    && !exists(shell, repo, &format!("refs/remotes/origin/{branch}"))
            })
            .ok_or_else(|| {
                let message = format!("feature/{slug} の空いたブランチ名がない");
                WorkdirError::new(message, WorkdirFailure::Worktree)
            })?;
        check_branch(&branch)?;
        shell
            .git(
                repo,
                &[
                    "worktree",
                    "add",
                    "--no-track",
                    "-b",
                    &branch,
                    "--end-of-options",
                    path_text,
                    &base,
                ],
            )
            .map_err(|error| add_failed(shell, repo, &path, &branch, error))?;
        self.record_push_branch(&name, &path, &branch, default_name.as_deref());
        Ok(path)
    }

    /// Deck が作業 `name`（`owner/name`）のために用意したブランチ `branch` を、作業用のセッションが
    /// 確認なしに push してよいブランチとして、worktree `path` の git のフォルダに書き残す
    /// （[`PUSH_BRANCH_FILE`]。起動のたびに [`push_branch_of`] が読む）。設定の merge 先（`bases`）と
    /// origin の既定のブランチ（`default`）、[`deck_agent::is_own_branch_name`] に通らない名前（develop・main
    /// など、`heads/` などで始まるもの）は、開いている PR のブランチ（develop から main への PR など）でも
    /// 書かない。サービスの PC の作業フォルダだけに書く（別の端末で動くセッションには push の規則を
    /// 足さない）。書けなくても作業フォルダは使う（push はいつも確認する）。
    fn record_push_branch(&self, name: &str, path: &Path, branch: &str, default: Option<&str>) {
        if self.shell != Shell::Local {
            return;
        }
        let base = self
            .bases
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, base)| base.as_str());
        let protected = [base, default]
            .into_iter()
            .flatten()
            .any(|protected| protected.eq_ignore_ascii_case(branch));
        if protected || !deck_agent::is_own_branch_name(branch) {
            eprintln!(
                "deck-service: {name} の {branch} は統合ブランチか使えない名前なので、push の許可を記録しない"
            );
            return;
        }
        let Some(git_dir) = deck_agent::git_dir(path) else {
            eprintln!(
                "deck-service: {} の git のフォルダが分からないので、push の許可を記録しない",
                path.display()
            );
            return;
        };
        if let Err(error) = fs::write(git_dir.join(PUSH_BRANCH_FILE), format!("{branch}\n")) {
            eprintln!(
                "deck-service: {} に push の許可を記録できない: {error}",
                git_dir.display()
            );
        }
    }
}

/// サービスの PC の作業フォルダ `cwd` で、作業用のセッションが確認なしに push してよいブランチ。Deck が
/// worktree を用意したときに書き残したもの（[`PUSH_BRANCH_FILE`]）だけを返し、今 checkout されている
/// ブランチからは決めない（セッションが `git checkout -b` で作ったブランチに許可を広げない）。記録が
/// ないとき（この記録を始める前に作った worktree など）は `None`。origin の push の送り先を変える git の
/// 設定（[`PUSH_CONFIG`]）があるとき、設定を読めないときも `None`（push はいつも確認する）。
pub fn push_branch_of(cwd: &Path) -> Option<String> {
    let git_dir = deck_agent::git_dir(cwd)?;
    let text = fs::read_to_string(git_dir.join(PUSH_BRANCH_FILE)).ok()?;
    let branch = text.strip_suffix('\n').unwrap_or(&text);
    if !deck_agent::is_own_branch_name(branch) {
        return None;
    }
    let cwd_text = cwd.to_str()?;
    let output = runner()
        .run(
            "git",
            &["-C", cwd_text, "config", "--get-regexp", PUSH_CONFIG],
        )
        .ok()?;
    // 合うものがなければ 1 で終わる。1行は `<名前> <値>`。
    let redirected = match output.code {
        Some(1) if output.stdout.trim().is_empty() => false,
        Some(0) => output.stdout.lines().any(|line| {
            let (key, value) = line.split_once(' ').unwrap_or((line, ""));
            key != "push.default"
                || REDIRECTING_PUSH_DEFAULTS
                    .iter()
                    .any(|redirecting| value.trim().eq_ignore_ascii_case(redirecting))
        }),
        _ => return None,
    };
    if redirected {
        eprintln!(
            "deck-service: {cwd_text} は git の設定で origin の push の送り先を変えうるので、{branch} の push も確認する"
        );
        return None;
    }
    Some(branch.to_string())
}

impl Workspaces {
    /// 作業用の worktree の置き場所。`<worktree_root>/<owner（小文字）>/<リポジトリ名>/issue-<番号>`。
    fn work_path(&self, work: &WorkRef) -> PathBuf {
        self.worktree_root
            .join(work.repo.owner.to_ascii_lowercase())
            .join(&work.repo.name)
            .join(format!("issue-{}", work.issue.0))
    }

    /// 前の版の置き場所（owner なし）。読むのと片付けるのにだけ使い、新しくは作らない。
    fn legacy_work_path(&self, work: &WorkRef) -> PathBuf {
        self.worktree_root
            .join(&work.repo.name)
            .join(format!("issue-{}", work.issue.0))
    }
}

/// 片付けの1回分の結果。どちらにも入らなかった worktree は、何もしなかったもの。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sweep {
    /// `git worktree remove` で外した worktree（`target/` も一緒に消える）。
    pub removed: Vec<PathBuf>,
    /// 変更などが残るので worktree は残し、`target/`（ビルドの出力）だけを消したもの。
    pub cleared: Vec<PathBuf>,
}

/// 1つの worktree に対してしたこと。
enum Tidied {
    Removed,
    Cleared,
    Nothing,
}

/// 作業用の worktree を渡してから、この時間は片付けに外させない。セッションが起きて状態に載る
/// まで（起こす順番を待つ `queued` の前を含む）のあいだを覆う。
const HANDED_OUT_GRACE: Duration = Duration::from_secs(600);

/// git が無視していて、worktree を外すときに一緒に消えてよいフォルダ（`git status` が出す、最上位からの
/// 道のり）。`target/` はビルドの出力で、作り直せる。`.yomiyasu/` は文章の検査の道具 yomiyasu の記録で、
/// 検査した文の写しと結果だけが入る。ほかの無視するファイルは、残すべきものか分からないので足さない。
const DISPOSABLE: [&str; 2] = ["target/", ".yomiyasu/"];

/// 作業用の worktree を渡した時刻。鍵を兼ねていて、[`Workspaces::work`] と片付けの1件分は
/// 同時に動かない。`runtime` の後に取る。
static HANDED_OUT: Mutex<BTreeMap<PathBuf, Instant>> = Mutex::new(BTreeMap::new());

pub(crate) fn handed_out() -> MutexGuard<'static, BTreeMap<PathBuf, Instant>> {
    HANDED_OUT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// その worktree を使うセッションの様子。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Use {
    /// セッションがないか、すべて終わった（`done`・`failed`）。
    Free,
    /// 続きを送れるセッションがある（`idle`・`interrupted`、観測のない `unknown`）。プロセスは
    /// 止まっているかもしれないが、次の送信で同じフォルダで起き直すので、worktree は外さない。
    Resumable,
    /// 動いているか、利用者を待っているセッションがある。
    Active,
}

impl Workspaces {
    /// PR がマージされたか閉じられた作業の worktree を片付ける。PR の状態は Deck が持っている
    /// `works[].pr.state` だけで判断し、GitHub には問い合わせない（squash merge なので
    /// `git branch --merged` は使えない）。セッションの様子は1件ごとに `sessions` で読み直す。
    ///
    /// 次のどれかに当たる worktree には、何もしない（`target/` も消さない）。
    ///
    /// - そのフォルダで動いているか、利用者を待っているセッションがある
    /// - そのフォルダの中を作業フォルダにしているプロセスがある（idle のセッションの CLI や、
    ///   裏で動いている `cargo` など。サービスの PC でだけ確かめられる）
    /// - 作業用のセッションのために渡してから [`HANDED_OUT_GRACE`] が過ぎていない
    /// - この clone の worktree でない
    /// - `guarded`（前の Codex が残っているかもしれないフォルダ、#90）
    ///
    /// 残りのうち、次のすべてに当たるものは `git worktree remove`（`--force` なし）で外し、
    /// `git worktree prune` する。
    ///
    /// - 続きを送れるセッション（`idle` など）がない
    /// - 変更も、追跡していないファイルもなく、git が無視するファイルは [`DISPOSABLE`] だけ
    ///   （`.env` や `data/` のような、無視しているが残すべきかもしれないファイルがない）
    /// - HEAD が PR の head と同じ（push していないコミットがない）
    ///
    /// そうでないものは worktree を残し、`target/` だけを消す（`cargo clean` に当たる）。
    /// ブランチは消さない（コミットは PR の head として GitHub に残っている）。
    pub fn clean_merged(
        &self,
        works: &[WorkSummary],
        sessions: impl Fn() -> Result<Vec<AgentSession>, String>,
        guarded: impl Fn(&Path) -> bool,
    ) -> Sweep {
        self.sweep(works, sessions, guarded, HANDED_OUT_GRACE)
    }

    fn sweep(
        &self,
        works: &[WorkSummary],
        sessions: impl Fn() -> Result<Vec<AgentSession>, String>,
        guarded: impl Fn(&Path) -> bool,
        grace: Duration,
    ) -> Sweep {
        // 前の回で消し終わらなかった（サービスが止まったなど）退避の残りを先に消す。
        self.empty_trash();
        let mut sweep = Sweep::default();
        'works: for summary in works {
            let Some(pr) = &summary.pr else { continue };
            if !matches!(pr.state, PrState::Merged | PrState::Closed) {
                continue;
            }
            let work = &summary.work;
            // 前の版の置き場所の worktree も片付ける（ほかの clone のものなら `tidy` が触らない）。
            for path in [self.work_path(work), self.legacy_work_path(work)] {
                if !self.shell.exists(&path).unwrap_or(false) {
                    continue;
                }
                let result = {
                    // 鍵を取ってから、セッションとプロセスを確かめる。片付けるあいだは、同じ worktree で
                    // 新しいセッションを始められない。鍵の中では target/ を退避の場所へ移すだけにして、
                    // 重い削除は鍵を外してから行う（起動を長く待たせないため）。
                    let mut handed_out = handed_out();
                    handed_out.retain(|_, at| at.elapsed() < HANDED_OUT_GRACE.max(grace));
                    if handed_out.get(&path).is_some_and(|at| at.elapsed() < grace) {
                        continue;
                    }
                    let sessions = match sessions() {
                        Ok(sessions) => sessions,
                        Err(error) => {
                            eprintln!(
                                "deck-service: worktree の片付けでセッションを読めない: {error}"
                            );
                            break 'works;
                        }
                    };
                    // セッションを読んだ後に見る。Codex は、終わった記録になる前に守りに入る。
                    let used = usage(&sessions, &path);
                    if used == Use::Active || guarded(&path) {
                        continue;
                    }
                    // PR が終わった作業の dev server（[`preview`]）は止める。動いたままだと、その
                    // プロセスが作業フォルダを使っているので外せない。
                    if self.shell == Shell::Local {
                        preview::stop(&path);
                    }
                    if self.shell.in_use(&path) {
                        continue;
                    }
                    let owners = users(&sessions, &path);
                    self.tidy(
                        work,
                        &path,
                        pr.head_sha.as_deref(),
                        used == Use::Free,
                        &owners,
                    )
                };
                match result {
                    Ok(Tidied::Removed) => sweep.removed.push(path),
                    Ok(Tidied::Cleared) => sweep.cleared.push(path),
                    Ok(Tidied::Nothing) => {}
                    Err(error) => {
                        eprintln!("deck-service: {} を片付けられない: {error}", path.display())
                    }
                }
                self.empty_trash();
            }
        }
        sweep
    }

    /// `owners` はこの worktree を作業フォルダにしていたセッション。外したら、そのチェックポイント
    /// （`refs/deck/checkpoints/<セッション>/`。clone の中で全部の worktree が共有する）も消す。
    fn tidy(
        &self,
        work: &WorkRef,
        path: &Path,
        head: Option<&str>,
        may_remove: bool,
        owners: &[SessionId],
    ) -> Result<Tidied, String> {
        let name = format!("{}/{}", work.repo.owner, work.repo.name);
        let Some((_, repo)) = self
            .repos
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(&name))
        else {
            return Ok(Tidied::Nothing);
        };
        let shell = &self.shell;
        if common_dir(shell, path)? != common_dir(shell, repo)? {
            return Ok(Tidied::Nothing);
        }
        let removable = may_remove && self.nothing_to_lose(path, head)?;
        // 外すときも、先に target/ を移しておくと `git worktree remove` がすぐ終わる。
        let moved = self.take_target(work, path)?;
        if removable {
            // 外す前に必ず止める（[`preview`]。片付けの前に止めてあるが、ほかの道から来ても）。
            if *shell == Shell::Local {
                preview::stop(path);
            }
            self.run_remove_hooks(path);
            let path_text = path.to_str().ok_or("worktree のパスが UTF-8 でない")?;
            match shell.git(repo, &["worktree", "remove", path_text]) {
                Ok(_) => {
                    if let Err(error) = shell.git(repo, &["worktree", "prune"]) {
                        eprintln!("deck-service: {name} の worktree prune に失敗: {error}");
                    }
                    self.drop_checkpoints(repo, owners);
                    return Ok(Tidied::Removed);
                }
                // 鍵が掛かっているときなど。worktree は残す（target/ はもう移してある）。
                Err(error) => eprintln!(
                    "deck-service: {} を外せないので target/ だけを消す: {error}",
                    path.display()
                ),
            }
        }
        Ok(if moved {
            Tidied::Cleared
        } else {
            Tidied::Nothing
        })
    }

    /// 外す前の worktree `path` で、承認された `remove` のフックを動かす（[`hooks`]。サービスの PC の
    /// worktree だけ）。失敗しても外すのは続ける（フックが作業フォルダを汚したら `git worktree remove`
    /// が断り、`target/` だけを消す。同じ中身のフックは2度動かさない）。
    fn run_remove_hooks(&self, path: &Path) {
        if self.shell != Shell::Local {
            return;
        }
        match hooks::pending(path, hooks::Event::Remove) {
            Ok(Some(declared)) => {
                let outcome =
                    hooks::run(path, &declared, hooks::Event::Remove, hooks::REMOVE_TIMEOUT);
                if outcome != hooks::Outcome::Done {
                    eprintln!(
                        "deck-service: {} の remove のフック：{outcome}",
                        path.display()
                    );
                }
            }
            Ok(None) => {}
            Err(error) => eprintln!(
                "deck-service: {} のフックを読めない: {error}",
                path.display()
            ),
        }
    }

    /// セッションのチェックポイントの ref を消す（worktree を外したあと。戻す先のフォルダがもうない
    /// ので使えず、追跡していないファイルのオブジェクトを指したまま残るため）。消せなくても片付けは
    /// 続ける。
    fn drop_checkpoints(&self, repo: &Path, owners: &[SessionId]) {
        for owner in owners {
            // ref の名前に使える形の ID だけ（チェックポイントもこの形のものにしか作らない）。
            if !is_plain_id(&owner.0) || owner.0.contains("..") || owner.0.ends_with('.') {
                continue;
            }
            let prefix = format!("refs/deck/checkpoints/{}/", owner.0);
            let listed = match self
                .shell
                .git(repo, &["for-each-ref", "--format=%(refname)", &prefix])
            {
                Ok(listed) => listed,
                Err(error) => {
                    eprintln!("deck-service: {prefix} を読めない: {error}");
                    continue;
                }
            };
            for name in listed.lines().filter(|name| name.starts_with(&prefix)) {
                if let Err(error) = self.shell.git(repo, &["update-ref", "-d", name]) {
                    eprintln!("deck-service: {name} を消せない: {error}");
                }
            }
        }
    }

    /// worktree を外しても何も失わないか。変更も追跡していないファイルもなく、git が無視する
    /// ファイルは [`DISPOSABLE`] だけで、HEAD が PR の head と同じ。head が分からなければ、push したかを
    /// 確かめられないので `false`。
    fn nothing_to_lose(&self, path: &Path, head: Option<&str>) -> Result<bool, String> {
        let Some(head) = head else {
            return Ok(false);
        };
        // 利用者の git の設定（status.showUntrackedFiles=no など）で、追跡していないファイルが
        // 隠れないようにする。
        let status = self.shell.git(
            path,
            &[
                "status",
                "--porcelain",
                "--ignored",
                "--untracked-files=normal",
            ],
        )?;
        let disposable = |line: &str| {
            line.strip_prefix("!! ")
                .is_some_and(|path| DISPOSABLE.contains(&path))
        };
        if !status.lines().all(disposable) {
            return Ok(false);
        }
        Ok(self.shell.git(path, &["rev-parse", "HEAD"])? == head)
    }

    /// 消し終わるまで target/ を置いておく場所。worktree と同じファイルシステムに置き、移すのを
    /// rename だけで済ませる。
    fn trash(&self) -> PathBuf {
        self.worktree_root.join(".deck-trash")
    }

    /// worktree の `target/` を退避の場所へ移して、移したら `true` を返す。git が無視していて、
    /// 追跡しているファイルを含まない、本物のフォルダ（シンボリックリンクでない）のときだけ扱う。
    /// 同じファイルシステムに移せなければ、その場で消す。サービスの PC の worktree だけを扱う。
    fn take_target(&self, work: &WorkRef, path: &Path) -> Result<bool, String> {
        if self.shell != Shell::Local {
            return Ok(false);
        }
        let target = path.join("target");
        match fs::symlink_metadata(&target) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Ok(false),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(format!("{}: {error}", target.display())),
        }
        if !self
            .shell
            .git(path, &["ls-files", "--", "target"])?
            .is_empty()
        {
            return Ok(false);
        }
        // 無視していなければ 1 で終わる（`Err` になる）。
        if self
            .shell
            .git(path, &["check-ignore", "-q", "target/"])
            .is_err()
        {
            return Ok(false);
        }
        let trash = self.trash();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or_default();
        let to = trash.join(format!(
            "{}-issue-{}-{stamp}",
            safe_name(&work.repo.name),
            work.issue.0
        ));
        let moved = fs::create_dir_all(&trash).and_then(|()| fs::rename(&target, &to));
        if let Err(error) = moved {
            eprintln!(
                "deck-service: {} を退避できないので、その場で消す: {error}",
                target.display()
            );
            fs::remove_dir_all(&target)
                .map_err(|error| format!("{}: {error}", target.display()))?;
        }
        Ok(true)
    }

    /// 退避の場所の中身を消す。鍵の外で呼ぶ。
    fn empty_trash(&self) {
        if self.shell != Shell::Local {
            return;
        }
        let Ok(entries) = fs::read_dir(self.trash()) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            // シンボリックリンクはたどらない（remove_dir_all もたどらない）。
            let removed = match entry.file_type() {
                Ok(kind) if kind.is_dir() => fs::remove_dir_all(&path),
                Ok(_) => fs::remove_file(&path),
                Err(error) => Err(error),
            };
            if let Err(error) = removed {
                eprintln!("deck-service: {} を消せない: {error}", path.display());
            }
        }
    }
}

/// `path` の中を作業フォルダにしているセッション。パスはそのままでも、実体のパス（symlink を
/// たどったもの。たどれなければそのまま）でも比べる（記録した作業フォルダが symlink を通ったパスでも、
/// その worktree のチェックポイントを残さないように）。
fn users(sessions: &[AgentSession], path: &Path) -> Vec<SessionId> {
    let real = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let real_path = real(path);
    sessions
        .iter()
        .filter(|session| {
            session.cwd.as_deref().is_some_and(|cwd| {
                let cwd = Path::new(cwd);
                cwd.starts_with(path) || real(cwd).starts_with(&real_path)
            })
        })
        .map(|session| session.id.clone())
        .collect()
}

/// `path` の中を作業フォルダにしたセッションのうち、一番強い使い方。
fn usage(sessions: &[AgentSession], path: &Path) -> Use {
    sessions
        .iter()
        .filter(|session| {
            session
                .cwd
                .as_deref()
                .is_some_and(|cwd| Path::new(cwd).starts_with(path))
        })
        .map(|session| match session.state {
            SessionState::Queued
            | SessionState::Working
            | SessionState::WaitingPermission
            | SessionState::WaitingInput => Use::Active,
            SessionState::Idle | SessionState::Interrupted | SessionState::Unknown => {
                Use::Resumable
            }
            SessionState::Done | SessionState::Failed => Use::Free,
        })
        .max()
        .unwrap_or(Use::Free)
}

/// `git worktree add` の失敗。待っても直らない邪魔が残っていると確かめられたときだけ種類を付ける。時間切れや
/// 接続の切れは、文からも終わりの値からも分けられないので、git のあとの様子で決める：ブランチをほかの
/// worktree が使っている、同じ場所にフォルダのない登録が残っている、ブランチ名の頭（`feature`）がブランチとして
/// ある。
fn add_failed(
    shell: &Shell,
    repo: &Path,
    path: &Path,
    branch: &str,
    error: String,
) -> WorkdirError {
    // git は実体のパスを出すので、`<owner>/<リポジトリ名>/issue-<番号>` の部分で比べる。
    let mut tail: Vec<_> = path.components().rev().take(3).collect();
    tail.reverse();
    let tail: PathBuf = tail.into_iter().collect();
    let used = format!("branch refs/heads/{branch}");
    let listed = shell
        .git(repo, &["worktree", "list", "--porcelain"])
        .unwrap_or_default();
    let blocked = listed.split("\n\n").any(|entry| {
        let mut lines = entry.lines();
        let Some(at) = lines.next().and_then(|line| line.strip_prefix("worktree ")) else {
            return false;
        };
        match Path::new(at).ends_with(&tail) {
            true => lines.any(|line| line.starts_with("prunable")),
            false => lines.any(|line| line == used),
        }
    });
    let taken = branch
        .split_once('/')
        .is_some_and(|(head, _)| exists(shell, repo, &format!("refs/heads/{head}")));
    match blocked || taken {
        true => WorkdirError::new(error, WorkdirFailure::Worktree),
        false => error.into(),
    }
}

/// PR の head と同じコミットを指す origin のブランチの名前。fork からの PR など、origin に
/// ブランチがなければ `None`。複数あれば名前の順で最初のものにする。
fn pr_branch(shell: &Shell, repo: &Path, number: u32, env: &[(&str, &OsStr)]) -> Option<String> {
    let head = format!("refs/pull/{number}/head");
    let listed = shell
        .git_env(repo, &["ls-remote", "origin", &head], env)
        .ok()?;
    let sha = listed.split_whitespace().next()?;
    let refs = shell
        .git(
            repo,
            &[
                "for-each-ref",
                "--points-at",
                sha,
                "--format=%(refname)",
                "refs/remotes/origin/",
            ],
        )
        .ok()?;
    refs.lines()
        .filter_map(|line| line.strip_prefix("refs/remotes/origin/"))
        .filter(|branch| *branch != "HEAD" && check_branch(branch).is_ok())
        .map(str::to_string)
        .min()
}

/// origin の既定のブランチ（origin の `HEAD` が指すブランチ）を `git ls-remote --symref` で聞く。
/// 手元の `origin/HEAD` は clone したときのままのことがあるので読まない。聞けなければ `None`。
fn default_branch(shell: &Shell, repo: &Path, env: &[(&str, &OsStr)]) -> Option<String> {
    default_in(&list_origin(shell, repo, None, env)?)
}

/// origin の `HEAD` と、`base` があればそのブランチを、1回の `git ls-remote --symref` で聞いた答え。聞けなければ
/// `None`（どちらもなければ、空の答えになる）。
fn list_origin(
    shell: &Shell,
    repo: &Path,
    base: Option<&str>,
    env: &[(&str, &OsStr)],
) -> Option<String> {
    let base = base.map(|base| format!("refs/heads/{base}"));
    let mut args = vec![
        "ls-remote",
        "--symref",
        "--end-of-options",
        "origin",
        "HEAD",
    ];
    args.extend(base.as_deref());
    shell
        .git_env(repo, &args, env)
        .map_err(|error| eprintln!("deck-service: origin のブランチを聞けない: {error}"))
        .ok()
}

/// 設定の merge 先 `base` の、起点にする名前。origin になければ、手元に前の中身が残っていても断る。`listed` は
/// [`list_origin`] の答えで、聞けなかった（`None`）ときは、ないとはみなさず、手元に取ってあるものを使う。
fn configured_base(
    shell: &Shell,
    repo: &Path,
    name: &str,
    base: &str,
    listed: Option<&str>,
) -> Result<String, WorkdirError> {
    let head = format!("refs/heads/{base}");
    let on_origin = listed.map(|listed| {
        let mut names = listed.lines().filter_map(|line| line.split_once('\t'));
        names.any(|(_, name)| name.trim() == head)
    });
    if on_origin == Some(false) {
        let message = format!(
            "{name} の merge 先に決めてある枝 {base} が GitHub にない。別の枝からは始めない。GitHub に {base} を\
             作るか、決めてある枝を直す（設定ファイルの企画なら `merge_queue` の `base`。省くと develop。画面で\
             足した企画なら、外して、ある枝で足し直す）"
        );
        return Err(WorkdirError::new(message, WorkdirFailure::MissingBase));
    }
    let remote = format!("refs/remotes/origin/{base}");
    if exists(shell, repo, &remote) {
        return Ok(remote);
    }
    Err(match on_origin {
        None => format!(
            "GitHub につながらず、{name} の merge 先に決めてある枝 {base} があるかを確かめられない。手元にも\
             取っていないので、始めない。つながるようになってから、もう一度始める"
        ),
        Some(_) => format!(
            "{name} の merge 先に決めてある枝 {base} を手元の clone に取れていない。別の枝からは始めない。clone の\
             `remote.origin.fetch` がこの枝を取る設定か、`git fetch origin` が通るかを確かめてから、もう一度始める"
        ),
    }
    .into())
}

/// [`list_origin`] の答えの中の、origin の既定のブランチ。
fn default_in(listed: &str) -> Option<String> {
    listed.lines().find_map(|line| {
        let (target, name) = line.strip_prefix("ref:")?.trim().split_once('\t')?;
        let branch = target.trim().strip_prefix("refs/heads/")?;
        (name.trim() == "HEAD" && check_branch(branch).is_ok()).then(|| branch.to_string())
    })
}

/// `git worktree add` に渡すブランチ名として使えるか。PR のブランチ名は GitHub から来るので、
/// `-` で始まる名前（git のオプションとして読まれうる）や、空・制御文字を含む名前を断る。
fn check_branch(branch: &str) -> Result<(), String> {
    if branch.is_empty() || branch.starts_with('-') || branch.chars().any(char::is_control) {
        return Err(format!("ブランチ名 {branch:?} は使えない"));
    }
    Ok(())
}

fn exists(shell: &Shell, repo: &Path, name: &str) -> bool {
    shell
        .git(
            repo,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{name}^{{commit}}"),
            ],
        )
        .is_ok()
}

fn common_dir(shell: &Shell, path: &Path) -> Result<PathBuf, String> {
    shell
        .git(
            path,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
        .map(PathBuf::from)
}

/// 英数字と `_.-` だけにする。`.` で始まる名前にはしない。
fn safe_name(name: &str) -> String {
    let mut safe: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "_.-".contains(c) {
                c
            } else {
                '-'
            }
        })
        .collect();
    if safe.is_empty() || safe.starts_with('.') {
        safe.insert(0, '_');
    }
    safe
}

/// ブランチ名にする英単語。数字だけの語（Issue の番号など）は落とし、なければ `deck-work`。
fn slug(title: &str) -> String {
    let words: Vec<String> = title
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| word.chars().any(|c| c.is_ascii_alphabetic()))
        .take(4)
        .map(str::to_ascii_lowercase)
        .collect();
    let mut slug = words.join("-");
    slug.truncate(40);
    let slug = slug.trim_matches('-');
    if slug.is_empty() {
        "deck-work".into()
    } else {
        slug.into()
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{
        Column, Freshness, HostId, IssueNumber, OwnedProcess, Ownership, PrRef, ProjectId,
        Provider, RepoRef, SessionId,
    };

    use super::*;

    impl Workspaces {
        fn clean(
            &self,
            works: &[WorkSummary],
            sessions: impl Fn() -> Result<Vec<AgentSession>, String>,
            grace: Duration,
        ) -> Sweep {
            self.sweep(works, sessions, |_| false, grace)
        }
    }

    fn work(issue: u32) -> BindingTarget {
        BindingTarget::Work(WorkRef {
            project: ProjectId("P1".into()),
            repo: RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
            issue: IssueNumber(issue),
        })
    }

    fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
        Shell::Local.git(repo, args)
    }

    /// 最後の引数（端末で動かすシェルの文字列）を手元で動かす ssh の代わり。引数を `ssh-args` に残す。
    fn fake_ssh(dir: &Path) -> PathBuf {
        let path = dir.join("fake-ssh");
        let log = dir.join("ssh-args");
        write_script(
            &path,
            &format!(
                "#!/bin/sh\n[ \"$#\" -eq 0 ] && exit 0\nprintf '%s\\n' \"$@\" >> '{}'\nfor a; do last=$a; done\nexec sh -c \"$last\"\n",
                log.display()
            ),
        );
        path
    }

    /// 試験用のスクリプトを書いて、動かせるようになるまで待つ。
    ///
    /// 書いている間にほかの試験が子プロセスを作ると、その子が exec するまで書き込みの fd を持ち続け、
    /// すぐ動かすと `Text file busy`（ETXTBSY）で落ちる。引数なしで一度動かせたら、その fd はもう残っていない。
    fn write_script(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        fs::write(path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        for _ in 0..100 {
            match std::process::Command::new(path)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
            {
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                other => {
                    other.unwrap();
                    return;
                }
            }
        }
        panic!("{} を動かせるようにならない", path.display());
    }

    /// `repo` の bare な写しを `<repo>.origin.git` に作り、`repo` の origin にして fetch する
    /// （新しいブランチの起点は origin のブランチだけから選ぶので）。
    fn add_origin(repo: &Path) {
        let origin = repo.with_extension("origin.git");
        git(
            repo.parent().unwrap(),
            &[
                "clone",
                "--quiet",
                "--bare",
                repo.to_str().unwrap(),
                origin.to_str().unwrap(),
            ],
        )
        .unwrap();
        git(repo, &["remote", "add", "origin", origin.to_str().unwrap()]).unwrap();
        git(repo, &["fetch", "--quiet", "origin"]).unwrap();
    }

    fn fixture(dir: &Path) -> Workspaces {
        let repo = dir.join("repo");
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "--quiet", "-b", "develop"]).unwrap();
        git(
            &repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "init",
            ],
        )
        .unwrap();
        add_origin(&repo);
        Workspaces {
            worktree_root: dir.join("worktrees"),
            repos: BTreeMap::from([("O/R".to_string(), repo)]),
            chat_root: dir.join("chat"),
            shell: Shell::Local,
            gh_accounts: GhAccounts::default(),
            bases: BTreeMap::new(),
        }
    }

    #[test]
    fn work_session_gets_a_worktree_and_reuses_it() {
        let dir = tempfile::tempdir().unwrap();
        let workspaces = fixture(dir.path());
        let title = WorkHint {
            title: Some("段1の結線: wire up the service #65"),
            pr: None,
            guarded: &[],
        };
        let path = workspaces
            .resolve(SessionRole::Work, &work(65), title)
            .unwrap();
        assert_eq!(path, dir.path().join("worktrees/o/r/issue-65"));
        assert_eq!(
            git(&path, &["branch", "--show-current"]).unwrap(),
            "feature/wire-up-the-service"
        );
        assert_eq!(
            push_branch_of(&path).as_deref(),
            Some("feature/wire-up-the-service")
        );
        let again = workspaces.resolve(SessionRole::Work, &work(65), WorkHint::default());
        assert_eq!(again, Ok(path.clone()));
        // セッションが checkout で移っても、記録は Deck が用意したブランチのまま。
        git(&path, &["checkout", "--quiet", "-b", "anything"]).unwrap();
        assert_eq!(
            push_branch_of(&path).as_deref(),
            Some("feature/wire-up-the-service")
        );
        // origin の push の送り先を変える設定があれば、記録があっても渡さない。
        for (key, value) in [
            ("remote.origin.pushurl", "/elsewhere.git"),
            ("remote.origin.push", "HEAD:refs/heads/develop"),
            ("url./elsewhere/.pushInsteadOf", "/"),
            // 上流へ送る push.default（上流はセッションが `git branch -u` で変えられる）。
            ("push.default", "upstream"),
            ("push.default", "Tracking"),
        ] {
            git(&path, &["config", key, value]).unwrap();
            assert_eq!(push_branch_of(&path), None, "{key} {value}");
            git(&path, &["config", "--unset", key]).unwrap();
        }
        // 同じ名前へ送る push.default はよい。
        for value in ["simple", "current", "matching", "nothing"] {
            git(&path, &["config", "push.default", value]).unwrap();
            assert!(push_branch_of(&path).is_some(), "{value}");
        }
        git(&path, &["config", "--unset", "push.default"]).unwrap();
        assert!(push_branch_of(&path).is_some());
        // 記録のない worktree（記録を始める前に作ったものなど）と、git のフォルダでないフォルダ。
        fs::remove_file(deck_agent::git_dir(&path).unwrap().join(PUSH_BRANCH_FILE)).unwrap();
        assert_eq!(push_branch_of(&path), None);
        assert_eq!(push_branch_of(dir.path()), None);
        // 同じ名前のブランチがあれば、番号を足す。
        let other = workspaces
            .resolve(SessionRole::Work, &work(66), title)
            .unwrap();
        assert_eq!(
            git(&other, &["branch", "--show-current"]).unwrap(),
            "feature/wire-up-the-service-2"
        );
    }

    fn merged(issue: u32, head: &str) -> WorkSummary {
        let BindingTarget::Work(work) = work(issue) else {
            unreachable!()
        };
        WorkSummary {
            outside_author: None,
            triage: None,
            work,
            title: "t".into(),
            column: Column::Done,
            priority: None,
            tags: vec![],
            pr: Some(PrRef {
                number: 1,
                url: "u".into(),
                state: PrState::Merged,
                head_sha: Some(head.into()),
                ci: None,
                ci_note: None,
                origin: None,
            }),
            updated_at: None,
        }
    }

    fn session(cwd: &Path, state: SessionState) -> AgentSession {
        AgentSession {
            id: SessionId("s".into()),
            provider: Provider::ClaudeCode,
            role: Some(SessionRole::Work),
            ownership: Ownership::Owned(OwnedProcess { pid: 1 }),
            state,
            observed: None,
            freshness: Freshness::Fresh,
            host: HostId("host".into()),
            cwd: Some(cwd.to_str().unwrap().into()),
            name: None,
            model: None,
            effort: None,
            permission_mode: None,
            cli_version: None,
            parent: None,
            usage: None,
            context_tokens: None,
            last_message_preview: None,
            started_at: None,
            restart_handling: None,
            paused_for_update: None,
            paused_hold: None,
        }
    }

    /// 読み直すたびに同じセッションを返す。
    fn now(sessions: Vec<AgentSession>) -> impl Fn() -> Result<Vec<AgentSession>, String> {
        move || Ok(sessions.clone())
    }

    /// `target/` と `data/` を無視する clone と、ビルドの出力の代わりのファイルを置いた worktree を作る。
    fn built_worktrees(dir: &Path, issues: &[u32]) -> (Workspaces, Vec<PathBuf>, String) {
        let workspaces = fixture(dir);
        let repo = &workspaces.repos["O/R"];
        fs::write(repo.join(".gitignore"), "/target/\n/data/\n").unwrap();
        git(repo, &["add", ".gitignore"]).unwrap();
        commit(repo, "ignore target");
        git(repo, &["push", "--quiet", "origin", "develop"]).unwrap();
        let head = git(repo, &["rev-parse", "HEAD"]).unwrap();
        let paths = issues
            .iter()
            .map(|&issue| {
                let path = workspaces
                    .resolve(SessionRole::Work, &work(issue), WorkHint::default())
                    .unwrap();
                fs::create_dir_all(path.join("target/debug")).unwrap();
                fs::write(path.join("target/debug/big"), "x").unwrap();
                path
            })
            .collect();
        (workspaces, paths, head)
    }

    #[test]
    fn merged_worktree_is_removed_after_its_session_ends() {
        let dir = tempfile::tempdir().unwrap();
        let (workspaces, paths, head) = built_worktrees(dir.path(), &[1]);
        let path = &paths[0];
        let works = vec![merged(1, &head)];
        // 動いている・利用者を待っているセッションがあるうちは、target/ も含めて触らない。
        for state in [
            SessionState::Queued,
            SessionState::Working,
            SessionState::WaitingPermission,
            SessionState::WaitingInput,
        ] {
            let sweep = workspaces.clean(
                &works,
                now(vec![session(&path.join("crates"), state)]),
                Duration::ZERO,
            );
            assert_eq!(sweep, Sweep::default(), "{state:?}");
            assert!(path.join("target/debug/big").exists(), "{state:?}");
        }
        // セッションのチェックポイント（clone の中で共有の ref）と、別のセッションのもの。
        let repo = &workspaces.repos["O/R"];
        for name in [
            "refs/deck/checkpoints/s/1",
            "refs/deck/checkpoints/s/2",
            "refs/deck/checkpoints/other/1",
        ] {
            git(repo, &["update-ref", name, &head]).unwrap();
        }
        // セッションが終わったら、次の片付けで worktree ごと外れる。
        let sweep = workspaces.clean(
            &works,
            now(vec![session(path, SessionState::Done)]),
            Duration::ZERO,
        );
        assert_eq!(sweep.removed, vec![path.clone()]);
        // そのセッションのチェックポイントも消える。
        let refs = git(repo, &["for-each-ref", "--format=%(refname)", "refs/deck/"]).unwrap();
        assert_eq!(refs.trim(), "refs/deck/checkpoints/other/1");
        assert!(sweep.cleared.is_empty());
        assert!(!path.exists());
        // 移した target/ は、鍵を外したあとで消える。
        let trash = fs::read_dir(dir.path().join("worktrees/.deck-trash")).unwrap();
        assert_eq!(trash.count(), 0);
        let repo = &workspaces.repos["O/R"];
        let listed = git(repo, &["worktree", "list", "--porcelain"]).unwrap();
        assert!(!listed.contains("issue-1"), "{listed}");
        // ブランチは残る。
        assert!(exists(&Shell::Local, repo, "refs/heads/feature/deck-work"));
    }

    fn guard_of(dir: &Path) -> crate::GuardedDirs {
        crate::GuardedDirs {
            dirs: vec![dir.to_path_buf()],
            refusal: "使っている".into(),
        }
    }

    /// 前の Codex が残っているかもしれない worktree は、作業が終わっていても外さず、`target/` も消さない。使わせも
    /// しない（#90）。
    #[test]
    fn a_guarded_worktree_is_neither_removed_nor_handed_out() {
        let dir = tempfile::tempdir().unwrap();
        let (workspaces, paths, head) = built_worktrees(dir.path(), &[1, 2]);
        let works = vec![merged(1, &head), merged(2, &head)];
        let done = paths.iter().map(|p| session(p, SessionState::Done));
        let sweep = workspaces.sweep(
            &works,
            now(done.collect()),
            |path| path == paths[0],
            Duration::ZERO,
        );
        assert_eq!(sweep.removed, vec![paths[1].clone()]);
        assert!(paths[0].join("target/debug/big").exists());

        let ask = |issue, held: &PathBuf| {
            let hint = WorkHint {
                guarded: &[guard_of(held)],
                ..WorkHint::default()
            };
            workspaces.resolve(SessionRole::Work, &work(issue), hint)
        };
        ask(1, &paths[0]).unwrap_err();
        // まだない worktree も、断るなら作らない。
        ask(2, &paths[1]).unwrap_err();
        assert!(!paths[1].exists());
        assert_eq!(ask(1, &paths[1]).unwrap(), paths[0]);
        assert_eq!(ask(2, &paths[0]).unwrap(), paths[1]);
    }

    #[test]
    fn approved_remove_hooks_run_once_before_the_worktree_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let (workspaces, paths, _) = built_worktrees(dir.path(), &[1, 2]);
        // フックのファイルは作業のブランチにコミットしてある（PR の head）。片付けの印は worktree の
        // 外（clone の隣）に書く。
        let marks = dir.path().join("marks");
        let json = format!(
            r#"{{"remove": ["echo \"$DECK_HOOK_EVENT $(basename \"$DECK_WORKTREE\")\" >> {}"]}}"#,
            marks.display()
        );
        let mut heads = vec![];
        for path in &paths {
            fs::create_dir_all(path.join(".deck")).unwrap();
            fs::write(path.join(hooks::HOOKS_FILE), &json).unwrap();
            git(path, &["add", hooks::HOOKS_FILE]).unwrap();
            commit(path, "hooks");
            heads.push(git(path, &["rev-parse", "HEAD"]).unwrap());
        }
        let declared = hooks::declared(&paths[0]).unwrap().unwrap();
        // 承認していないフックは動かさないが、外すのは続ける。
        let sweep = workspaces.clean(&[merged(1, &heads[0])], now(vec![]), Duration::ZERO);
        assert_eq!(sweep.removed, vec![paths[0].clone()]);
        assert!(!marks.exists());
        // 承認したら、外す前に動く。
        hooks::approve(&workspaces.repos["O/R"], &declared.digest).unwrap();
        let sweep = workspaces.clean(&[merged(2, &heads[1])], now(vec![]), Duration::ZERO);
        assert_eq!(sweep.removed, vec![paths[1].clone()]);
        assert_eq!(fs::read_to_string(&marks).unwrap(), "remove issue-2\n");
    }

    /// 片付けで外す worktree の dev server（プレビュー）は、外す前に止める。
    #[test]
    fn preview_is_stopped_before_the_worktree_is_removed() {
        use preview::tests::{FAKE_SERVER, approve_preview, free_port, set_slot, wait_until};
        let dir = tempfile::tempdir().unwrap();
        let (workspaces, paths, _) = built_worktrees(dir.path(), &[1]);
        let path = &paths[0];
        fs::create_dir_all(path.join(".deck")).unwrap();
        fs::write(path.join(hooks::HOOKS_FILE), FAKE_SERVER).unwrap();
        git(path, &["add", hooks::HOOKS_FILE]).unwrap();
        commit(path, "hooks");
        let head = git(path, &["rev-parse", "HEAD"]).unwrap();
        approve_preview(path, FAKE_SERVER);
        let port = free_port();
        set_slot(path, port);
        preview::start(path, None, preview::Limits::default()).unwrap();
        assert!(wait_until(
            || preview::status(path).is_some_and(|status| status.state == preview::State::Ready)
        ));
        // 動いているセッションがあるうちは止めない。
        let works = vec![merged(1, &head)];
        let sweep = workspaces.clean(
            &works,
            now(vec![session(path, SessionState::Working)]),
            Duration::ZERO,
        );
        assert_eq!(sweep, Sweep::default());
        assert!(preview::status(path).is_some_and(|status| status.state == preview::State::Ready));
        // 終わったら、止めてから外す（動いたままだと作業フォルダを使っているので外せない）。
        let sweep = workspaces.clean(&works, now(vec![]), Duration::ZERO);
        assert_eq!(sweep.removed, vec![path.clone()]);
        assert!(!path.exists());
        assert_eq!(preview::status(path), None);
        assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());
    }

    #[test]
    fn worktree_used_by_a_live_process_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let (workspaces, paths, head) = built_worktrees(dir.path(), &[1]);
        let path = &paths[0];
        // idle のセッションの CLI や、裏で動いている cargo の代わり。
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .current_dir(path.join("target"))
            .spawn()
            .unwrap();
        let works = vec![merged(1, &head)];
        let sweep = workspaces.clean(&works, now(vec![]), Duration::ZERO);
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(sweep, Sweep::default());
        assert!(path.join("target/debug/big").exists());
        // プロセスが終われば片付く。
        let sweep = workspaces.clean(&works, now(vec![]), Duration::ZERO);
        assert_eq!(sweep.removed, vec![path.clone()]);
    }

    #[test]
    fn worktree_with_unsaved_work_keeps_everything_but_target() {
        let dir = tempfile::tempdir().unwrap();
        let (workspaces, paths, head) = built_worktrees(dir.path(), &[1, 2, 3, 4, 5, 6]);
        let [dirty, untracked, unpushed, no_head, open, closed] = &paths[..] else {
            unreachable!()
        };
        fs::write(dirty.join(".gitignore"), "/target/\n/data/\nchanged\n").unwrap();
        fs::write(untracked.join("new.txt"), "x").unwrap();
        commit(unpushed, "not pushed");
        let mut works = vec![
            merged(1, &head),
            merged(2, &head),
            merged(3, &head),
            merged(4, &head),
            merged(5, &head),
            merged(6, &head),
        ];
        works[3].pr.as_mut().unwrap().head_sha = None;
        works[4].pr.as_mut().unwrap().state = PrState::Open;
        works[5].pr.as_mut().unwrap().state = PrState::Closed;
        let sweep = workspaces.clean(&works, now(vec![]), Duration::ZERO);
        // 閉じた PR の worktree も、何も失わなければ外す。
        assert_eq!(sweep.removed, vec![closed.clone()]);
        assert!(!closed.exists());
        // 変更・追跡していないファイル・push していないコミットがある（か確かめられない）worktree は
        // 外さず、target/ だけを消す。
        assert_eq!(
            sweep.cleared,
            vec![
                dirty.clone(),
                untracked.clone(),
                unpushed.clone(),
                no_head.clone()
            ]
        );
        for kept in [dirty, untracked, unpushed, no_head] {
            assert!(kept.join(".git").exists(), "{}", kept.display());
            assert!(!kept.join("target").exists(), "{}", kept.display());
        }
        assert_eq!(
            fs::read_to_string(dirty.join(".gitignore")).unwrap(),
            "/target/\n/data/\nchanged\n"
        );
        assert!(untracked.join("new.txt").exists());
        // 開いている PR の worktree には触らない。
        assert!(open.join("target/debug/big").exists());
        // 2回目は消すものがない。
        assert_eq!(
            workspaces.clean(&works, now(vec![]), Duration::ZERO),
            Sweep::default()
        );
    }

    #[test]
    fn resumable_session_keeps_the_worktree_but_frees_target() {
        let dir = tempfile::tempdir().unwrap();
        let (workspaces, paths, head) = built_worktrees(dir.path(), &[1]);
        let path = &paths[0];
        let works = vec![merged(1, &head)];
        // プロセスを止めた idle のセッションなどは、次の送信で同じフォルダで起き直すので外さない。
        for state in [
            SessionState::Idle,
            SessionState::Interrupted,
            SessionState::Unknown,
        ] {
            fs::create_dir_all(path.join("target/debug")).unwrap();
            let sessions = now(vec![
                session(path, state),
                session(path, SessionState::Done),
            ]);
            let sweep = workspaces.clean(&works, sessions, Duration::ZERO);
            assert_eq!(sweep.cleared, vec![path.clone()], "{state:?}");
            assert!(sweep.removed.is_empty(), "{state:?}");
            assert!(path.join(".git").exists(), "{state:?}");
            assert!(!path.join("target").exists(), "{state:?}");
        }
    }

    #[test]
    fn ignored_files_other_than_target_keep_the_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let (workspaces, paths, head) = built_worktrees(dir.path(), &[1]);
        let path = &paths[0];
        // 無視しているが、残すべきかもしれないファイル（手元で試したデータなど）。
        fs::create_dir_all(path.join("data")).unwrap();
        fs::write(path.join("data/deck.sqlite3"), "x").unwrap();
        let sweep = workspaces.clean(&[merged(1, &head)], now(vec![]), Duration::ZERO);
        assert_eq!(sweep.cleared, vec![path.clone()]);
        assert!(path.join("data/deck.sqlite3").exists());
        assert!(!path.join("target").exists());
    }

    #[test]
    fn yomiyasu_records_do_not_keep_the_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let (workspaces, paths, head) = built_worktrees(dir.path(), &[1, 2, 3]);
        // yomiyasu は記録のフォルダに、自分も含めて全部を無視する `.gitignore` を置く。
        let record = |folder: PathBuf| {
            fs::create_dir_all(folder.join("inputs")).unwrap();
            fs::write(folder.join(".gitignore"), "*\n").unwrap();
            fs::write(folder.join("state.json"), "{}").unwrap();
            fs::write(folder.join("inputs/a.bin"), "x").unwrap();
        };
        let [plain, with_data, nested] = paths.as_slice() else {
            panic!("worktree は3つ: {paths:?}");
        };
        record(plain.join(".yomiyasu"));
        // ほかに残すべきかもしれないファイルがあれば、記録も含めて残す。
        record(with_data.join(".yomiyasu"));
        fs::create_dir_all(with_data.join("data")).unwrap();
        fs::write(with_data.join("data/deck.sqlite3"), "x").unwrap();
        // 最上位でない同じ名前のフォルダは、yomiyasu の置き場所ではないので残す。
        record(nested.join("notes/.yomiyasu"));

        let works = [1, 2, 3].map(|issue| merged(issue, &head));
        let sweep = workspaces.clean(&works, now(vec![]), Duration::ZERO);
        assert_eq!(sweep.removed, vec![plain.clone()]);
        assert_eq!(sweep.cleared, vec![with_data.clone(), nested.clone()]);
        assert!(!plain.exists());
        assert!(with_data.join("data/deck.sqlite3").exists());
        assert!(with_data.join(".yomiyasu/inputs/a.bin").exists());
        assert!(nested.join("notes/.yomiyasu/inputs/a.bin").exists());
    }

    #[test]
    fn worktree_just_handed_to_a_session_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let (workspaces, paths, head) = built_worktrees(dir.path(), &[1]);
        let path = &paths[0];
        // 渡した直後は、セッションがまだ状態に載っていなくても触らない。
        let works = vec![merged(1, &head)];
        let sweep = workspaces.clean(&works, now(vec![]), HANDED_OUT_GRACE);
        assert_eq!(sweep, Sweep::default());
        assert!(path.join("target/debug/big").exists());
        // セッションを読めなければ、何もしない。
        let sweep = workspaces.clean(&works, || Err("down".to_string()), Duration::ZERO);
        assert_eq!(sweep, Sweep::default());
        assert!(path.join("target/debug/big").exists());
    }

    #[test]
    fn leftover_trash_is_emptied() {
        let dir = tempfile::tempdir().unwrap();
        let (workspaces, _, _) = built_worktrees(dir.path(), &[1]);
        // 前の回で消し終わらなかった残り。
        let left = dir.path().join("worktrees/.deck-trash/r-issue-9-1/debug");
        fs::create_dir_all(&left).unwrap();
        fs::write(left.join("big"), "x").unwrap();
        workspaces.clean(&[], now(vec![]), Duration::ZERO);
        let trash = fs::read_dir(dir.path().join("worktrees/.deck-trash")).unwrap();
        assert_eq!(trash.count(), 0);
    }

    #[test]
    fn target_that_git_does_not_ignore_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let workspaces = fixture(dir.path());
        let path = workspaces
            .resolve(SessionRole::Work, &work(1), WorkHint::default())
            .unwrap();
        // target/ を無視していない clone では、target/ は追跡していないファイルになる。
        fs::create_dir_all(path.join("target")).unwrap();
        fs::write(path.join("target/notes.txt"), "x").unwrap();
        let head = git(&path, &["rev-parse", "HEAD"]).unwrap();
        let sweep = workspaces.clean(&[merged(1, &head)], now(vec![]), Duration::ZERO);
        assert_eq!(sweep, Sweep::default());
        assert!(path.join("target/notes.txt").exists());
    }

    fn commit(repo: &Path, message: &str) {
        git(
            repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                message,
            ],
        )
        .unwrap();
    }

    #[test]
    fn each_worktree_gets_its_own_port_slot_and_keeps_it() {
        let dir = tempfile::tempdir().unwrap();
        let workspaces = fixture(dir.path());
        let hint = |title| WorkHint {
            title: Some(title),
            pr: None,
            guarded: &[],
        };
        let a = workspaces
            .resolve(SessionRole::Work, &work(1), hint("port slots"))
            .unwrap();
        let slot_a = slot_of(&a).unwrap();
        let key = slots::slot_key("o", "r", "feature/port-slots");
        assert_eq!(
            Some(slot_a.port),
            slots::pick_port(&key, &Default::default())
        );
        assert_eq!(slot_a.db_name, slots::db_name(&key, "feature/port-slots"));

        // 同じ鍵がほかの worktree の帯とぶつかれば、次の帯へずらす。
        let git_dir_a = deck_agent::git_dir(&a).unwrap();
        fs::write(git_dir_a.join(slots::SLOT_FILE), "port=10000\ndb=taken\n").unwrap();
        let b = workspaces
            .resolve(SessionRole::Work, &work(2), hint("other work"))
            .unwrap();
        let slot_b = slot_of(&b).unwrap();
        assert_ne!(slot_b.port, 10_000);
        // 記録があれば、ブランチを変えても、使い直しても変えない。
        git(&b, &["checkout", "--quiet", "-b", "moved"]).unwrap();
        let again = workspaces
            .resolve(SessionRole::Work, &work(2), WorkHint::default())
            .unwrap();
        assert_eq!(slot_of(&again), Some(slot_b.clone()));

        // 記録のない worktree（記録を始める前に作ったもの）には、次に使うときに書く。
        let git_dir_b = deck_agent::git_dir(&b).unwrap();
        fs::remove_file(git_dir_b.join(slots::SLOT_FILE)).unwrap();
        assert_eq!(slot_of(&b), None);
        workspaces
            .resolve(SessionRole::Work, &work(2), WorkHint::default())
            .unwrap();
        let rewritten = slot_of(&b).unwrap();
        assert_ne!(rewritten.port, 10_000);
        assert_eq!(
            rewritten.db_name,
            slots::db_name(&slots::slot_key("o", "r", "moved"), "moved")
        );
        assert_eq!(slot_of(dir.path()), None);
    }

    #[test]
    fn open_pr_continues_on_its_branch() {
        let dir = tempfile::tempdir().unwrap();
        // GitHub の代わりの origin。PR #7 のブランチと、その head を指す refs/pull/7/head を持つ。
        let origin = dir.path().join("origin");
        fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "--quiet", "-b", "develop"]).unwrap();
        commit(&origin, "init");
        git(
            &origin,
            &["checkout", "--quiet", "-b", "fix/started-elsewhere"],
        )
        .unwrap();
        commit(&origin, "work in progress");
        let head = git(&origin, &["rev-parse", "HEAD"]).unwrap();
        git(&origin, &["update-ref", "refs/pull/7/head", &head]).unwrap();
        git(&origin, &["checkout", "--quiet", "develop"]).unwrap();
        let repo = dir.path().join("repo");
        let origin_text = origin.to_str().unwrap();
        let repo_text = repo.to_str().unwrap();
        git(dir.path(), &["clone", "--quiet", origin_text, repo_text]).unwrap();
        let workspaces = Workspaces {
            worktree_root: dir.path().join("worktrees"),
            repos: BTreeMap::from([("o/r".to_string(), repo.clone())]),
            chat_root: dir.path().join("chat"),
            shell: Shell::Local,
            gh_accounts: GhAccounts::default(),
            bases: BTreeMap::new(),
        };
        let hint = WorkHint {
            title: Some("Fix the thing"),
            pr: Some(7),
            guarded: &[],
        };
        let path = workspaces
            .resolve(SessionRole::Work, &work(5), hint)
            .unwrap();
        assert_eq!(
            git(&path, &["branch", "--show-current"]).unwrap(),
            "fix/started-elsewhere"
        );
        assert_eq!(git(&path, &["rev-parse", "HEAD"]).unwrap(), head);
        assert_eq!(
            git(&path, &["rev-parse", "--abbrev-ref", "@{upstream}"]).unwrap(),
            "origin/fix/started-elsewhere"
        );
        assert_eq!(
            push_branch_of(&path).as_deref(),
            Some("fix/started-elsewhere")
        );
        // origin に PR のブランチが見つからなければ、これまでどおり新しいブランチで始める。
        let missing = WorkHint {
            title: Some("Fix the thing"),
            pr: Some(8),
            guarded: &[],
        };
        let other = workspaces
            .resolve(SessionRole::Work, &work(6), missing)
            .unwrap();
        assert_eq!(
            git(&other, &["branch", "--show-current"]).unwrap(),
            "feature/fix-the-thing"
        );
    }

    #[test]
    fn a_pr_branch_that_is_an_integration_branch_is_not_recorded_for_push() {
        let dir = tempfile::tempdir().unwrap();
        // PR #3 は release（設定の merge 先）からの PR、PR #4 は stable（origin の既定のブランチ）からの
        // PR、PR #5 は heads/main という名前のブランチからの PR。
        let origin = dir.path().join("origin");
        fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "--quiet", "-b", "stable"]).unwrap();
        commit(&origin, "init");
        for (branch, pr) in [("release", 3), ("stable", 4), ("heads/main", 5)] {
            if branch != "stable" {
                git(&origin, &["checkout", "--quiet", "-b", branch]).unwrap();
            }
            commit(&origin, branch);
            let head = git(&origin, &["rev-parse", "HEAD"]).unwrap();
            git(
                &origin,
                &["update-ref", &format!("refs/pull/{pr}/head"), &head],
            )
            .unwrap();
            git(&origin, &["checkout", "--quiet", "stable"]).unwrap();
        }
        let repo = dir.path().join("repo");
        let origin_text = origin.to_str().unwrap();
        let repo_text = repo.to_str().unwrap();
        git(dir.path(), &["clone", "--quiet", origin_text, repo_text]).unwrap();
        // stable を worktree で checkout できるよう、clone の HEAD を外しておく。
        git(&repo, &["checkout", "--quiet", "--detach"]).unwrap();
        let workspaces = Workspaces {
            worktree_root: dir.path().join("worktrees"),
            repos: BTreeMap::from([("o/r".to_string(), repo.clone())]),
            chat_root: dir.path().join("chat"),
            shell: Shell::Local,
            gh_accounts: GhAccounts::default(),
            bases: BTreeMap::from([("O/R".to_string(), "release".to_string())]),
        };
        for (issue, pr, branch) in [(1, 3, "release"), (2, 4, "stable"), (3, 5, "heads/main")] {
            let hint = WorkHint {
                title: Some("Ship it"),
                pr: Some(pr),
                guarded: &[],
            };
            let path = workspaces
                .resolve(SessionRole::Work, &work(issue), hint)
                .unwrap();
            assert_eq!(git(&path, &["branch", "--show-current"]).unwrap(), branch);
            assert_eq!(push_branch_of(&path), None, "{branch}");
        }
    }

    #[test]
    fn a_pr_branch_that_looks_like_an_option_is_not_used() {
        let dir = tempfile::tempdir().unwrap();
        // PR #9 のブランチ名が `-` で始まる origin。
        let origin = dir.path().join("origin");
        fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "--quiet", "-b", "develop"]).unwrap();
        commit(&origin, "init");
        git(&origin, &["checkout", "--quiet", "-b", "side"]).unwrap();
        commit(&origin, "evil");
        let head = git(&origin, &["rev-parse", "HEAD"]).unwrap();
        git(&origin, &["update-ref", "refs/heads/--detach", &head]).unwrap();
        git(&origin, &["update-ref", "refs/pull/9/head", &head]).unwrap();
        git(&origin, &["checkout", "--quiet", "develop"]).unwrap();
        git(&origin, &["branch", "--quiet", "-D", "side"]).unwrap();
        let repo = dir.path().join("repo");
        let origin_text = origin.to_str().unwrap();
        let repo_text = repo.to_str().unwrap();
        git(dir.path(), &["clone", "--quiet", origin_text, repo_text]).unwrap();
        let workspaces = Workspaces {
            worktree_root: dir.path().join("worktrees"),
            repos: BTreeMap::from([("o/r".to_string(), repo.clone())]),
            chat_root: dir.path().join("chat"),
            shell: Shell::Local,
            gh_accounts: GhAccounts::default(),
            bases: BTreeMap::new(),
        };
        let hint = WorkHint {
            title: Some("Fix the thing"),
            pr: Some(9),
            guarded: &[],
        };
        let path = workspaces
            .resolve(SessionRole::Work, &work(5), hint)
            .unwrap();
        // `-` で始まるブランチは使わず、新しいブランチで始める。
        assert_eq!(
            git(&path, &["branch", "--show-current"]).unwrap(),
            "feature/fix-the-thing"
        );
        assert!(!exists(&Shell::Local, &repo, "refs/heads/--detach"));
    }

    #[test]
    fn branch_names_that_look_like_options_are_refused() {
        assert!(check_branch("feature/x").is_ok());
        assert!(check_branch("fix/started-elsewhere").is_ok());
        assert!(check_branch("-b").is_err());
        assert!(check_branch("--detach").is_err());
        assert!(check_branch("").is_err());
        assert!(check_branch("a\nb").is_err());
    }

    #[test]
    fn worktrees_of_same_named_repos_from_two_owners_do_not_collide() {
        let dir = tempfile::tempdir().unwrap();
        let mut workspaces = fixture(dir.path());
        let other = dir.path().join("other");
        fs::create_dir(&other).unwrap();
        git(&other, &["init", "--quiet", "-b", "main"]).unwrap();
        commit(&other, "init");
        add_origin(&other);
        workspaces.repos.insert("x/r".into(), other.clone());
        let ours = workspaces
            .resolve(SessionRole::Work, &work(3), WorkHint::default())
            .unwrap();
        let BindingTarget::Work(mut theirs) = work(3) else {
            unreachable!()
        };
        theirs.repo.owner = "X".into();
        let theirs = workspaces
            .resolve(
                SessionRole::Work,
                &BindingTarget::Work(theirs),
                WorkHint::default(),
            )
            .unwrap();
        assert_eq!(ours, dir.path().join("worktrees/o/r/issue-3"));
        assert_eq!(theirs, dir.path().join("worktrees/x/r/issue-3"));
        assert_eq!(
            common_dir(&Shell::Local, &theirs).unwrap(),
            other.join(".git")
        );
    }

    #[test]
    fn a_worktree_in_the_old_place_is_reused_and_cleaned() {
        let dir = tempfile::tempdir().unwrap();
        let workspaces = fixture(dir.path());
        let repo = &workspaces.repos["O/R"];
        // 前の版が owner なしの場所に作った worktree。
        let legacy = dir.path().join("worktrees/r/issue-4");
        fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        git(
            repo,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                "feature/old",
                legacy.to_str().unwrap(),
            ],
        )
        .unwrap();
        let path = workspaces
            .resolve(SessionRole::Work, &work(4), WorkHint::default())
            .unwrap();
        assert_eq!(path, legacy);
        // 前の Codex が残っているかもしれなければ、この場所も使わせない（#90）。
        let guarded = WorkHint {
            guarded: &[guard_of(&legacy)],
            ..WorkHint::default()
        };
        workspaces
            .resolve(SessionRole::Work, &work(4), guarded)
            .unwrap_err();
        let head = git(&legacy, &["rev-parse", "HEAD"]).unwrap();
        let sweep = workspaces.clean(&[merged(4, &head)], now(vec![]), Duration::ZERO);
        assert_eq!(sweep.removed, vec![legacy.clone()]);
        assert!(!legacy.exists());
    }

    #[test]
    fn new_branches_start_from_the_configured_base_or_the_default_branch() {
        let dir = tempfile::tempdir().unwrap();
        let origin = dir.path().join("origin");
        fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "--quiet", "-b", "main"]).unwrap();
        commit(&origin, "main");
        let main = git(&origin, &["rev-parse", "HEAD"]).unwrap();
        git(&origin, &["checkout", "--quiet", "-b", "develop"]).unwrap();
        commit(&origin, "develop");
        let develop = git(&origin, &["rev-parse", "HEAD"]).unwrap();
        git(&origin, &["checkout", "--quiet", "-b", "next"]).unwrap();
        commit(&origin, "next");
        let next = git(&origin, &["rev-parse", "HEAD"]).unwrap();
        git(&origin, &["checkout", "--quiet", "main"]).unwrap();
        let repo = dir.path().join("repo");
        git(
            dir.path(),
            &[
                "clone",
                "--quiet",
                origin.to_str().unwrap(),
                repo.to_str().unwrap(),
            ],
        )
        .unwrap();
        let mut workspaces = Workspaces {
            worktree_root: dir.path().join("worktrees"),
            repos: BTreeMap::from([("o/r".to_string(), repo.clone())]),
            chat_root: dir.path().join("chat"),
            shell: Shell::Local,
            gh_accounts: GhAccounts::default(),
            bases: BTreeMap::new(),
        };
        // 設定がなければ、origin に develop があっても既定のブランチ（main）から始める。
        let path = workspaces
            .resolve(SessionRole::Work, &work(1), WorkHint::default())
            .unwrap();
        assert_eq!(git(&path, &["rev-parse", "HEAD"]).unwrap(), main);
        assert_ne!(main, develop);
        // 設定の merge 先があれば、そこから始める。
        workspaces.bases.insert("O/R".into(), "next".into());
        let path = workspaces
            .resolve(SessionRole::Work, &work(2), WorkHint::default())
            .unwrap();
        assert_eq!(git(&path, &["rev-parse", "HEAD"]).unwrap(), next);
    }

    /// `repo` の今の枝の一覧（worktree のものも）。
    fn heads(repo: &Path) -> String {
        git(
            repo,
            &["for-each-ref", "--format=%(refname)", "refs/heads/"],
        )
        .unwrap()
    }

    /// merge 先に決めた枝が origin になければ、別の枝から始めずに断る。作業フォルダも枝も作らない（#1610）。
    #[test]
    fn a_configured_base_missing_from_origin_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut workspaces = fixture(dir.path());
        let repo = workspaces.repos["O/R"].clone();
        workspaces.bases.insert("o/r".into(), "next".into());
        let start =
            |issue| workspaces.resolve(SessionRole::Work, &work(issue), WorkHint::default());
        let refused = |issue: u32| {
            let before = heads(&repo);
            let error = start(issue).unwrap_err();
            assert!(error.contains("枝 next が GitHub にない"), "{error}");
            assert!(error.contains("`merge_queue` の `base`"), "{error}");
            assert_eq!(error.failure(), Some(WorkdirFailure::MissingBase));
            let path = dir.path().join(format!("worktrees/o/r/issue-{issue}"));
            assert!(!path.exists());
            assert_eq!(heads(&repo), before);
        };
        refused(1);
        // 枝ができれば始められる。
        git(&repo, &["push", "--quiet", "origin", "develop:next"]).unwrap();
        let path = start(1).unwrap();
        // origin から消えたあとは、手元に前の中身が残っていても、新しくは始めない。
        let origin = repo.with_extension("origin.git");
        git(&origin, &["branch", "--quiet", "-D", "next"]).unwrap();
        assert!(exists(&Shell::Local, &repo, "refs/remotes/origin/next"));
        refused(2);
        // もう作業フォルダのある作業は続けられる。
        assert_eq!(start(1).unwrap(), path);
        // 開いた PR の続きは、その PR の枝から始めるので、merge 先がなくても断らない。
        commit(&repo, "work in progress");
        git(&repo, &["push", "--quiet", "origin", "HEAD:fix/elsewhere"]).unwrap();
        let head = git(&repo, &["rev-parse", "HEAD"]).unwrap();
        git(&origin, &["update-ref", "refs/pull/7/head", &head]).unwrap();
        let hint = |pr| WorkHint {
            pr: Some(pr),
            ..WorkHint::default()
        };
        let path = workspaces
            .resolve(SessionRole::Work, &work(3), hint(7))
            .unwrap();
        assert_eq!(git(&path, &["rev-parse", "HEAD"]).unwrap(), head);
        // PR の枝が見つからなければ新しい枝になるので、断る。
        let error = workspaces
            .resolve(SessionRole::Work, &work(4), hint(8))
            .unwrap_err();
        assert!(error.contains("枝 next が GitHub にない"), "{error}");
    }

    /// origin につながらないことを「枝がない」と取り違えない。手元にあれば今までどおり始め、なければ、
    /// 確かめられないと伝えて断る（#1610）。
    #[test]
    fn an_unreachable_origin_is_not_a_missing_base() {
        let dir = tempfile::tempdir().unwrap();
        let mut workspaces = fixture(dir.path());
        let repo = workspaces.repos["O/R"].clone();
        git(&repo, &["push", "--quiet", "origin", "develop:next"]).unwrap();
        git(&repo, &["fetch", "--quiet", "origin"]).unwrap();
        commit(&repo, "local work");
        fs::remove_dir_all(repo.with_extension("origin.git")).unwrap();
        workspaces.bases.insert("o/r".into(), "next".into());
        let path = workspaces
            .resolve(SessionRole::Work, &work(1), WorkHint::default())
            .unwrap();
        let next = git(&repo, &["rev-parse", "refs/remotes/origin/next"]).unwrap();
        assert_eq!(git(&path, &["rev-parse", "HEAD"]).unwrap(), next);

        workspaces.bases.insert("o/r".into(), "gone".into());
        let before = heads(&repo);
        let error = workspaces
            .resolve(SessionRole::Work, &work(2), WorkHint::default())
            .unwrap_err();
        assert!(
            error.contains("枝 gone があるかを確かめられない"),
            "{error}"
        );
        assert!(!error.contains("GitHub にない"), "{error}");
        assert_eq!(error.failure(), None);
        assert!(!dir.path().join("worktrees/o/r/issue-2").exists());
        assert_eq!(heads(&repo), before);
    }

    /// origin にはあるのに、手元の clone が1つの枝しか取らない設定なら、そう伝えて断る（#1610）。
    #[test]
    fn a_base_that_the_clone_does_not_fetch_is_told_apart() {
        let dir = tempfile::tempdir().unwrap();
        let mut workspaces = fixture(dir.path());
        let repo = workspaces.repos["O/R"].clone();
        let origin = repo.with_extension("origin.git");
        git(&origin, &["branch", "--quiet", "next", "develop"]).unwrap();
        let only = "+refs/heads/develop:refs/remotes/origin/develop";
        git(&repo, &["config", "remote.origin.fetch", only]).unwrap();
        workspaces.bases.insert("o/r".into(), "next".into());
        let error = workspaces
            .resolve(SessionRole::Work, &work(1), WorkHint::default())
            .unwrap_err();
        assert!(
            error.contains("枝 next を手元の clone に取れていない"),
            "{error}"
        );
        assert!(!dir.path().join("worktrees/o/r/issue-1").exists());
    }

    #[test]
    fn a_stale_origin_head_does_not_pick_the_base() {
        let dir = tempfile::tempdir().unwrap();
        let origin = dir.path().join("origin");
        fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "--quiet", "-b", "main"]).unwrap();
        commit(&origin, "main");
        git(&origin, &["checkout", "--quiet", "-b", "trunk"]).unwrap();
        commit(&origin, "trunk");
        let trunk = git(&origin, &["rev-parse", "HEAD"]).unwrap();
        git(&origin, &["checkout", "--quiet", "main"]).unwrap();
        let repo = dir.path().join("repo");
        git(
            dir.path(),
            &[
                "clone",
                "--quiet",
                origin.to_str().unwrap(),
                repo.to_str().unwrap(),
            ],
        )
        .unwrap();
        // clone のあとで origin の既定のブランチが trunk に変わった。手元の origin/HEAD は main のまま。
        git(&origin, &["symbolic-ref", "HEAD", "refs/heads/trunk"]).unwrap();
        // 手元は作業中の別のブランチにいる。
        git(&repo, &["checkout", "--quiet", "-b", "feature/elsewhere"]).unwrap();
        commit(&repo, "local work");
        let workspaces = Workspaces {
            worktree_root: dir.path().join("worktrees"),
            repos: BTreeMap::from([("o/r".to_string(), repo.clone())]),
            chat_root: dir.path().join("chat"),
            shell: Shell::Local,
            gh_accounts: GhAccounts::default(),
            bases: BTreeMap::new(),
        };
        let path = workspaces
            .resolve(SessionRole::Work, &work(1), WorkHint::default())
            .unwrap();
        assert_eq!(git(&path, &["rev-parse", "HEAD"]).unwrap(), trunk);
    }

    #[test]
    fn without_an_origin_base_the_local_head_is_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let origin = dir.path().join("origin");
        fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "--quiet", "-b", "trunk"]).unwrap();
        commit(&origin, "trunk");
        let repo = dir.path().join("repo");
        git(
            dir.path(),
            &[
                "clone",
                "--quiet",
                origin.to_str().unwrap(),
                repo.to_str().unwrap(),
            ],
        )
        .unwrap();
        // origin に届かない（既定のブランチを聞けない）。手元には origin/HEAD（trunk）と HEAD がある
        // が、どちらも使わず、origin/develop も origin/main もないので断る。
        fs::remove_dir_all(&origin).unwrap();
        let workspaces = Workspaces {
            worktree_root: dir.path().join("worktrees"),
            repos: BTreeMap::from([("o/r".to_string(), repo.clone())]),
            chat_root: dir.path().join("chat"),
            shell: Shell::Local,
            gh_accounts: GhAccounts::default(),
            bases: BTreeMap::new(),
        };
        let error = workspaces
            .resolve(SessionRole::Work, &work(1), WorkHint::default())
            .unwrap_err();
        assert!(error.contains("起点が見つからない"), "{error}");
        assert!(!dir.path().join("worktrees/o/r/issue-1").exists());
        // origin に届かなくても、手元に origin/main があればそこから始める。
        let head = git(&repo, &["rev-parse", "HEAD"]).unwrap();
        git(&repo, &["update-ref", "refs/remotes/origin/main", &head]).unwrap();
        let path = workspaces
            .resolve(SessionRole::Work, &work(1), WorkHint::default())
            .unwrap();
        assert_eq!(git(&path, &["rev-parse", "HEAD"]).unwrap(), head);
    }

    #[test]
    fn foreign_folder_and_unknown_repo_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut workspaces = fixture(dir.path());
        fs::create_dir_all(dir.path().join("worktrees/o/r/issue-1")).unwrap();
        let start =
            |issue| workspaces.resolve(SessionRole::Work, &work(issue), WorkHint::default());
        let failure = |issue| start(issue).unwrap_err().failure();
        // git の管理の印がないフォルダは、clone の置き場所が git の中でなければ worktree にならない。
        assert_eq!(failure(1), Some(WorkdirFailure::Worktree));
        // ブランチ名の頭がブランチとしてあると、`feature/…` は作れない。
        let repo = workspaces.repos["O/R"].clone();
        git(&repo, &["branch", "feature"]).unwrap();
        assert_eq!(failure(2), Some(WorkdirFailure::Worktree));
        git(&repo, &["branch", "-D", "feature"]).unwrap();
        // フォルダだけを消すと、登録が残って作れない。
        let path = start(3).unwrap();
        fs::remove_dir_all(path).unwrap();
        assert_eq!(failure(3), Some(WorkdirFailure::Worktree));
        let project = BindingTarget::Project(ProjectId("P1".into()));
        assert!(
            workspaces
                .resolve(SessionRole::Work, &project, WorkHint::default())
                .is_err()
        );
        workspaces.repos.clear();
        assert!(
            workspaces
                .resolve(SessionRole::Work, &work(2), WorkHint::default())
                .is_err()
        );
    }

    #[test]
    fn chat_session_gets_a_folder_outside_the_repository() {
        let dir = tempfile::tempdir().unwrap();
        let workspaces = fixture(dir.path());
        let target = BindingTarget::Project(ProjectId("../x".into()));
        let path = workspaces
            .resolve(SessionRole::Chat, &target, WorkHint::default())
            .unwrap();
        assert_eq!(path.parent(), Some(dir.path().join("chat").as_path()));
        assert!(path.is_dir());
    }

    #[test]
    fn work_session_on_another_device_is_prepared_over_ssh() {
        let dir = tempfile::tempdir().unwrap();
        let mut workspaces = fixture(dir.path());
        workspaces.shell = Shell::Ssh {
            program: fake_ssh(dir.path()),
            destination: "user@mac".into(),
            keys: SshKeys::default(),
        };
        let path = workspaces
            .resolve(
                SessionRole::Work,
                &work(7),
                WorkHint {
                    title: Some("Mac で動かす"),
                    pr: None,
                    guarded: &[],
                },
            )
            .unwrap();
        assert_eq!(path, dir.path().join("worktrees/o/r/issue-7"));
        assert_eq!(
            git(&path, &["branch", "--show-current"]).unwrap(),
            "feature/mac"
        );
        // 2回目は同じ worktree を返す（ssh で `test -e` と `git rev-parse` を確かめる）。
        let again = workspaces.resolve(SessionRole::Work, &work(7), WorkHint::default());
        assert_eq!(again, Ok(path));
        let args = fs::read_to_string(dir.path().join("ssh-args")).unwrap();
        assert!(args.contains("user@mac\n--\n"), "{args}");
        assert!(args.contains("BatchMode=yes"), "{args}");
        // 会話用のフォルダは別の端末に作らない。
        let project = BindingTarget::Project(ProjectId("P1".into()));
        assert!(
            workspaces
                .resolve(SessionRole::Chat, &project, WorkHint::default())
                .is_err()
        );
    }

    #[test]
    fn unreachable_device_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let mut workspaces = fixture(dir.path());
        let ssh = dir.path().join("down-ssh");
        write_script(&ssh, "#!/bin/sh\necho 'connection refused' >&2\nexit 255\n");
        workspaces.shell = Shell::Ssh {
            program: ssh,
            destination: "user@mac".into(),
            keys: SshKeys::default(),
        };
        let error = workspaces
            .resolve(SessionRole::Work, &work(8), WorkHint::default())
            .unwrap_err();
        assert!(error.contains("SSH でつながらない"), "{error}");
    }

    #[test]
    fn slug_drops_numbers_and_japanese() {
        assert_eq!(slug("段1の結線 #65"), "deck-work");
        assert_eq!(slug("deck-ui: Add WASM build 2"), "deck-ui-add-wasm");
    }
}
