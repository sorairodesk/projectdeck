//! 見せる作業フォルダの決まり。外のセッションの一覧（[`crate::Exclusions`]）と、Orca からの引き継ぎの
//! 読み取り（feature `orca-import`）が使う。
//!
//! 判定で読むのは、作業フォルダの `.git` が指す場所と remote の設定だけである。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// 見せる作業フォルダの決まり。
#[derive(Debug, Clone)]
pub struct PathPolicy {
    pub(crate) home: PathBuf,
    pub(crate) allow: Vec<PathBuf>,
    pub(crate) exclude: Vec<PathBuf>,
    /// パスの要素や remote の組織名として除く名前（大文字と小文字は区別しない）。
    pub(crate) exclude_names: Vec<String>,
    pub(crate) exclude_bots: BTreeSet<String>,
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

pub(crate) fn has_excluded_component(path: &Path, names: &[String]) -> bool {
    path.components().any(|component| {
        component
            .as_os_str()
            .to_str()
            .is_some_and(|part| names.iter().any(|name| part.eq_ignore_ascii_case(name)))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    Allowed,
    /// 許可リストの外。
    Outside,
    /// 出してはいけない。
    Excluded,
}

impl PathPolicy {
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

    pub(crate) fn verdict(&self, path: &Path) -> Verdict {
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

    /// 会話の記録の作業フォルダに使う。作業フォルダはリポジトリの中の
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
    #[cfg_attr(not(feature = "orca-import"), allow(dead_code))]
    pub(crate) fn mentions_excluded(&self, text: &str) -> bool {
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
