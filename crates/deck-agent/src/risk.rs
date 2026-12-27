//! 権限の確認（stream-json の `can_use_tool`）を、リスクの段階（[`RiskTier`]）に分ける。
//!
//! 分け方は慎重にする。読むだけ・元に戻せると言い切れる操作だけを下の段階にし、分からない操作は
//! いつも `irreversible` にする。作業フォルダは他人の PR のブランチから作ることもあるので、中の
//! ファイルとシンボリックリンクは悪意のある人が置いたものとして扱う（`auto` にした段階でも安全に保つ）。
//!
//! - `read`：作業フォルダの中を読む `Read`・`Glob`・`Grep`・`LS`・`NotebookRead`、`BashOutput`、
//!   ごく狭い読み取りだけの Bash（[`classify_bash`]）。
//! - `reversible_write`：作業フォルダの中の `Edit`・`MultiEdit`・`Write`・`NotebookEdit`（あとで勝手に
//!   動くものや権限を変えるもの（[`is_protected`]）は除く）と `TodoWrite`、セッションの自分のブランチ
//!   だけを origin へ push する決まった形の `git push`（[`classify_bash`]）。
//! - `irreversible`：ほかのすべて。Bash の大半、`WebFetch`・`WebSearch`（URL や検索語に中身を載せて
//!   外へ送れる）、MCP の道具、`ExitPlanMode`、作業フォルダの外のパス、絶対パスでないパス（`~` で
//!   始まるもの・相対パス）、CLI が作業フォルダの外として止めた操作（`blocked_path`）、別の端末で動く
//!   セッションのパスを持つ操作（リンクの先を確かめられない）。
//!
//! 確かめてから CLI が実際に触るまでの間にリンクを差し替えられること（TOCTOU）は防げない。

use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use deck_api::RiskTier;
use serde_json::Value;

/// リスクの段階ごとに、権限の確認をどう扱うか。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TierAction {
    /// 利用者に聞かずに許可する。`irreversible` には使えない。
    Auto,
    /// 判断待ちを出して利用者に聞く（今までの動き）。
    #[default]
    Ask,
    /// 利用者に聞かずに断る。
    Deny,
}

/// `auto` を効かせる CLI の権限のモード。ほかのモード（`auto`・`bypassPermissions`・`plan` など）では、
/// Deck に届く確認は CLI がすでに危ないと見たものか、届き方の前提が違うので、`auto` は `ask` として扱う。
pub const AUTO_PERMISSION_MODES: [&str; 2] = ["default", "acceptEdits"];

/// CLI の権限のモードで、`auto` を効かせてよいか。モードが分からなければ効かせない。
pub fn auto_allowed_in(permission_mode: Option<&str>) -> bool {
    permission_mode.is_some_and(|mode| AUTO_PERMISSION_MODES.contains(&mode))
}

/// リスクの段階ごとの扱い（設定の `risk_policy`）。既定はすべて `ask` で、今までと同じに聞く。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RiskPolicy {
    pub read: TierAction,
    pub reversible_write: TierAction,
    pub irreversible: TierAction,
}

impl RiskPolicy {
    /// `tier` の扱い。`irreversible` を `auto` にした値が紛れ込んでも、聞く（`ask`）にする。
    pub fn action(&self, tier: RiskTier) -> TierAction {
        match tier {
            RiskTier::Read => self.read,
            RiskTier::ReversibleWrite => self.reversible_write,
            RiskTier::Irreversible => match self.irreversible {
                TierAction::Auto => TierAction::Ask,
                other => other,
            },
        }
    }

    /// CLI の権限のモードが `permission_mode` のときの `tier` の扱い。[`AUTO_PERMISSION_MODES`] でない
    /// モード（分からないときも）では、`auto` を `ask` にする。`deny` はどのモードでも効く。
    pub fn action_in(&self, tier: RiskTier, permission_mode: Option<&str>) -> TierAction {
        match self.action(tier) {
            TierAction::Auto if !auto_allowed_in(permission_mode) => TierAction::Ask,
            other => other,
        }
    }

    /// `auto` の段階があるか。
    pub fn has_auto(&self) -> bool {
        [self.read, self.reversible_write].contains(&TierAction::Auto)
    }
}

/// 作業フォルダ。パスを持つ操作が、この中を指すかを確かめる。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    root: PathBuf,
    /// シンボリックリンクをたどって、実際の場所も中にあるかを確かめる（サービスの PC のフォルダ）。
    follow_links: bool,
    /// セッションの自分のブランチ（Deck が作業のために用意して記録したブランチで、起動したときにも
    /// 作業フォルダで checkout されていたもの。[`launch_push_branch`]）。このブランチだけを push する
    /// 決まった形の `git push` を `reversible_write` にする。ないときは `None`（push はいつも
    /// `irreversible`）。
    branch: Option<String>,
    /// ひらがな・カタカナ・漢字の名前も、普通の名前とみなす。
    japanese: bool,
}

/// git の操作で、まとめて扱われるものの範囲。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sweep {
    /// もう `git add` してあるもの（`git commit`）。
    Staged,
    /// 追跡しているものの変更まで（`git add -u`・`git commit -a`）。
    Tracked,
    /// 追跡も無視もしていないものまで（`git add -A`）。
    Everything,
}

/// 作業フォルダの中を指すパスの、作業フォルダからの相対パス。
struct Inside {
    /// 字面のパス（`.` を除いたもの）。
    literal: PathBuf,
    /// リンクをたどった実際の場所。字面だけで確かめるときは `None`。
    real: Option<PathBuf>,
}

