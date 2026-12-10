//! 表示から除く作業フォルダの範囲。見せたくない作業（業務用フォルダなど）の会話を出さないために、
//! 設定で除く場所と名前を渡す。既定では何も除かない。
//!
//! 決まりは Orca の窓（[`OrcaPolicy`]）と同じにする。除くフォルダ、パスの要素に除く名前がある
//! フォルダ、元のリポジトリか remote が除く名前のもの、除くフォルダを中に含むフォルダ（ホーム
//! そのものなど）を除く。判定で読むのは、作業フォルダの `.git` が指す場所と remote の設定だけである。
//! 消えたフォルダは読めないので、リポジトリ名でも除けるようにしてある。

use std::path::{Component, Path, PathBuf};

use crate::OrcaPolicy;

/// 除く範囲。`with_dirs` / `with_names` / `with_bots` で足していく。
#[derive(Debug, Clone)]
pub struct Exclusions {
    home: PathBuf,
    dirs: Vec<PathBuf>,
    names: Vec<String>,
    bots: Vec<String>,
    policy: OrcaPolicy,
}

impl PartialEq for Exclusions {
    fn eq(&self, other: &Self) -> bool {
        (&self.home, &self.dirs, &self.names, &self.bots)
            == (&other.home, &other.dirs, &other.names, &other.bots)
    }
}

impl Eq for Exclusions {}

/// 許可の範囲は絞らず、除く決まりだけを使う。除くフォルダの名前も、パスの要素と
/// remote の判定に使う。
fn policy(home: &Path, dirs: &[PathBuf], names: &[String]) -> OrcaPolicy {
    let mut excluded_names: Vec<String> = names.to_vec();
    for dir in dirs {
        if let Some(name) = dir.file_name().and_then(|name| name.to_str()) {
            excluded_names.push(name.to_owned());
        }
    }
    OrcaPolicy::new(home, vec![PathBuf::from("/")], dirs.to_vec())
        .with_excluded_names(excluded_names)
}

impl Exclusions {
    /// 空の範囲。設定から `with_dirs` / `with_names` / `with_bots` で足す。
    pub fn for_home(home: &Path) -> Self {
        Self {
            policy: policy(home, &[], &[]),
            home: home.to_path_buf(),
            dirs: Vec::new(),
            names: Vec::new(),
            bots: Vec::new(),
        }
    }

    /// この下の作業フォルダも除く。
    pub fn with_dirs(mut self, dirs: impl IntoIterator<Item = PathBuf>) -> Self {
        // 末尾の `/` が残ると、記録のフォルダ名の判定が当たらなくなる。
        self.dirs
            .extend(dirs.into_iter().map(|dir| dir.components().collect()));
        self.policy = policy(&self.home, &self.dirs, &self.names);
        self
    }

    /// この名前（または `-<名前>` で終わる名前）のフォルダを含む作業フォルダも除く。
    pub fn with_names(mut self, names: impl IntoIterator<Item = String>) -> Self {
        self.names.extend(names);
        self.policy = policy(&self.home, &self.dirs, &self.names);
        self
    }

    /// この名前の Orca の bot（`~/.orca/bots/<名前>`）も除く。
    pub fn with_bots(mut self, bots: impl IntoIterator<Item = String>) -> Self {
        self.bots.extend(bots);
        self
    }

    /// パスを Claude Code の記録のフォルダ名の形（英数字以外を `-`）にする。
    fn encode(path: &Path) -> String {
        path.to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect()
    }

    /// 記録のフォルダ名や、作業用の一時フォルダの名前が、除くフォルダから作られたものか。
    pub(super) fn matches_encoded(&self, name: &str) -> bool {
        self.dirs.iter().map(|dir| Self::encode(dir)).any(|dir| {
            name.strip_prefix(&dir)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
        })
    }

    /// この作業フォルダを除くか。
    pub fn excludes(&self, cwd: &Path) -> bool {
        if self.policy.hides_cwd(cwd) {
            return true;
        }
        let bots = self.home.join(".orca/bots");
        if self.bots.iter().any(|bot| cwd.starts_with(bots.join(bot))) {
            return true;
        }
        cwd.components().any(|component| {
            let Component::Normal(part) = component else {
                return false;
            };
            let part = part.to_string_lossy();
            self.matches_encoded(&part)
                || self.names.iter().any(|name| {
                    part.strip_suffix(name.as_str())
                        .is_some_and(|head| head.is_empty() || head.ends_with('-'))
                })
        })
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn excludes_work_folders_and_their_worktrees() {
        let exclusions = Exclusions::for_home(Path::new("/home/u"))
            .with_dirs([PathBuf::from("/home/u/company")])
            .with_names(["company-repo".to_string(), "legacy-repo".to_string()]);
        for hidden in [
            "/home/u/company",
            "/home/u/company/company-repo",
            "/home/u/company/other-repo/src",
            "/home/u/company/worktrees/company-repo/fix",
            "/home/other/company/x",
            "/home/u/orca/workspaces/otherhost-company-repo/dagon",
            "/home/u/orca/workspaces/legacy-repo/task",
            "/tmp/claude-1000/-home-u-company-company-repo/abc/scratchpad",
            "/tmp/claude-1000/-home-u-company/abc/scratchpad",
            // `~/company` を中に含むフォルダは、そこを読めるので除く。
            "/home/u",
            "/home",
            "relative/path",
        ] {
            assert!(exclusions.excludes(Path::new(hidden)), "{hidden}");
        }
        for shown in [
            "/home/u/companyX",
            "/home/u/Projects/my-app",
            "/home/u/Documents/notes",
            "/home/u/Projects/company-reponotes",
            "/srv/x",
        ] {
            assert!(!exclusions.excludes(Path::new(shown)), "{shown}");
        }
        let slash = exclusions.with_dirs([PathBuf::from("/data/secret/")]);
        assert!(slash.matches_encoded("-data-secret-repo"));
        assert!(slash.matches_encoded("-data-secret"));
    }

    #[test]
    fn excludes_repositories_that_belong_to_work() {
        let home = tempfile::tempdir().unwrap();
        let exclusions = Exclusions::for_home(home.path()).with_dirs([home.path().join("company")]);
        // 除外対象のリポジトリの worktree と、remote が除外対象の clone。中のフォルダも除く。
        let worktree = home.path().join("wt/a");
        fs::create_dir_all(worktree.join("src")).unwrap();
        let git_dir = home.path().join("company/repo/.git/worktrees/a");
        fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", git_dir.display()),
        )
        .unwrap();
        let clone = home.path().join("clones/b");
        fs::create_dir_all(clone.join(".git")).unwrap();
        fs::create_dir_all(clone.join("src")).unwrap();
        fs::write(
            clone.join(".git/config"),
            "[remote \"origin\"]\n\turl = git@github.com:my-company/b.git\n",
        )
        .unwrap();
        // 除外対象の clone の中の、別のリポジトリ。
        let nested = clone.join("nested");
        fs::create_dir_all(nested.join(".git")).unwrap();
        fs::create_dir_all(nested.join("src")).unwrap();
        for hidden in [
            nested.join("src"),
            worktree.clone(),
            worktree.join("src"),
            clone.clone(),
            clone.join("src"),
        ] {
            assert!(exclusions.excludes(&hidden), "{}", hidden.display());
        }
        let own = home.path().join("clones/own");
        fs::create_dir_all(own.join(".git")).unwrap();
        fs::write(own.join(".git/config"), "url = git@github.com:me/own.git\n").unwrap();
        assert!(!exclusions.excludes(&own));
    }
}
