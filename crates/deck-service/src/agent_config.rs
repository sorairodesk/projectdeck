//! AI の構成（skill のプラグインなど）を置いた別リポジトリの設定（`agent_repos`）。
//!
//! clone・書き出し・確かめ・`current` の付け替えは `deploy/deckctl agent-sync` が行う
//! （docs/agent-config.md）。deckctl は同じ決まりを自分でも確かめるので、ここを変えたら
//! deckctl の `agent_repos` も合わせる。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// `name` の長さの上限。
const MAX_NAME_LEN: usize = 64;

/// 別リポジトリ1つ。中身・URL・パスはこのリポジトリに書かず、本番の設定にだけ書く。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentRepoConfig {
    /// 置き場所（`DECK_HOME/agent-config/<name>/`）とコマンド（`deckctl agent-pin <name> …`）に使う名前。
    /// 英数字と `.` `_` `-`、先頭は英数字、64文字まで。
    pub name: String,
    /// このPCの clone の絶対パス。なければ `remote` から bare で clone する。手元の作業用の clone を
    /// 書いてもよい（Deck は `refs/deck-agent/<branch>` にだけ取り、作業ツリーと origin の追跡には触らない）。
    pub path: PathBuf,
    /// `path` がないときに clone する元。資格情報はこのPCの git の設定に任せ、ここには書かない。
    #[serde(default)]
    pub remote: Option<String>,
    /// 追うブランチ。省くと `main`。
    #[serde(default)]
    pub branch: Option<String>,
    /// 企画の ID ごとに、作業セッションへ渡すプラグインのフォルダ（リポジトリの中の相対の道のり）。
    /// agent-sync はここに書いたフォルダがあり、`claude plugin validate` が通る commit にだけ切り替える。
    #[serde(default)]
    pub plugins: BTreeMap<String, Vec<String>>,
    /// 先頭を取りにいく間隔（秒）。省くと300。60以上（タイマーはもっと短い間隔で起こす）。
    #[serde(default)]
    pub interval_secs: Option<u32>,
    /// 残す commit のフォルダの数（今の commit を含む。固定した commit は数に関係なく残す）。
    /// 省くと10。2〜100。
    #[serde(default)]
    pub keep: Option<u32>,
}

impl AgentRepoConfig {
    pub fn branch(&self) -> &str {
        self.branch.as_deref().unwrap_or("main")
    }

    fn check(&self) -> Result<(), String> {
        let name = &self.name;
        if name.len() > MAX_NAME_LEN
            || !name.starts_with(|c: char| c.is_ascii_alphanumeric())
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        {
            return Err(format!(
                "agent_repos の name は英数字と . _ - で、先頭を英数字にして書く（{MAX_NAME_LEN}文字まで）: {name:?}"
            ));
        }
        let path_ok = self.path.is_absolute()
            && self
                .path
                .to_str()
                .is_some_and(|text| !text.chars().any(char::is_control));
        if !path_ok {
            return Err(format!(
                "agent_repos の {name} の path は制御文字のない絶対パスで書く"
            ));
        }
        if let Some(remote) = &self.remote
            && (remote.is_empty()
                || remote.starts_with('-')
                || remote.chars().any(|c| c.is_control() || c == ' '))
        {
            return Err(format!("agent_repos の {name} の remote の形が違う"));
        }
        if !crate::config::valid_branch(self.branch()) {
            return Err(format!("agent_repos の {name} の branch の形が違う"));
        }
        if self.interval_secs.is_some_and(|secs| secs < 60) {
            return Err(format!(
                "agent_repos の {name} の interval_secs は60以上にする"
            ));
        }
        if self.keep.is_some_and(|keep| !(2..=100).contains(&keep)) {
            return Err(format!("agent_repos の {name} の keep は2〜100にする"));
        }
        for (project, dirs) in &self.plugins {
            if !deck_api::is_plain_id(project) {
                return Err(format!(
                    "agent_repos の {name} の plugins の企画の ID の形が違う: {project:?}"
                ));
            }
            if let Some(dir) = dirs.iter().find(|dir| !plugin_dir_ok(dir)) {
                return Err(format!(
                    "agent_repos の {name} の plugins のフォルダは、リポジトリの中の相対の道のり（英数字と . _ - /）で書く: {dir:?}"
                ));
            }
        }
        Ok(())
    }
}