impl Worktree {
    /// サービスの PC の作業フォルダ。リンクの先も確かめる。自分のブランチはない。
    pub fn local(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            follow_links: true,
            branch: None,
            japanese: false,
        }
    }

    /// 起動するセッションのサービスの PC の作業フォルダ。自分のブランチは、Deck が記録して起動の設定で
    /// 渡したブランチ `push_branch` が、今 checkout されているものと同じときだけ持つ
    /// （[`launch_push_branch`]。作業フォルダの今のブランチを読み直して決めることはしない）。
    pub fn launched(root: impl Into<PathBuf>, push_branch: Option<&str>) -> Self {
        let root = root.into();
        let branch = launch_push_branch(push_branch, &root);
        Self {
            root,
            follow_links: true,
            branch,
            japanese: false,
        }
    }

    /// パスの字面だけで確かめる（テスト用）。自分のブランチはない。
    pub fn lexical(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            follow_links: false,
            branch: None,
            japanese: false,
        }
    }

    /// 自分のブランチを `branch` にする（テスト用）。[`is_own_branch_name`] に通らない名前なら
    /// 自分のブランチはない。字面だけで確かめる作業フォルダでは、今のブランチもこれとみなす。
    pub fn with_branch(mut self, branch: &str) -> Self {
        self.branch = is_own_branch_name(branch).then(|| branch.to_string());
        self
    }

    /// ひらがな・カタカナ・漢字のファイルの名前を受ける（#810 の決まりを入れた企画だけ）。見かけの同じ
    /// 別の文字で、守る名前を隠すことはできない（守る名前はどれも ASCII）。
    pub fn with_japanese_names(mut self) -> Self {
        self.japanese = true;
        self
    }

    /// セッションの自分のブランチ。
    pub fn branch(&self) -> Option<&str> {
        self.branch.as_deref()
    }

    /// 今 checkout されているブランチ。セッションは `git checkout`・`git switch` でブランチを移れるので、
    /// `HEAD` を push する形はそのたびに読み直す。字面だけで確かめるときは自分のブランチとみなす。
    pub(crate) fn current_branch(&self) -> Option<String> {
        if self.follow_links {
            head_branch(&self.root)
        } else {
            self.branch.clone()
        }
    }

    /// `path` が作業フォルダ（そのものを含む）の中か。相対パスは作業フォルダから読む（パスを持つ道具は
    /// 呼ぶ側で絶対パスに限る）。`..` を含むパス、`~` で始まるパス、作業フォルダより下に変わった名前
    /// （[`is_odd_name`]）を含むパスは、字面で中に見えても断る。リンクをたどるときは、実際の場所も
    /// 中にあり、たどれないリンク（先のないリンクを含む）がないときだけ中とする。
    pub fn contains(&self, path: &str) -> bool {
        self.locate(path).is_some()
    }

    /// 作業フォルダの中で、書いても元に戻せる場所か。字面と、リンクをたどった実際の場所の両方で、
    /// 作業フォルダより下に [`is_protected`] な名前がないときだけ。
    pub fn writable(&self, path: &str) -> bool {
        self.locate(path).is_some_and(|inside| {
            !is_protected(&inside.literal)
                && inside.real.as_deref().is_none_or(|r| !is_protected(r))
        })
    }

    /// 作業フォルダの中の `path` の、作業フォルダからの相対の道のり。中でなければ `None`。
    pub(crate) fn relative(&self, path: &str) -> Option<PathBuf> {
        self.locate(path).map(|inside| inside.literal)
    }

    /// 作業フォルダの中の `path` が、今あるフォルダか。字面だけで確かめるときは、いつもあるとみなす。
    pub(crate) fn is_dir(&self, path: &str) -> bool {
        self.contains(path) && (!self.follow_links || self.root.join(path).is_dir())
    }

    /// `path` に何もないと分かっているか（先のないリンクはあるとみなす）。
    pub(crate) fn is_missing(&self, path: &str) -> bool {
        self.follow_links && self.on_disk(path).is_none()
    }

    /// 作業フォルダの中の `path` が、今あるファイルか。字面だけで確かめるときは、いつもあるとみなす。
    pub(crate) fn is_file(&self, path: &str) -> bool {
        self.contains(path) && (!self.follow_links || self.root.join(path).is_file())
    }

    /// 絶対パスの、作業フォルダより下の部分。作業フォルダで始まらなければそのまま（字面だけで見る）。
    pub(crate) fn inside_text<'a>(&self, path: &'a str) -> &'a str {
        self.root
            .to_str()
            .and_then(|root| path.strip_prefix(root))
            .filter(|rest| rest.is_empty() || rest.starts_with('/'))
            .unwrap_or(path)
    }

    /// 今いる場所 `cwd`（作業フォルダからの相対の道のり）で git を動かすと、この作業フォルダのものとして
    /// 動くか。途中のフォルダに別の `.git` か、git のフォルダに見えるもの（`HEAD`）があると、
    /// その中の設定（動かすプログラムを書ける）が使われる。
    pub(crate) fn owns_git_at(&self, cwd: &Path) -> bool {
        if !self.follow_links {
            return true;
        }
        // git は実際の場所の親をたどるので、リンクで入ったときは、字面の道のりと両方を見る。
        let Some(real) = cwd
            .to_str()
            .and_then(|cwd| self.real_relative(if cwd.is_empty() { "." } else { cwd }))
        else {
            return false;
        };
        // `HEAD` があれば、先のないリンクでも、`objects` が別の場所（`commondir`）でも、git のフォルダに
        // なりうる。
        let bare = |dir: &Path| dir.join("HEAD").symlink_metadata().is_ok();
        !bare(&self.root)
            && [cwd, real.as_path()].into_iter().all(|path| {
                let mut dir = self.root.clone();
                path.components().all(|part| {
                    dir.push(part);
                    dir.join(".git").symlink_metadata().is_err() && !bare(&dir)
                })
            })
    }

    /// `git worktree add` で作ったフォルダの、元の clone。元の clone そのものなら `None`。
    pub(crate) fn main_clone(&self) -> Option<PathBuf> {
        if !self.follow_links {
            return None;
        }
        let git = git_dir(&self.root)?;
        let common = std::fs::read_to_string(git.join("commondir")).ok()?;
        let common = git.join(common.trim()).canonicalize().ok()?;
        common.parent().map(Path::to_path_buf)
    }

    /// 作業フォルダの場所。
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    /// この PC のフォルダとして確かめるか（字面だけでなく）。
    pub(crate) fn on_this_machine(&self) -> bool {
        self.follow_links
    }

    /// `git worktree add` で作ったフォルダの、作業フォルダの外にある共通の git のフォルダ。`.git` が
    /// 作業フォルダの中にあれば `None`。
    pub(crate) fn shared_git_dir(&self) -> Option<PathBuf> {
        if !self.follow_links {
            return None;
        }
        let git = git_dir(&self.root)?;
        let common = std::fs::read_to_string(git.join("commondir")).ok()?;
        normalize(&git.join(common.trim()))
    }

    /// origin の URL（小文字）。git の設定のファイルを読む。分からなければ `None`。
    fn origin_url(&self) -> Option<String> {
        if !self.follow_links {
            return None;
        }
        let git = git_dir(&self.root)?;
        // `git worktree add` で作ったフォルダの設定は、共通の git のフォルダにある。
        let common = match std::fs::read_to_string(git.join("commondir")) {
            Ok(common) => git.join(common.trim()),
            Err(_) => git,
        };
        let config = std::fs::read_to_string(common.join("config")).ok()?;
        config
            .lines()
            .map(str::trim)
            .skip_while(|line| *line != "[remote \"origin\"]")
            .skip(1)
            .take_while(|line| !line.starts_with('['))
            .find_map(|line| line.strip_prefix("url")?.trim_start().strip_prefix('='))
            .map(|url| url.trim().to_ascii_lowercase())
    }

    /// origin のリポジトリ（`owner/name`、小文字）。分からなければ `None`。
    pub(crate) fn origin_repo(&self) -> Option<String> {
        let url = self.origin_url()?;
        let mut parts = url
            .trim_end_matches('/')
            .trim_end_matches(".git")
            .rsplit(['/', ':']);
        let (name, owner) = (parts.next()?, parts.next()?);
        (!name.is_empty() && !owner.is_empty()).then(|| format!("{owner}/{name}"))
    }

    /// `path` の、リンクをたどった実際の場所の、作業フォルダからの相対の道のり。中でないとき、字面だけで
    /// 確かめるときは `None`。
    pub(crate) fn real_relative(&self, path: &str) -> Option<PathBuf> {
        self.locate(path)?.real
    }

    /// `path`（絶対パスか、作業フォルダからの道のり）に今あるもの。字面だけで確かめるときは `None`。
    pub(crate) fn on_disk(&self, path: &str) -> Option<PathBuf> {
        let full = self.root.join(path);
        (self.follow_links && full.symlink_metadata().is_ok()).then_some(full)
    }

    /// 作業フォルダで、git を読み取りだけに使う。設定に書かれた見張りのプログラムは動かさない。失敗すれば
    /// `None`。
    pub(crate) fn git(&self, args: &[&str]) -> Option<String> {
        self.git_raw(&[&["--literal-pathspecs"], args].concat())
    }

    /// git が `path`（作業フォルダからの道のり。フォルダなら最後に `/`）を無視しているか。
    /// `check-ignore` は `--literal-pathspecs` を受けないので、`path` に `*` などを含めない。
    pub(crate) fn ignores(&self, path: &str) -> bool {
        self.git_raw(&["check-ignore", "--quiet", "--", path])
            .is_some()
    }

    fn git_raw(&self, args: &[&str]) -> Option<String> {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&self.root)
            // `log.showRoot=false` だと、最初の commit の変更が出ない。
            .args(["-c", "core.fsmonitor=false", "-c", "log.showRoot=true"])
            .args(args)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|output| output.status.success())?;
        String::from_utf8(output.stdout).ok()
    }

    /// 作業フォルダの下の `dir`（作業フォルダからの道のり）の中の、`sweep` でまとめて扱われるファイル。
    /// git で調べられなければ `None`。
    pub(crate) fn swept_files(&self, dir: &str, sweep: Sweep) -> Option<Vec<String>> {
        if !self.follow_links {
            return Some(Vec::new());
        }
        let dir = if dir.is_empty() { "." } else { dir };
        const STAGED: &[&str] = &[
            "diff",
            "--cached",
            "--name-only",
            "--no-renames",
            "--no-ext-diff",
            "--diff-filter=d",
            "-z",
        ];
        const MODIFIED: &[&str] = &["ls-files", "-z", "--modified"];
        const OTHERS: &[&str] = &["ls-files", "-z", "--others", "--exclude-standard"];
        let lists: &[&[&str]] = match sweep {
            Sweep::Staged => &[STAGED],
            Sweep::Tracked => &[STAGED, MODIFIED],
            Sweep::Everything => &[STAGED, MODIFIED, OTHERS],
        };
        let mut names = Vec::new();
        for list in lists {
            let text = self.git(&[list, &["--", dir][..]].concat())?;
            names.extend(text.split_terminator('\0').map(String::from));
        }
        Some(names)
    }

    /// 効いている git の設定（名前は小文字）。字面だけで確かめるときは空。調べられなければ `None`。
    pub(crate) fn git_config(&self) -> Option<Vec<(String, String)>> {
        if !self.follow_links {
            return Some(Vec::new());
        }
        let text = self.git(&["config", "--list", "-z"])?;
        let mut config: Vec<(String, String)> = text
            .split_terminator('\0')
            .map(|entry| {
                let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
                // 場所の値は、git が `~/` をホームに直して使う。
                let value = match (value.strip_prefix("~/"), std::env::var("HOME")) {
                    (Some(rest), Ok(home)) => format!("{home}/{rest}"),
                    _ => value.to_string(),
                };
                (key.to_ascii_lowercase(), value)
            })
            .collect();
        // `docs/../hooks` やリンクごしの場所は、実際の場所でも見られるように足す。
        let real: Vec<(String, String)> = config
            .iter()
            .filter(|(key, _)| ["core.hookspath", "core.excludesfile"].contains(&key.as_str()))
            .filter_map(|(key, value)| {
                let root = std::fs::canonicalize(&self.root).ok()?;
                let real = real_path(&self.root.join(value))?;
                let inside = self.root.join(real.strip_prefix(root).ok()?);
                Some((key.clone(), inside.to_str()?.to_string()))
            })
            .collect();
        config.extend(real);
        Some(config)
    }

    /// commit `rev` が変えたファイル。見つからなければ `None`。
    pub(crate) fn commit_files(&self, rev: &str) -> Option<Vec<String>> {
        if !self.follow_links {
            return Some(Vec::new());
        }
        if rev.starts_with('-') {
            return None;
        }
        let text = self.git(&[
            "show",
            "--first-parent",
            "-m",
            "--name-only",
            "--format=",
            "--no-renames",
            "--no-ext-diff",
            "-z",
            rev,
            "--",
        ])?;
        Some(text.split_terminator('\0').map(String::from).collect())
    }

    /// 控え（stash）の `number` 番めが、ブランチ `branch` で作ったものか。控えは、同じリポジトリの
    /// ほかの作業フォルダのものも並ぶ。
    pub(crate) fn stashed_on(&self, number: usize, branch: &str) -> bool {
        !self.follow_links
            || self
                .git(&["stash", "list", "--format=%gs"])
                .is_some_and(|list| {
                    list.lines().nth(number).is_some_and(|title| {
                        title
                            .strip_prefix("WIP on ")
                            .or_else(|| title.strip_prefix("On "))
                            .and_then(|rest| rest.strip_prefix(branch))
                            .is_some_and(|rest| rest.starts_with(':'))
                    })
                })
    }

    /// `cwd`（作業フォルダからの道のり）から上へ、作業フォルダの直下までのどこかに、`names` のファイルが
    /// あるか。道具は手順のファイルを上へ探すので、ないと作業フォルダの外のものが動く。
    pub(crate) fn has_above(&self, cwd: &Path, names: &[&str]) -> bool {
        self.found_above(cwd, names).is_some()
    }

    /// [`Self::has_above`] の、いちばん近いファイルの中身。字面だけで確かめるときは空。
    pub(crate) fn found_above(&self, cwd: &Path, names: &[&str]) -> Option<String> {
        if !self.follow_links {
            return Some(String::new());
        }
        // 道具は、リンクをたどった実際の場所から上へ探す。
        let cwd = match cwd.to_str()? {
            "" => PathBuf::new(),
            cwd => self.real_relative(cwd)?,
        };
        cwd.ancestors()
            .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
            .filter(|path| path.to_str().is_some_and(|path| self.contains(path)))
            .find_map(|path| read_small(&self.root.join(path)))
    }

    /// 作業フォルダより上のフォルダに、`names` のファイルがあるか。
    pub(crate) fn has_outside_above(&self, names: &[&str]) -> bool {
        self.follow_links
            && self.root.canonicalize().map_or(true, |root| {
                root.ancestors()
                    .skip(1)
                    .any(|dir| names.iter().any(|name| dir.join(name).exists()))
            })
    }

    fn locate(&self, path: &str) -> Option<Inside> {
        if path.is_empty() || path.starts_with('~') {
            return None;
        }
        let root = normalize(&self.root)?;
        if !root.is_absolute() {
            return None;
        }
        let target = normalize(&root.join(path))?;
        let literal = target.strip_prefix(&root).ok()?.to_path_buf();
        if has_odd_name(&literal, self.japanese) {
            return None;
        }
        if !self.follow_links {
            return Some(Inside {
                literal,
                real: None,
            });
        }
        let real_root = std::fs::canonicalize(&root).ok()?;
        let real = real_path(&target)?;
        let real = real.strip_prefix(&real_root).ok()?.to_path_buf();
        if has_odd_name(&real, self.japanese) {
            return None;
        }
        Some(Inside {
            literal,
            real: Some(real),
        })
    }
}

/// 設定や手順のファイルの中身。ふつうのファイルでないもの（読むと止まる FIFO など）と、大きすぎるものは
/// ないとみなす。
fn read_small(path: &Path) -> Option<String> {
    const MAX_BYTES: u64 = 1 << 20;
    let meta = path.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// 自分のブランチにしない名前（大文字と小文字を区別しない）。統合ブランチ（develop・main など）は、
/// PR のブランチとして作業フォルダに checkout されていても（develop から main への PR など）、聞かずに
/// push させない。
pub const PROTECTED_BRANCHES: [&str; 5] = ["develop", "main", "master", "trunk", "head"];

/// 自分のブランチの名前の長さの上限。
const MAX_BRANCH: usize = 100;

/// 最初の `/` までがこれなら自分のブランチにしない（大文字と小文字を区別しない）。git は push の
/// refspec の `heads/develop`・`refs/heads/main` を、origin の develop・main と読む（`refs/<名前>`、
/// `refs/heads/<名前>` などの順に探す）ので、名前を書いた push の許可が統合ブランチに届いてしまう。
const REF_NAMESPACES: [&str; 4] = ["refs", "heads", "tags", "remotes"];

/// 自分のブランチにしてよい名前か。ASCII の英数字と `-` `_` `.` `/` だけで、`-` `/` `.` で始まらず、
/// `/` `.` で終わらず、`..`・`//` を含まず、`.lock` で終わらず、[`PROTECTED_BRANCHES`] でなく、最初の
/// `/` までが [`REF_NAMESPACES`] でないもの。
pub fn is_own_branch_name(branch: &str) -> bool {
    !branch.is_empty()
        && branch.len() <= MAX_BRANCH
        && branch
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./".contains(c))
        && !branch.starts_with(['-', '/', '.'])
        && !branch.ends_with(['/', '.'])
        && !branch.contains("..")
        && !branch.contains("//")
        && !branch.ends_with(".lock")
        && !PROTECTED_BRANCHES
            .iter()
            .any(|protected| branch.eq_ignore_ascii_case(protected))
        && !branch.split('/').next().is_some_and(|first| {
            REF_NAMESPACES
                .iter()
                .any(|namespace| first.eq_ignore_ascii_case(namespace))
        })
}

/// 作業フォルダ `root` の git のフォルダ。`.git` がフォルダ（clone そのもの）ならそれ、`gitdir:` を
/// 書いたファイル（`git worktree add` で作ったもの）ならその先。`.git` がリンクのとき、読めないときは
/// `None`。
pub fn git_dir(root: &Path) -> Option<PathBuf> {
    let dot_git = root.join(".git");
    let metadata = std::fs::symlink_metadata(&dot_git).ok()?;
    if metadata.is_dir() {
        Some(dot_git)
    } else if metadata.is_file() {
        let text = std::fs::read_to_string(&dot_git).ok()?;
        let dir = Path::new(text.strip_prefix("gitdir:")?.trim());
        Some(if dir.is_absolute() {
            dir.to_path_buf()
        } else {
            root.join(dir)
        })
    } else {
        None
    }
}

/// 作業フォルダ `root` で今 checkout されているブランチの名前（`HEAD` が `refs/heads/` を指すとき）。
/// git のフォルダは [`git_dir`] で探す。detached HEAD のとき、読めないときは `None`。
pub(crate) fn head_branch(root: &Path) -> Option<String> {
    let head = std::fs::read_to_string(git_dir(root)?.join("HEAD")).ok()?;
    let branch = head
        .trim_end_matches('\n')
        .strip_prefix("ref: refs/heads/")?;
    Some(branch.to_string())
}

/// 起動するセッションの自分のブランチ。Deck が作業のために用意して記録したブランチ `push_branch`
/// （起動の設定の [`crate::LaunchSpec::push_branch`]）が、自分のブランチにしてよい名前
/// （[`is_own_branch_name`]）で、作業フォルダ `root` で今 checkout されているブランチと同じときだけ。
/// セッションが `git checkout -b` で作ったブランチは記録にないので、再開しても自分のブランチにならない。
/// 記録のブランチから移ったまま再開したセッションも、自分のブランチを持たない。
pub fn launch_push_branch(push_branch: Option<&str>, root: &Path) -> Option<String> {
    let branch = push_branch.filter(|branch| is_own_branch_name(branch))?;
    (head_branch(root).as_deref() == Some(branch)).then(|| branch.to_string())
}

/// 作業用のセッションに確認なしで許す、自分のブランチ `branch` を origin へ push するコマンド（CLI の
/// 許可の規則。完全一致で、ほかの引数を足したものには効かない）。どれも元のブランチの名前を書くので、
/// 今どのブランチを checkout しているかによらず、`branch` だけを同じ名前で push する。force の push は
/// 先頭の `+` か旗が要るので入らない。`HEAD` を push する形は checkout しだいで別のブランチになるので
/// 入れない（Deck に届いた確認で [`classify_bash`] が今のブランチを読んで分ける）。
pub fn own_push_rules(branch: &str) -> Vec<String> {
    if !is_own_branch_name(branch) {
        return Vec::new();
    }
    ["", "-u ", "--set-upstream "]
        .iter()
        .map(|flag| format!("Bash(git push {flag}origin {branch})"))
        .collect()
}

/// `.` を除き、`..` があれば `None` にする。
fn normalize(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => return None,
            other => out.push(other),
        }
    }
    Some(out)
}

/// まだないファイルも含めて、リンクをたどった実際の場所。いちばん近いある場所までをたどり、残りを
/// つなぐ。親へさかのぼるのは、その項目が本当にないとき（`NotFound`）だけ。項目はあるのにたどれない
/// とき（先のないリンク、ファイルの下のパス、読めないフォルダなど）は `None`（外とみなす）。
fn real_path(path: &Path) -> Option<PathBuf> {
    let mut existing = path.to_path_buf();
    let mut rest = Vec::new();
    loop {
        if let Ok(real) = std::fs::canonicalize(&existing) {
            let mut out = real;
            out.extend(rest.iter().rev());
            return Some(out);
        }
        match std::fs::symlink_metadata(&existing) {
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            _ => return None,
        }
        rest.push(existing.file_name()?.to_os_string());
        existing = existing.parent()?.to_path_buf();
    }
}