/// プラグインのフォルダの道のり。`/` で区切った各部分が英数字と `.` `_` `-` だけで、`.` `..` と
/// 先頭の `.` `-` を含まない（リポジトリの外や隠しフォルダを指さない）。
fn plugin_dir_ok(dir: &str) -> bool {
    !dir.is_empty()
        && dir.split('/').all(|part| {
            part.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        })
}

/// `agent_repos` の全体を確かめる（1つずつの形と、名前の重なり）。
pub fn check_agent_repos(repos: &[AgentRepoConfig]) -> Result<(), String> {
    let mut names = BTreeSet::new();
    for repo in repos {
        repo.check()?;
        if !names.insert(repo.name.as_str()) {
            return Err(format!(
                "agent_repos の name「{}」が重なっている",
                repo.name
            ));
        }
    }
    Ok(())
}

/// `agent_config_dir` の形。`agent_repos` に `plugins` を書いたときは要る（deck-service はどこに置いたかを
/// ほかに知らない）。
pub fn check_agent_config_dir(dir: Option<&Path>, repos: &[AgentRepoConfig]) -> Result<(), String> {
    match dir {
        Some(dir) => {
            let ok = dir.is_absolute()
                && dir
                    .to_str()
                    .is_some_and(|text| !text.chars().any(char::is_control));
            if !ok {
                return Err("agent_config_dir は制御文字のない絶対パスで書く".into());
            }
        }
        None if repos.iter().any(|repo| !repo.plugins.is_empty()) => {
            return Err(
                "agent_repos の plugins を書くときは、置き場所の agent_config_dir（deckctl の DECK_HOME/agent-config）も書く"
                    .into(),
            );
        }
        None => {}
    }
    Ok(())
}

/// 作業セッションに渡すプラグイン。起動のたびに [`AgentPlugins::resolve`] で、その時点の `current` を
/// commit のフォルダに解いて渡す（あとで `current` が付け替わっても、動いているセッションは変わらない）。
#[derive(Debug, Clone, Default)]
pub struct AgentPlugins {
    dir: Option<PathBuf>,
    /// 設定の順の、名前と企画ごとのフォルダ。
    repos: Vec<(String, BTreeMap<String, Vec<String>>)>,
}

/// 1つの起動に渡すもの。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedPlugins {
    /// `--plugin-dir` に渡すフォルダ（commit のフォルダの中の実際のパス）。
    pub dirs: Vec<PathBuf>,
    /// 使った別リポジトリの名前と commit。
    pub used: Vec<UsedAgentConfig>,
}

/// 使った AI の構成の commit。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsedAgentConfig {
    pub name: String,
    pub commit: String,
}

impl UsedAgentConfig {
    /// ログに出す形（名前と commit の短い ID）。
    pub fn short(&self) -> String {
        format!(
            "{}@{}",
            self.name,
            &self.commit[..self.commit.len().min(12)]
        )
    }
}

impl AgentPlugins {
    pub fn new(dir: Option<PathBuf>, repos: &[AgentRepoConfig]) -> Self {
        let repos = repos
            .iter()
            .filter(|repo| !repo.plugins.is_empty())
            .map(|repo| (repo.name.clone(), repo.plugins.clone()))
            .collect();
        Self { dir, repos }
    }

    pub fn is_empty(&self) -> bool {
        self.dir.is_none() || self.repos.is_empty()
    }

    /// 企画 `project` のプラグインを、今の `current` で解く。用意がない別リポジトリ（`current` がない、
    /// 決まりの外を指す、書いたフォルダがない）は渡さず、ログに名前だけを出す。
    pub fn resolve(&self, project: &str) -> ResolvedPlugins {
        let mut resolved = ResolvedPlugins::default();
        let Some(dir) = &self.dir else {
            return resolved;
        };
        for (name, plugins) in &self.repos {
            let Some(wanted) = plugins.get(project).filter(|dirs| !dirs.is_empty()) else {
                continue;
            };
            match resolve_repo(&dir.join(name), wanted) {
                Ok((commit, dirs)) => {
                    resolved.dirs.extend(dirs);
                    resolved.used.push(UsedAgentConfig {
                        name: name.clone(),
                        commit,
                    });
                }
                Err(reason) => eprintln!(
                    "deck-service: AI の構成 {name} を作業セッションに渡さない（{reason}）"
                ),
            }
        }
        resolved
    }
}