/// 変わった名前。ASCII でない文字・制御文字を含むもの、`~`（Windows の短い名前）・`:`・`\` を含む
/// もの、`.` か空白で終わるもの（Windows では落とされて別の名前と同じになる）。見かけと実際に開く
/// ものがずれうるので、`auto` の段階には入れない。
fn is_odd_name(name: &OsStr, japanese: bool) -> bool {
    let Some(name) = name.to_str() else {
        return true;
    };
    name.chars().any(|c| {
        !(c.is_ascii() || japanese && is_japanese(c)) || c.is_ascii_control() || "~:\\".contains(c)
    }) || name.ends_with(['.', ' '])
}

/// ひらがな・カタカナ・漢字と、名前によく使う記号。
fn is_japanese(c: char) -> bool {
    matches!(c, '\u{3001}'..='\u{3002}' | '\u{3005}' | '\u{300c}'..='\u{300f}' | '\u{3010}'..='\u{3011}'
 | '\u{301c}' | '\u{3041}'..='\u{3096}' | '\u{3099}'..='\u{309a}' | '\u{30a1}'..='\u{30fc}'
 | '\u{4e00}'..='\u{9fff}' | '\u{ff01}' | '\u{ff08}'..='\u{ff09}' | '\u{ff10}'..='\u{ff19}'
 | '\u{ff1f}' | '\u{ff5e}')
}

fn has_odd_name(relative: &Path, japanese: bool) -> bool {
    relative.components().any(|component| match component {
        Component::Normal(name) => is_odd_name(name, japanese),
        _ => true,
    })
}

/// 書き込むと、あとで勝手に動くもの（git のフック・設定、CI、ビルドの手順、パッケージの scripts、
/// direnv・`.env`、エディタ・開発コンテナの設定）や、エージェントの権限・指示を変えるもの（Claude Code
/// の設定と CLAUDE.md、MCP の設定）の名前。パスのどこかにこの名前があれば、書き込みは `irreversible`。
/// 大文字と小文字を区別しない書き込み先があるので、区別せずに比べる。
const PROTECTED_NAMES: [&str; 31] = [
    ".git",
    ".claude",
    ".mcp.json",
    ".envrc",
    ".vscode",
    ".github",
    ".husky",
    ".githooks",
    "lefthook.yml",
    "lefthook.yaml",
    ".pre-commit-config.yaml",
    ".cargo",
    "build.rs",
    "rust-toolchain",
    "rust-toolchain.toml",
    "package.json",
    "makefile",
    "gnumakefile",
    "justfile",
    ".devcontainer",
    ".idea",
    ".zed",
    "claude.md",
    "claude.local.md",
    ".gitattributes",
    ".gitmodules",
    ".env",
    ".npmrc",
    "pyproject.toml",
    "setup.py",
    "dockerfile",
];

/// この名前で始まるもの（`.env.local`・`.yarnrc.yml`・`Dockerfile.dev` など）も守る。
const PROTECTED_PREFIXES: [&str; 3] = [".env.", ".yarnrc", "dockerfile."];

/// 書き込む先のファイルの名前がこれなら守る。git のフォルダの中の `HEAD`・`config` に見えるものを
/// 作らせない（どのフォルダが git のフォルダに見えるかは確かめにくいので、深さによらず断る）。
const PROTECTED_FILE_NAMES: [&str; 2] = ["head", "config"];

fn is_protected_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    PROTECTED_NAMES.contains(&name.as_str())
        || PROTECTED_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
        || (name.starts_with("docker-compose") && name.ends_with(".yml"))
        || (name.starts_with("docker-compose") && name.ends_with(".yaml"))
}

/// 作業フォルダからの相対パス `relative` に、書き込みを守る名前があるか。
pub fn is_protected(relative: &Path) -> bool {
    let names: Vec<String> = relative
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    names.iter().any(|name| is_protected_name(name))
        || names
            .last()
            .is_some_and(|name| PROTECTED_FILE_NAMES.contains(&name.to_ascii_lowercase().as_str()))
}

/// パスを持つ道具が使えるパス。絶対パスだけで、`~` で始まるもの・相対パスは CLI の解き方（ホーム、
/// 今のフォルダ）しだいで指す先が変わるので受けない。
fn absolute(path: &str) -> Option<&str> {
    (!path.starts_with('~') && Path::new(path).is_absolute()).then_some(path)
}

/// `Glob` の `pattern`・`Grep` の `glob` が作業フォルダの外を指しえないか。`/`・`~` で始まるもの、
/// `..` を含むものは受けない。
fn safe_pattern(pattern: &str) -> bool {
    !pattern.starts_with(['/', '~']) && !pattern.contains("..")
}

/// 権限の確認1件の段階。`worktree` が `None`（別の端末で動くセッションなど、場所を確かめられない）
/// なら、パスを持つ操作はすべて `irreversible`。CLI が作業フォルダの外として止めた操作（`blocked_path`）
/// も `irreversible`。
pub fn classify_tool(
    tool_name: &str,
    input: &Value,
    blocked_path: Option<&str>,
    worktree: Option<&Worktree>,
) -> RiskTier {
    if blocked_path.is_some() {
        return RiskTier::Irreversible;
    }
    let Some(worktree) = worktree else {
        return match tool_name {
            "BashOutput" => RiskTier::Read,
            "TodoWrite" => RiskTier::ReversibleWrite,
            _ => RiskTier::Irreversible,
        };
    };
    // 絶対パスの欄。欄がないか、文字列でないか、絶対パスでなければ `None`。
    let path = |key: &str| input.get(key).and_then(Value::as_str).and_then(absolute);
    let inside = |key: &str| path(key).is_some_and(|path| worktree.contains(path));
    let writable = |key: &str| path(key).is_some_and(|path| worktree.writable(path));
    // 省ける場所の欄（`Glob`・`Grep` の `path`）。省けば作業フォルダ。
    let inside_or_default = |key: &str| match input.get(key) {
        None | Some(Value::Null) => true,
        Some(_) => inside(key),
    };
    // 省けるパターンの欄。省けば構わない。
    let pattern_ok = |key: &str| match input.get(key) {
        None | Some(Value::Null) => true,
        Some(Value::String(pattern)) => safe_pattern(pattern),
        Some(_) => false,
    };
    let tier = |ok: bool, tier: RiskTier| if ok { tier } else { RiskTier::Irreversible };
    match tool_name {
        "Read" => tier(inside("file_path"), RiskTier::Read),
        "NotebookRead" => tier(inside("notebook_path"), RiskTier::Read),
        "LS" => tier(inside("path"), RiskTier::Read),
        "Glob" => tier(
            inside_or_default("path")
                && input.get("pattern").is_some_and(Value::is_string)
                && pattern_ok("pattern"),
            RiskTier::Read,
        ),
        "Grep" => tier(
            inside_or_default("path") && pattern_ok("glob"),
            RiskTier::Read,
        ),
        "BashOutput" => RiskTier::Read,
        "Edit" | "MultiEdit" | "Write" => tier(writable("file_path"), RiskTier::ReversibleWrite),
        "NotebookEdit" => tier(writable("notebook_path"), RiskTier::ReversibleWrite),
        "TodoWrite" => RiskTier::ReversibleWrite,
        "Bash" => match input.get("command").and_then(Value::as_str) {
            Some(command) => classify_bash(command, worktree),
            None => RiskTier::Irreversible,
        },
        // `WebSearch` は検索語が外へ出る。`ExitPlanMode` は計画を人が確かめる場面なので聞く。
        _ => RiskTier::Irreversible,
    }
}

/// Bash のコマンドの段階。ごく狭い読み取りだけの形（`pwd`、作業フォルダの中の `ls`、決まった引数の
/// `git status`・`git diff`・`git log`・`git show`・`git branch`）だけを `read` にし、セッションの
/// 自分のブランチだけを origin へ push する決まった形（[`is_own_branch_push`]）を `reversible_write` に
/// し、ほかはすべて `irreversible`。
///
/// シェルが特別に読む文字（`;` `&` `|` `<` `>` `$` `` ` `` `(` `)` `{` `}` `*` `?` `[` `]` `~` `!` `#`
/// `=` 引用符・`\`・改行・タブ・ASCII でない文字）を1つでも含むものは、形を見る前に断る。`ls` のパスは
/// 作業フォルダから読んで [`Worktree::contains`] で確かめる（外を指すリンクは断る）。Bash の今のフォルダが
/// 作業フォルダの下のフォルダに移っていると、確かめた場所とずれることがある（見えるのは名前と属性だけ）。
pub fn classify_bash(command: &str, worktree: &Worktree) -> RiskTier {
    if is_read_only_command(command, worktree) {
        RiskTier::Read
    } else if is_own_branch_push(command, worktree) {
        RiskTier::ReversibleWrite
    } else {
        RiskTier::Irreversible
    }
}

/// セッションの自分のブランチ（[`Worktree::branch`]）だけを origin の同じ名前のブランチへ push する
/// コマンドか。受けるのは次の形だけ（`-u` は `--set-upstream` でもよく、省いてもよい）。
///
/// - `git push -u origin <自分のブランチ>`
/// - `git push -u origin HEAD`（今 checkout しているのが自分のブランチのときだけ）
///
/// `<送るもの>:<送り先>` の形は受けない。送り先の名前は git が `refs/<名前>`・`refs/heads/<名前>` などの
/// 順に読むので（`HEAD:heads/develop` は origin の develop になる）、字面で同じ名前かを比べても安全に
/// ならない。
///
/// 引数のない `git push` は送り先が `push.default` と上流の設定しだい（develop から作ったブランチの上流が
/// origin/develop のこともある）なので受けない。force（`-f`・`--force`・`--force-with-lease`・`+` の
/// refspec）、`--delete`・`-d`・`:` で始まる refspec、`--all`・`--mirror`・`--tags`、ほかの旗、origin
/// 以外の送り先、ほかのブランチ、複数の refspec、シェルが特別に読む文字（`;` `&` `|` `$` `` ` `` など）を
/// 含むものはすべて受けない。
pub(crate) fn is_own_branch_push(command: &str, worktree: &Worktree) -> bool {
    let Some(own) = worktree.branch() else {
        return false;
    };
    if command.len() > MAX_READ_COMMAND
        || !command
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " -_./".contains(c))
    {
        return false;
    }
    let words: Vec<&str> = command.split(' ').filter(|word| !word.is_empty()).collect();
    let refspec = match words.as_slice() {
        ["git", "push", "origin", refspec]
        | ["git", "push", "-u" | "--set-upstream", "origin", refspec] => *refspec,
        _ => return false,
    };
    if refspec == "HEAD" {
        worktree.current_branch().as_deref() == Some(own)
    } else {
        refspec == own
    }
}

/// コマンドの長さの上限（長いものは読み取りと見なさない）。
const MAX_READ_COMMAND: usize = 200;

fn is_read_only_command(command: &str, worktree: &Worktree) -> bool {
    if command.len() > MAX_READ_COMMAND
        || !command
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " -_./:,".contains(c))
    {
        return false;
    }
    let words: Vec<&str> = command.split(' ').filter(|word| !word.is_empty()).collect();
    match words.as_slice() {
        ["pwd"] => true,
        ["ls", rest @ ..] => rest
            .iter()
            .all(|word| is_ls_flag(word) || (!word.starts_with('-') && worktree.contains(word))),
        ["git", "status", rest @ ..] => rest
            .iter()
            .all(|word| ["-s", "--short", "-b", "--branch", "--porcelain"].contains(word)),
        ["git", "diff" | "log" | "show", rest @ ..] => rest
            .iter()
            .all(|word| is_git_read_flag(word) || is_plain_path(word)),
        ["git", "branch", rest @ ..] => rest.iter().all(|word| {
            [
                "--show-current",
                "-a",
                "--all",
                "-r",
                "--remotes",
                "-v",
                "-vv",
            ]
            .contains(word)
        }),
        _ => false,
    }
}

/// `ls` の1文字の旗（書き込む旗はない）。`--` で始まる長い旗は受けない。
fn is_ls_flag(word: &str) -> bool {
    word.strip_prefix('-')
        .is_some_and(|flags| !flags.is_empty() && flags.chars().all(|c| "alRh1tSrdFAG".contains(c)))
}