/// `<base>/current` を commit のフォルダに解き、`wanted` のフォルダの実際のパスを返す。
fn resolve_repo(base: &Path, wanted: &[String]) -> Result<(String, Vec<PathBuf>), &'static str> {
    let base = base.canonicalize().map_err(|_| "置き場所がない")?;
    let commit_dir = base
        .join("current")
        .canonicalize()
        .map_err(|_| "current がない")?;
    let commit = commit_dir
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| is_commit(name))
        .filter(|_| commit_dir.parent() == Some(base.as_path()) && commit_dir.is_dir())
        .ok_or("current が commit のフォルダを指していない")?
        .to_string();
    let mut dirs = Vec::with_capacity(wanted.len());
    for plugin in wanted {
        if !plugin_dir_ok(plugin) {
            return Err("プラグインのフォルダの形が違う");
        }
        let path = commit_dir
            .join(plugin)
            .canonicalize()
            .map_err(|_| "設定のプラグインのフォルダがない")?;
        if !path.starts_with(&commit_dir) || !path.is_dir() {
            return Err("設定のプラグインのフォルダが commit のフォルダの外を指す");
        }
        dirs.push(path);
    }
    Ok((commit, dirs))
}

/// git の commit の ID（SHA-1 か SHA-256 の16進、小文字）。
fn is_commit(name: &str) -> bool {
    matches!(name.len(), 40 | 64)
        && name
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(json: &str) -> Result<Vec<AgentRepoConfig>, String> {
        let repos: Vec<AgentRepoConfig> =
            serde_json::from_str(json).map_err(|error| error.to_string())?;
        check_agent_repos(&repos)?;
        Ok(repos)
    }

    #[test]
    fn a_full_entry_parses_and_defaults_fill_in() {
        let repos = repo(
            r#"[{"name": "skills", "path": "/srv/skills", "remote": "git@example.invalid:o/s.git",
                 "plugins": {"projectdeck": ["plugins/project-dev"], "other": []},
                 "interval_secs": 120, "keep": 5}]"#,
        )
        .unwrap();
        assert_eq!(repos[0].branch(), "main");
        assert_eq!(repos[0].plugins["projectdeck"], ["plugins/project-dev"]);
        let minimal = repo(r#"[{"name": "s", "path": "/srv/s"}]"#).unwrap();
        assert_eq!(minimal[0].keep, None);
        assert!(minimal[0].plugins.is_empty());
    }

    #[test]
    fn bad_entries_are_refused() {
        for bad in [
            r#"[{"name": "-s", "path": "/s"}]"#,
            r#"[{"name": "a/b", "path": "/s"}]"#,
            r#"[{"name": "s", "path": "relative"}]"#,
            r#"[{"name": "s", "path": "/s", "remote": "--upload-pack=x"}]"#,
            r#"[{"name": "s", "path": "/s", "branch": "../x"}]"#,
            r#"[{"name": "s", "path": "/s", "interval_secs": 10}]"#,
            r#"[{"name": "s", "path": "/s", "keep": 1}]"#,
            r#"[{"name": "s", "path": "/s", "keep": 101}]"#,
            r#"[{"name": "s", "path": "/s", "plugins": {"p": ["../outside"]}}]"#,
            r#"[{"name": "s", "path": "/s", "plugins": {"p": ["/abs"]}}]"#,
            r#"[{"name": "s", "path": "/s", "plugins": {"p": ["a//b"]}}]"#,
            r#"[{"name": "s", "path": "/s", "plugins": {"p": [".hidden"]}}]"#,
            r#"[{"name": "s", "path": "/s", "plugins": {"-p": ["a"]}}]"#,
            r#"[{"name": "s", "path": "/s"}, {"name": "s", "path": "/t"}]"#,
            r#"[{"name": "s", "path": "/s", "token": "x"}]"#,
        ] {
            assert!(repo(bad).is_err(), "{bad}");
        }
    }

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    /// `<dir>/skills/<commit>/plugins/{dev,common}` と、`current` のリンク。
    fn layout(dir: &Path, commit: &str) {
        for plugin in ["plugins/dev", "plugins/common"] {
            std::fs::create_dir_all(dir.join("skills").join(commit).join(plugin)).unwrap();
        }
    }

    fn point(dir: &Path, target: &str) {
        let link = dir.join("skills").join("current");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    fn plugins(dir: &Path) -> AgentPlugins {
        let repos = repo(
            r#"[{"name": "skills", "path": "/srv/skills",
                 "plugins": {"p": ["plugins/dev", "plugins/common"], "empty": []}},
                {"name": "none", "path": "/srv/none"}]"#,
        )
        .unwrap();
        AgentPlugins::new(Some(dir.to_path_buf()), &repos)
    }

    #[test]
    fn resolve_follows_current_to_the_commit_folder_at_launch() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        layout(&dir, A);
        layout(&dir, B);
        point(&dir, A);
        let plugins = plugins(&dir);
        let first = plugins.resolve("p");
        let commit_a = dir.join("skills").join(A);
        assert_eq!(
            first.dirs,
            [
                commit_a.join("plugins/dev"),
                commit_a.join("plugins/common")
            ]
        );
        assert_eq!(
            first.used,
            [UsedAgentConfig {
                name: "skills".into(),
                commit: A.into()
            }]
        );
        assert_eq!(first.used[0].short(), "skills@aaaaaaaaaaaa");
        // 起動のあとに current が付け替わっても、渡したパスは前の commit のまま。次の起動は新しい commit。
        point(&dir, B);
        assert!(first.dirs[0].starts_with(&commit_a));
        assert_eq!(plugins.resolve("p").used[0].commit, B);
        // プラグインを決めていない企画・空の企画には渡さない。
        assert_eq!(plugins.resolve("other"), ResolvedPlugins::default());
        assert_eq!(plugins.resolve("empty"), ResolvedPlugins::default());
    }

    #[test]
    fn nothing_is_passed_when_the_folder_is_not_ready() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let plugins = plugins(&dir);
        // 置き場所も current もない。
        assert_eq!(plugins.resolve("p"), ResolvedPlugins::default());
        layout(&dir, A);
        assert_eq!(plugins.resolve("p"), ResolvedPlugins::default());
        // current が commit の名前でないフォルダ・ほかの場所・書きかけを指す。
        std::fs::create_dir_all(dir.join("skills/.partial-x/plugins/dev")).unwrap();
        point(&dir, ".partial-x");
        assert_eq!(plugins.resolve("p"), ResolvedPlugins::default());
        std::fs::create_dir_all(dir.join("elsewhere").join(A).join("plugins/dev")).unwrap();
        point(&dir, &dir.join("elsewhere").join(A).display().to_string());
        assert_eq!(plugins.resolve("p"), ResolvedPlugins::default());
        // 設定のプラグインのフォルダが commit にない。
        std::fs::create_dir_all(dir.join("skills").join(B).join("plugins/dev")).unwrap();
        point(&dir, B);
        assert_eq!(plugins.resolve("p"), ResolvedPlugins::default());
        // 置き場所を決めていなければ、何も渡さない。
        point(&dir, A);
        assert!(!plugins.resolve("p").dirs.is_empty());
        let repos =
            repo(r#"[{"name": "skills", "path": "/s", "plugins": {"p": ["plugins/dev"]}}]"#)
                .unwrap();
        let unset = AgentPlugins::new(None, &repos);
        assert!(unset.is_empty());
        assert_eq!(unset.resolve("p"), ResolvedPlugins::default());
    }

    #[test]
    fn the_folder_must_be_set_when_plugins_are_written() {
        let with = repo(r#"[{"name": "s", "path": "/s", "plugins": {"p": ["a"]}}]"#).unwrap();
        let without = repo(r#"[{"name": "s", "path": "/s"}]"#).unwrap();
        assert!(check_agent_config_dir(None, &with).is_err());
        assert!(check_agent_config_dir(None, &without).is_ok());
        assert!(check_agent_config_dir(Some(Path::new("/deck/agent-config")), &with).is_ok());
        assert!(check_agent_config_dir(Some(Path::new("agent-config")), &with).is_err());
        assert!(check_agent_config_dir(Some(Path::new("/a\nb")), &without).is_err());
    }
}