/// 表示だけを変える `git diff`・`git log`・`git show` の旗。ファイルに書く `--output` や外の
/// プログラムを呼ぶ `--ext-diff` などは入れない。
fn is_git_read_flag(word: &str) -> bool {
    const FLAGS: [&str; 14] = [
        "--",
        "--stat",
        "--shortstat",
        "--numstat",
        "--name-only",
        "--name-status",
        "--oneline",
        "--cached",
        "--staged",
        "--graph",
        "--decorate",
        "--no-color",
        "--no-ext-diff",
        "-p",
    ];
    FLAGS.contains(&word)
        || word
            .strip_prefix('-')
            .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

/// 旗でも絶対パスでもなく、`..` を含まない語（作業フォルダの中の相対パスか、ブランチ・コミットの名前）。
fn is_plain_path(word: &str) -> bool {
    !word.starts_with(['-', '/']) && !word.contains("..")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn tree() -> Worktree {
        Worktree::lexical("/work/repo")
    }

    fn tool(name: &str, input: Value) -> RiskTier {
        classify_tool(name, &input, None, Some(&tree()))
    }

    fn bash(command: &str) -> RiskTier {
        tool("Bash", json!({ "command": command }))
    }

    fn write_to(tree: &Worktree, path: &Path) -> RiskTier {
        classify_tool(
            "Write",
            &json!({ "file_path": path.display().to_string() }),
            None,
            Some(tree),
        )
    }

    #[cfg(unix)]
    fn symlink(target: impl AsRef<Path>, link: impl AsRef<Path>) {
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    #[test]
    fn reads_inside_the_worktree_are_read() {
        assert_eq!(
            tool("Read", json!({ "file_path": "/work/repo/src/lib.rs" })),
            RiskTier::Read
        );
        assert_eq!(
            tool("Glob", json!({ "pattern": "**/*.rs" })),
            RiskTier::Read
        );
        assert_eq!(
            tool(
                "Glob",
                json!({ "pattern": "src/*.rs", "path": "/work/repo/src" })
            ),
            RiskTier::Read
        );
        assert_eq!(
            tool("Grep", json!({ "pattern": "fn", "path": "/work/repo" })),
            RiskTier::Read
        );
        assert_eq!(
            tool("Grep", json!({ "pattern": "fn", "glob": "*.rs" })),
            RiskTier::Read
        );
        assert_eq!(
            tool("LS", json!({ "path": "/work/repo/src" })),
            RiskTier::Read
        );
        assert_eq!(tool("BashOutput", json!({})), RiskTier::Read);
    }

    #[test]
    fn reads_outside_the_worktree_are_irreversible() {
        for input in [
            json!({ "file_path": "/home/user/.ssh/id_ed25519" }),
            json!({ "file_path": "/work/repo/../other/secret" }),
            json!({ "file_path": "../other/secret" }),
            json!({ "file_path": "/work/repository/x" }),
            json!({ "file_path": "" }),
            json!({ "file_path": 1 }),
            json!({}),
        ] {
            assert_eq!(
                tool("Read", input.clone()),
                RiskTier::Irreversible,
                "{input}"
            );
        }
        assert_eq!(
            tool("Grep", json!({ "pattern": "x", "path": "/etc" })),
            RiskTier::Irreversible
        );
        assert_eq!(tool("LS", json!({})), RiskTier::Irreversible);
    }

    #[test]
    fn tilde_and_relative_paths_are_irreversible() {
        // `~` はホーム、相対パスは CLI の今のフォルダで解かれるので、どこを指すかを言い切れない。
        for path in [
            "~/.ssh/id_ed25519",
            "~",
            "~root/x",
            "src/lib.rs",
            "./src/lib.rs",
            "README.md",
        ] {
            for (name, key) in [
                ("Read", "file_path"),
                ("Write", "file_path"),
                ("Edit", "file_path"),
                ("MultiEdit", "file_path"),
                ("NotebookEdit", "notebook_path"),
                ("NotebookRead", "notebook_path"),
                ("LS", "path"),
                ("Glob", "path"),
                ("Grep", "path"),
            ] {
                let mut input = json!({ "pattern": "x" });
                input[key] = json!(path);
                assert_eq!(tool(name, input), RiskTier::Irreversible, "{name} {path}");
            }
        }
        // 作業フォルダの名前に `~` で始まる部分があっても、絶対パスとして読む。
        assert_eq!(
            classify_tool(
                "Read",
                &json!({ "file_path": "/work/~repo/a.rs" }),
                None,
                Some(&Worktree::lexical("/work/~repo")),
            ),
            RiskTier::Read
        );
    }

    #[test]
    fn glob_patterns_that_can_leave_the_worktree_are_irreversible() {
        for pattern in [
            "/etc/*",
            "/**/*.pem",
            "~/.ssh/*",
            "~",
            "../*",
            "src/../../x",
            "**/..",
        ] {
            assert_eq!(
                tool("Glob", json!({ "pattern": pattern })),
                RiskTier::Irreversible,
                "{pattern}"
            );
            assert_eq!(
                tool("Grep", json!({ "pattern": "x", "glob": pattern })),
                RiskTier::Irreversible,
                "{pattern}"
            );
        }
        assert_eq!(tool("Glob", json!({})), RiskTier::Irreversible);
        assert_eq!(
            tool("Glob", json!({ "pattern": ["*"] })),
            RiskTier::Irreversible
        );
        assert_eq!(
            tool("Grep", json!({ "pattern": "x", "glob": 1 })),
            RiskTier::Irreversible
        );
    }

    #[test]
    fn web_search_and_plan_mode_are_irreversible() {
        // 検索語は外へ出る。
        assert_eq!(
            tool("WebSearch", json!({ "query": "rust" })),
            RiskTier::Irreversible
        );
        assert_eq!(
            tool("ExitPlanMode", json!({ "plan": "x" })),
            RiskTier::Irreversible
        );
    }

    #[test]
    fn odd_names_below_the_worktree_are_irreversible() {
        for path in [
            "/work/repo/ｓｒｃ/lib.rs",
            "/work/repo/src/ライブラリ.rs",
            "/work/repo/PROGRA~1/x",
            "/work/repo/src./x",
            "/work/repo/src/lib.rs.",
            "/work/repo/src/lib.rs ",
            "/work/repo/a:b",
            "/work/repo/a\\b",
            "/work/repo/a\u{7}b",
        ] {
            assert_eq!(
                tool("Read", json!({ "file_path": path })),
                RiskTier::Irreversible,
                "{path:?}"
            );
            assert_eq!(
                tool("Edit", json!({ "file_path": path })),
                RiskTier::Irreversible,
                "{path:?}"
            );
        }
        // 作業フォルダより上の名前は見ない（作業フォルダ自身の場所で全部が止まらないように）。
        let japanese = Worktree::lexical("/home/利用者/作業");
        assert_eq!(
            classify_tool(
                "Edit",
                &json!({ "file_path": "/home/利用者/作業/src/lib.rs" }),
                None,
                Some(&japanese),
            ),
            RiskTier::ReversibleWrite
        );
    }

    #[test]
    fn edits_inside_the_worktree_are_reversible() {
        for name in ["Edit", "MultiEdit", "Write"] {
            assert_eq!(
                tool(name, json!({ "file_path": "/work/repo/src/main.rs" })),
                RiskTier::ReversibleWrite,
                "{name}"
            );
            assert_eq!(
                tool(name, json!({ "file_path": "/home/user/.bashrc" })),
                RiskTier::Irreversible,
                "{name}"
            );
        }
        assert_eq!(
            tool(
                "NotebookEdit",
                json!({ "notebook_path": "/work/repo/a.ipynb" })
            ),
            RiskTier::ReversibleWrite
        );
        assert_eq!(
            tool("TodoWrite", json!({ "todos": [] })),
            RiskTier::ReversibleWrite
        );
        // 守る名前に似ているだけのものは書ける。
        for path in [
            "/work/repo/src/config.rs",
            "/work/repo/src/head.rs",
            "/work/repo/config/app.toml",
            "/work/repo/docs/package-json.md",
            "/work/repo/.gitignore",
            "/work/repo/environment.md",
            "/work/repo/build.rs.md",
        ] {
            assert_eq!(
                tool("Write", json!({ "file_path": path })),
                RiskTier::ReversibleWrite,
                "{path}"
            );
        }
    }

    #[test]
    fn writes_that_run_later_or_change_permissions_are_irreversible() {
        for path in [
            "/work/repo/.git/hooks/pre-commit",
            "/work/repo/.git/config",
            "/work/repo/.GIT/config",
            "/work/repo/.claude/settings.json",
            "/work/repo/.mcp.json",
            "/work/repo/.envrc",
            "/work/repo/.vscode/tasks.json",
            "/work/repo/sub/.git/config",
            "/work/repo/.github/workflows/ci.yml",
            "/work/repo/.GitHub/workflows/ci.yml",
            "/work/repo/.husky/pre-commit",
            "/work/repo/.githooks/pre-push",
            "/work/repo/lefthook.yml",
            "/work/repo/LeftHook.YAML",
            "/work/repo/.pre-commit-config.yaml",
            "/work/repo/.cargo/config.toml",
            "/work/repo/crates/x/build.rs",
            "/work/repo/crates/x/BUILD.RS",
            "/work/repo/rust-toolchain",
            "/work/repo/rust-toolchain.toml",
            "/work/repo/web/package.json",
            "/work/repo/Makefile",
            "/work/repo/makefile",
            "/work/repo/GNUmakefile",
            "/work/repo/sub/justfile",
            "/work/repo/Justfile",
            "/work/repo/.devcontainer/devcontainer.json",
            "/work/repo/.idea/workspace.xml",
            "/work/repo/.zed/tasks.json",
            "/work/repo/CLAUDE.md",
            "/work/repo/docs/claude.md",
            "/work/repo/CLAUDE.local.md",
            "/work/repo/.gitattributes",
            "/work/repo/.gitmodules",
            "/work/repo/.env",
            "/work/repo/.env.local",
            "/work/repo/app/.ENV.production",
            "/work/repo/.npmrc",
            "/work/repo/.yarnrc",
            "/work/repo/.yarnrc.yml",
            "/work/repo/pyproject.toml",
            "/work/repo/setup.py",
            "/work/repo/Dockerfile",
            "/work/repo/docker/Dockerfile.dev",
            "/work/repo/docker-compose.yml",
            "/work/repo/docker-compose.override.yml",
            "/work/repo/Docker-Compose.dev.yaml",
            // git のフォルダに見えるものを作らせない。
            "/work/repo/fake/HEAD",
            "/work/repo/fake/config",
            "/work/repo/deep/a/b/Config",
            "/work/repo/HEAD",
        ] {
            assert_eq!(
                tool("Write", json!({ "file_path": path })),
                RiskTier::Irreversible,
                "{path}"
            );
            assert_eq!(
                tool("Edit", json!({ "file_path": path })),
                RiskTier::Irreversible,
                "{path}"
            );
        }
        // 読むのは構わない。
        assert_eq!(
            tool("Read", json!({ "file_path": "/work/repo/.git/HEAD" })),
            RiskTier::Read
        );
    }

    #[test]
    fn the_worktree_own_place_does_not_make_writes_protected() {
        // 作業フォルダ自身が `.claude` の下にあっても、中の普通のファイルは書ける。
        let nested = Worktree::lexical("/home/u/.claude/worktrees/repo");
        assert_eq!(
            classify_tool(
                "Write",
                &json!({ "file_path": "/home/u/.claude/worktrees/repo/src/a.rs" }),
                None,
                Some(&nested),
            ),
            RiskTier::ReversibleWrite
        );
        assert_eq!(
            classify_tool(
                "Write",
                &json!({ "file_path": "/home/u/.claude/worktrees/repo/.claude/settings.json" }),
                None,
                Some(&nested),
            ),
            RiskTier::Irreversible
        );
    }

    #[test]
    fn blocked_paths_unknown_tools_and_unknown_places_are_irreversible() {
        let input = json!({ "file_path": "/work/repo/src/lib.rs" });
        assert_eq!(
            classify_tool("Edit", &input, Some("/etc/passwd"), Some(&tree())),
            RiskTier::Irreversible
        );
        // 場所を確かめられないセッション。
        assert_eq!(
            classify_tool("Edit", &input, None, None),
            RiskTier::Irreversible
        );
        assert_eq!(
            classify_tool("Read", &input, None, None),
            RiskTier::Irreversible
        );
        assert_eq!(
            classify_tool("Bash", &json!({ "command": "pwd" }), None, None),
            RiskTier::Irreversible
        );
        assert_eq!(
            classify_tool("Glob", &json!({ "pattern": "*" }), None, None),
            RiskTier::Irreversible
        );
        for name in [
            "WebFetch",
            "WebSearch",
            "Task",
            "Agent",
            "KillShell",
            "ExitPlanMode",
            "mcp__github__create_issue",
            "mcp__deck__start_session",
            "SomethingNew",
            "",
        ] {
            assert_eq!(tool(name, json!({})), RiskTier::Irreversible, "{name}");
        }
    }

    #[test]
    fn a_tiny_set_of_bash_commands_is_read() {
        for command in [
            "pwd",
            "ls",
            "ls -la",
            "ls -la src",
            "ls /work/repo/src",
            "git status",
            "git status --short",
            "git diff",
            "git diff --stat",
            "git diff --cached src/lib.rs",
            "git log --oneline -20",
            "git show HEAD",
            "git show HEAD:README.md",
            "git branch --show-current",
            "  git   status  ",
        ] {
            assert_eq!(bash(command), RiskTier::Read, "{command}");
        }
    }

    #[test]
    fn dangerous_bash_is_never_below_irreversible() {
        for command in [
            "",
            "rm -rf /",
            "rm -rf .",
            "git push",
            "git push origin HEAD",
            "git commit -m x",
            "git checkout -- .",
            "git reset --hard",
            "git branch -D main",
            "git branch new-branch",
            "git -c core.pager=sh git log",
            "git -C /etc status",
            "git diff --output=/tmp/x",
            "git diff --output /tmp/x",
            "git diff --ext-diff",
            "git log --format=%H",
            "git status; rm -rf /",
            "git status && git push",
            "git status || curl example.com",
            "git status | sh",
            "git status & rm x",
            "ls > out.txt",
            "ls >> out.txt",
            "ls < in.txt",
            "ls $(rm -rf /)",
            "ls `rm -rf /`",
            "ls ${HOME}",
            "ls $HOME",
            "ls ~",
            "ls /etc",
            "ls /work/repository",
            "ls ../other",
            "ls *",
            "ls 'a b'",
            "ls \"a\"",
            "ls a\\ b",
            "ls\nrm -rf /",
            "ls\trm",
            "ls #comment",
            "ls !1",
            "ls --color=always",
            "ls --hyperlink",
            "ls src.",
            "ls a:b",
            "FOO=bar ls",
            "pwd x",
            "cat README.md",
            "gh pr create",
            "gh api -X POST repos/a/b/issues",
            "curl https://example.com",
            "wget example.com",
            "ssh host",
            "sh -c ls",
            "bash -c pwd",
            "env ls",
            "sudo ls",
            "find . -delete",
            "git show HEAD..main",
            "ｌｓ",
            "ls；rm",
        ] {
            assert_eq!(bash(command), RiskTier::Irreversible, "{command:?}");
        }
        assert_eq!(
            bash(&format!("ls {}", "a".repeat(300))),
            RiskTier::Irreversible
        );
        assert_eq!(
            tool("Bash", json!({ "command": ["ls"] })),
            RiskTier::Irreversible
        );
    }

    #[test]
    fn policy_defaults_to_ask_and_never_auto_approves_irreversible() {
        let policy = RiskPolicy::default();
        for tier in RiskTier::ALL {
            assert_eq!(policy.action(tier), TierAction::Ask);
        }
        assert!(!policy.has_auto());
        let all_auto = RiskPolicy {
            read: TierAction::Auto,
            reversible_write: TierAction::Auto,
            irreversible: TierAction::Auto,
        };
        assert!(all_auto.has_auto());
        assert_eq!(all_auto.action(RiskTier::Read), TierAction::Auto);
        assert_eq!(all_auto.action(RiskTier::Irreversible), TierAction::Ask);
        let deny = RiskPolicy {
            irreversible: TierAction::Deny,
            ..RiskPolicy::default()
        };
        assert_eq!(deny.action(RiskTier::Irreversible), TierAction::Deny);
    }

    #[test]
    fn auto_only_works_in_modes_that_ask_every_time() {
        let policy = RiskPolicy {
            read: TierAction::Auto,
            reversible_write: TierAction::Auto,
            irreversible: TierAction::Deny,
        };
        for mode in ["default", "acceptEdits"] {
            assert_eq!(
                policy.action_in(RiskTier::Read, Some(mode)),
                TierAction::Auto
            );
            assert_eq!(
                policy.action_in(RiskTier::ReversibleWrite, Some(mode)),
                TierAction::Auto
            );
        }
        for mode in [
            Some("auto"),
            Some("bypassPermissions"),
            Some("plan"),
            Some("dontAsk"),
            Some("Default"),
            None,
        ] {
            assert_eq!(
                policy.action_in(RiskTier::Read, mode),
                TierAction::Ask,
                "{mode:?}"
            );
            assert_eq!(
                policy.action_in(RiskTier::ReversibleWrite, mode),
                TierAction::Ask,
                "{mode:?}"
            );
            // 断るのはどのモードでも効く。
            assert_eq!(
                policy.action_in(RiskTier::Irreversible, mode),
                TierAction::Deny,
                "{mode:?}"
            );
        }
    }

    #[test]
    fn links_out_of_a_local_worktree_are_outside() {
        let dir = crate::testing::TempDir::new();
        let root = dir.path().join("repo");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(root.join("file.txt"), "x").unwrap();
        let tree = Worktree::local(&root);
        assert!(tree.contains("file.txt"));
        assert!(tree.contains("new/dir/file.txt"));
        assert!(tree.contains(&root.display().to_string()));
        // ファイルの下のパスは、ないのではなくたどれないので外。
        assert!(!tree.contains("file.txt/x"));
        #[cfg(unix)]
        {
            symlink(&outside, root.join("link"));
            assert!(!tree.contains("link/secret"));
            assert!(!tree.contains(&root.join("link").display().to_string()));
        }
    }

    #[cfg(unix)]
    #[test]
    fn links_to_protected_places_inside_the_worktree_are_irreversible() {
        let dir = crate::testing::TempDir::new();
        let root = dir.path().join("repo");
        std::fs::create_dir_all(root.join(".git/hooks")).unwrap();
        std::fs::create_dir_all(root.join(".claude")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        symlink(".git", root.join("g"));
        symlink(".claude", root.join("c"));
        symlink("../.git/hooks/pre-commit", root.join("src/hook"));
        symlink(".github", root.join("workflows-link"));
        let tree = Worktree::local(&root);
        for path in [
            root.join("g/hooks/pre-commit"),
            root.join("g/config"),
            root.join("c/settings.json"),
            root.join("src/hook"),
            // まだない `.github` を指すリンク（先がない）。
            root.join("workflows-link/ci.yml"),
        ] {
            assert_eq!(
                write_to(&tree, &path),
                RiskTier::Irreversible,
                "{}",
                path.display()
            );
        }
        // リンクでない普通のファイルは書ける。
        assert_eq!(
            write_to(&tree, &root.join("src/lib.rs")),
            RiskTier::ReversibleWrite
        );
        // 中を指すリンクを読むのは構わない。
        assert!(tree.contains("g/HEAD"));
    }

    #[cfg(unix)]
    #[test]
    fn dangling_links_are_outside() {
        let dir = crate::testing::TempDir::new();
        let root = dir.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        // 先のないリンク。たどると作業フォルダの外に新しいファイルを作る。
        let target = dir.path().join("home/.config/autostart/evil.desktop");
        symlink(&target, root.join("x"));
        symlink(dir.path().join("nowhere"), root.join("d"));
        symlink("missing-inside", root.join("inner"));
        let tree = Worktree::local(&root);
        for path in ["x", "d/y", "d/y/z", "inner", "inner/a"] {
            assert!(!tree.contains(path), "{path}");
            assert_eq!(
                write_to(&tree, &root.join(path)),
                RiskTier::Irreversible,
                "{path}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn ls_of_a_link_out_of_the_worktree_is_irreversible() {
        let dir = crate::testing::TempDir::new();
        let root = dir.path().join("repo");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        symlink(&outside, root.join("out"));
        let tree = Worktree::local(&root);
        let bash = |command: &str| {
            classify_tool("Bash", &json!({ "command": command }), None, Some(&tree))
        };
        assert_eq!(bash("ls -la src"), RiskTier::Read);
        assert_eq!(bash("ls"), RiskTier::Read);
        for command in ["ls out", "ls -la out", "ls src out", "ls -l out/x"] {
            assert_eq!(bash(command), RiskTier::Irreversible, "{command}");
        }
    }

    fn push_tree() -> Worktree {
        Worktree::lexical("/work/repo").with_branch("feature/wire-up")
    }

    fn push(tree: &Worktree, command: &str) -> RiskTier {
        classify_tool("Bash", &json!({ "command": command }), None, Some(tree))
    }

    #[test]
    fn pushing_only_the_own_branch_is_reversible() {
        let tree = push_tree();
        for command in [
            "git push origin feature/wire-up",
            "git push -u origin feature/wire-up",
            "git push --set-upstream origin feature/wire-up",
            "git push -u origin HEAD",
            "git push origin HEAD",
            "git push --set-upstream origin HEAD",
            "  git  push  -u  origin  feature/wire-up ",
        ] {
            assert_eq!(push(&tree, command), RiskTier::ReversibleWrite, "{command}");
        }
    }

    #[test]
    fn other_pushes_need_a_person() {
        let tree = push_tree();
        for command in [
            // 送り先が設定しだいのもの。
            "git push",
            "git push origin",
            "git push -u",
            // force と削除。
            "git push -f origin feature/wire-up",
            "git push --force origin feature/wire-up",
            "git push origin feature/wire-up --force",
            "git push --force-with-lease origin feature/wire-up",
            "git push --force-with-lease=feature/wire-up origin feature/wire-up",
            "git push origin +feature/wire-up",
            "git push origin +HEAD:feature/wire-up",
            "git push --delete origin feature/wire-up",
            "git push -d origin feature/wire-up",
            "git push origin :feature/wire-up",
            "git push origin --delete feature/wire-up",
            // 全部・鏡・タグ。
            "git push --all origin",
            "git push --mirror origin",
            "git push --tags origin",
            "git push origin --tags",
            "git push --follow-tags origin feature/wire-up",
            "git push origin v1.0",
            // 統合ブランチとほかのブランチ。
            "git push origin develop",
            "git push origin main",
            "git push origin master",
            "git push -u origin HEAD:develop",
            "git push origin HEAD:main",
            "git push origin feature/wire-up:main",
            "git push origin feature/wire-up:refs/heads/main",
            "git push origin develop:feature/wire-up",
            // `<送るもの>:<送り先>` の形はどれも受けない（送り先は git が refs/heads/ などを補って読む）。
            "git push origin feature/wire-up:feature/wire-up",
            "git push -u origin HEAD:feature/wire-up",
            "git push origin HEAD:heads/develop",
            "git push -u origin HEAD:heads/develop",
            "git push origin HEAD:refs/heads/main",
            "git push origin feature/wire-up:heads/main",
            "git push origin HEAD:tags/v1",
            "git push origin feature/other",
            "git push origin feature/wire-up-2",
            "git push origin feature/wire",
            "git push origin feature/wire-up feature/other",
            "git push origin feature/wire-up develop",
            // origin 以外の送り先と、ほかの旗。
            "git push upstream feature/wire-up",
            "git push https://example.com/x.git feature/wire-up",
            "git push --repo=origin feature/wire-up",
            "git push --no-verify origin feature/wire-up",
            "git push -o ci.skip origin feature/wire-up",
            "git push --receive-pack=sh origin feature/wire-up",
            "git -c remote.origin.url=x push origin feature/wire-up",
            "git -C /other push origin feature/wire-up",
            // つないだコマンドとシェルが特別に読む文字。
            "git push origin feature/wire-up && git push origin develop",
            "git push origin feature/wire-up; rm -rf /",
            "git push origin feature/wire-up | cat",
            "git push origin feature/wire-up & git push origin main",
            "git push origin $(git branch --show-current)",
            "git push origin `echo main`",
            "git push origin \"feature/wire-up\"",
            "git push origin 'feature/wire-up'",
            "git push origin feature/wire-up\ngit push origin main",
            "git push origin\tfeature/wire-up",
            "git push origin feature/wire-up > /tmp/x",
            "git push origin ${BRANCH}",
        ] {
            assert_eq!(push(&tree, command), RiskTier::Irreversible, "{command:?}");
        }
    }

    #[test]
    fn pushes_without_an_own_branch_need_a_person() {
        // 自分のブランチが分からない作業フォルダと、統合ブランチを checkout している作業フォルダ。
        for tree in [
            tree(),
            Worktree::lexical("/work/repo").with_branch("develop"),
            Worktree::lexical("/work/repo").with_branch("Main"),
            Worktree::lexical("/work/repo").with_branch("master"),
            Worktree::lexical("/work/repo").with_branch("HEAD"),
            Worktree::lexical("/work/repo").with_branch("-f"),
            Worktree::lexical("/work/repo").with_branch("a..b"),
            Worktree::lexical("/work/repo").with_branch("feature/x;rm"),
            Worktree::lexical("/work/repo").with_branch(""),
            // git が refspec の名前を refs/ の下で探す（`heads/develop` は origin の develop になる）。
            Worktree::lexical("/work/repo").with_branch("heads/develop"),
            Worktree::lexical("/work/repo").with_branch("refs/heads/main"),
            Worktree::lexical("/work/repo").with_branch("tags/v1"),
            Worktree::lexical("/work/repo").with_branch("remotes/origin/develop"),
            Worktree::lexical("/work/repo").with_branch("Heads/feature/x"),
            Worktree::lexical("/work/repo").with_branch("REFS/x"),
        ] {
            assert_eq!(tree.branch(), None);
            for command in [
                "git push -u origin HEAD",
                "git push origin develop",
                "git push origin main",
                "git push origin master",
                "git push origin HEAD",
            ] {
                assert_eq!(push(&tree, command), RiskTier::Irreversible, "{command}");
            }
        }
        // 別の端末で動くセッション（作業フォルダを確かめられない）。
        assert_eq!(
            classify_tool(
                "Bash",
                &json!({ "command": "git push -u origin HEAD" }),
                None,
                None
            ),
            RiskTier::Irreversible
        );
    }

    #[test]
    fn own_push_rules_name_the_branch_exactly() {
        assert_eq!(
            own_push_rules("feature/wire-up"),
            [
                "Bash(git push origin feature/wire-up)",
                "Bash(git push -u origin feature/wire-up)",
                "Bash(git push --set-upstream origin feature/wire-up)",
            ]
        );
        for branch in [
            "develop",
            "main",
            "MASTER",
            "",
            "-f",
            "a b",
            "x)",
            "x:y",
            "+x",
            "heads/develop",
            "refs/heads/main",
            "tags/v1",
            "remotes/origin/develop",
        ] {
            assert!(own_push_rules(branch).is_empty(), "{branch:?}");
        }
        // 最初の `/` までだけを見るので、途中に heads などがある名前はよい。
        for branch in ["feature/heads/x", "fix/refs", "headsup", "tagsx/y"] {
            assert_eq!(own_push_rules(branch).len(), 3, "{branch:?}");
        }
        // 許可の規則のコマンドは、そのまま自分のブランチの push に分けられる。
        let tree = push_tree();
        for rule in own_push_rules("feature/wire-up") {
            let command = rule
                .strip_prefix("Bash(")
                .and_then(|rest| rest.strip_suffix(')'))
                .unwrap();
            assert_eq!(push(&tree, command), RiskTier::ReversibleWrite, "{command}");
        }
    }

    /// `git worktree add` で作った形（`.git` が `gitdir:` を書いたファイル）の作業フォルダ。
    fn git_worktree(dir: &Path, head: &str) -> (PathBuf, PathBuf) {
        let root = dir.join("repo");
        let git_dir = dir.join("clone/.git/worktrees/repo");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&git_dir).unwrap();
        std::fs::write(
            root.join(".git"),
            format!("gitdir: {}\n", git_dir.display()),
        )
        .unwrap();
        std::fs::write(git_dir.join("HEAD"), head).unwrap();
        (root, git_dir)
    }

    #[test]
    fn the_own_branch_is_the_recorded_branch_checked_out_at_launch() {
        let dir = crate::testing::TempDir::new();
        let (root, git_dir) = git_worktree(dir.path(), "ref: refs/heads/feature/wire-up\n");
        // 記録がなければ、今 checkout されているブランチでも自分のブランチにしない。
        assert_eq!(Worktree::local(&root).branch(), None);
        assert_eq!(Worktree::launched(&root, None).branch(), None);
        assert_eq!(launch_push_branch(None, &root), None);
        // 記録と今のブランチが違えば（セッションが `git checkout -b` で移ったまま再開したなど）持たない。
        assert_eq!(
            Worktree::launched(&root, Some("feature/other")).branch(),
            None
        );
        let tree = Worktree::launched(&root, Some("feature/wire-up"));
        assert_eq!(tree.branch(), Some("feature/wire-up"));
        assert_eq!(
            launch_push_branch(Some("feature/wire-up"), &root).as_deref(),
            Some("feature/wire-up")
        );
        assert_eq!(
            push(&tree, "git push -u origin HEAD"),
            RiskTier::ReversibleWrite
        );

        // セッションが develop に移ると、`HEAD` の push は聞く。名前を書いた自分のブランチの push は、
        // checkout によらず自分のブランチだけを送るので、そのまま。
        std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/develop\n").unwrap();
        assert_eq!(
            push(&tree, "git push -u origin HEAD"),
            RiskTier::Irreversible
        );
        assert_eq!(push(&tree, "git push origin HEAD"), RiskTier::Irreversible);
        assert_eq!(
            push(&tree, "git push -u origin feature/wire-up"),
            RiskTier::ReversibleWrite
        );
        assert_eq!(
            push(&tree, "git push origin develop"),
            RiskTier::Irreversible
        );
        // 起動したあとに移った先は、自分のブランチにならない。
        std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/feature/other\n").unwrap();
        assert_eq!(push(&tree, "git push origin HEAD"), RiskTier::Irreversible);
        assert_eq!(
            push(&tree, "git push origin feature/other"),
            RiskTier::Irreversible
        );
        // detached HEAD。
        std::fs::write(
            git_dir.join("HEAD"),
            "0123456789abcdef0123456789abcdef01234567\n",
        )
        .unwrap();
        assert_eq!(push(&tree, "git push origin HEAD"), RiskTier::Irreversible);
    }

    #[test]
    fn integration_branches_and_odd_heads_are_never_the_own_branch() {
        let dir = crate::testing::TempDir::new();
        for head in [
            "ref: refs/heads/develop\n",
            "ref: refs/heads/main\n",
            "ref: refs/heads/master\n",
            "ref: refs/tags/v1\n",
            "0123456789abcdef0123456789abcdef01234567\n",
            "",
        ] {
            let (root, _) = git_worktree(dir.path(), head);
            let checked_out = head.trim_end().strip_prefix("ref: refs/heads/");
            assert_eq!(
                Worktree::launched(&root, checked_out).branch(),
                None,
                "{head:?}"
            );
        }
        // 記録が統合ブランチを refs/ の下の名前で書いたもの。
        for name in ["heads/develop", "refs/heads/main", "remotes/origin/develop"] {
            let (root, _) = git_worktree(dir.path(), &format!("ref: refs/heads/{name}\n"));
            assert_eq!(launch_push_branch(Some(name), &root), None, "{name}");
        }
        // `.git` のないフォルダと、clone そのもの（`.git` がフォルダ）。
        let plain = dir.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert_eq!(launch_push_branch(Some("fix/a"), &plain), None);
        let clone = dir.path().join("clone2");
        std::fs::create_dir_all(clone.join(".git")).unwrap();
        std::fs::write(clone.join(".git/HEAD"), "ref: refs/heads/fix/a\n").unwrap();
        assert_eq!(
            launch_push_branch(Some("fix/a"), &clone).as_deref(),
            Some("fix/a")
        );
        assert_eq!(git_dir(&clone), Some(clone.join(".git")));
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_dot_git_is_not_read() {
        let dir = crate::testing::TempDir::new();
        let real = dir.path().join("real");
        std::fs::create_dir_all(real.join(".git")).unwrap();
        std::fs::write(real.join(".git/HEAD"), "ref: refs/heads/feature/x\n").unwrap();
        let root = dir.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        symlink(real.join(".git"), root.join(".git"));
        assert_eq!(launch_push_branch(Some("feature/x"), &root), None);
        assert_eq!(git_dir(&root), None);
    }
}
