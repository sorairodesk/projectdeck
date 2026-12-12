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

/// skill の名前の長さの上限。
const MAX_SKILL_NAME_LEN: usize = 128;

/// 1つの企画の `before_push`・`cross_lane`・`review` それぞれに書ける数の上限。
const MAX_SKILLS: usize = 8;

/// 独立レビューに足す決まりのファイル1つの大きさの上限（バイト）。超えたものは足さない。
pub const MAX_REVIEW_GUIDE_BYTES: u64 = 64 * 1024;

/// 企画ごとに、作業セッションとレビューに知らせる skill。中身はこのリポジトリに書かず、名前とファイルの
/// 道のりだけを設定に書く。
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSkills {
    /// push の前に使う skill の名前（`plugin:skill` の形）。作業セッションのシステムプロンプトに名前を書く。
    #[serde(default)]
    pub before_push: Vec<String>,
    /// 区画をまたぐ変更の前に使う skill の名前。
    #[serde(default)]
    pub cross_lane: Vec<String>,
    /// 独立レビューの指示の後ろに足す skill の本文のファイル（リポジトリの中の相対の道のりで、`.md`）。
    #[serde(default)]
    pub review: Vec<String>,
}

impl AgentSkills {
    fn check(&self, name: &str, project: &str, has_plugins: bool) -> Result<(), String> {
        for (key, list) in [
            ("before_push", &self.before_push),
            ("cross_lane", &self.cross_lane),
            ("review", &self.review),
        ] {
            if list.len() > MAX_SKILLS {
                return Err(format!(
                    "agent_repos の {name} の skills の {project} の {key} は{MAX_SKILLS}個までにする"
                ));
            }
        }
        if let Some(bad) = self
            .before_push
            .iter()
            .chain(&self.cross_lane)
            .find(|skill| !skill_name_ok(skill))
        {
            return Err(format!(
                "agent_repos の {name} の skills の名前は英数字と . _ - :（plugin:skill の形）で書く: {bad:?}"
            ));
        }
        if !(self.before_push.is_empty() && self.cross_lane.is_empty()) && !has_plugins {
            return Err(format!(
                "agent_repos の {name} の skills の {project} に before_push か cross_lane を書くときは、同じ企画の plugins も書く"
            ));
        }
        if let Some(bad) = self
            .review
            .iter()
            .find(|file| !plugin_dir_ok(file) || !file.ends_with(".md"))
        {
            return Err(format!(
                "agent_repos の {name} の skills の review は、リポジトリの中の .md のファイルの相対の道のりで書く: {bad:?}"
            ));
        }
        Ok(())
    }
}

/// skill の名前。`plugin:skill` か `skill` で、各部分は英数字で始まり、英数字と `.` `_` `-` だけ。
fn skill_name_ok(name: &str) -> bool {
    let part_ok = |part: &str| {
        part.starts_with(|c: char| c.is_ascii_alphanumeric())
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    name.len() <= MAX_SKILL_NAME_LEN
        && match name.split_once(':') {
            Some((plugin, skill)) => part_ok(plugin) && part_ok(skill),
            None => part_ok(name),
        }
}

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
    /// 企画の ID ごとに、作業セッションとレビューに知らせる skill（[`AgentSkills`]）。
    #[serde(default)]
    pub skills: BTreeMap<String, AgentSkills>,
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
        for (project, skills) in &self.skills {
            if !deck_api::is_plain_id(project) {
                return Err(format!(
                    "agent_repos の {name} の skills の企画の ID の形が違う: {project:?}"
                ));
            }
            let has_plugins = self
                .plugins
                .get(project)
                .is_some_and(|dirs| !dirs.is_empty());
            skills.check(name, project, has_plugins)?;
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
        None if repos
            .iter()
            .any(|repo| !repo.plugins.is_empty() || !repo.skills.is_empty()) =>
        {
            return Err(
                "agent_repos の plugins か skills を書くときは、置き場所の agent_config_dir（deckctl の DECK_HOME/agent-config）も書く"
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
    /// 設定の順の別リポジトリ（プラグインか skill を書いたものだけ）。
    repos: Vec<RepoUse>,
    /// 設定の順の、すべての別リポジトリの名前（ハーネスを探す先。docs/harness.md）。
    names: Vec<String>,
}

#[derive(Debug, Clone)]
struct RepoUse {
    name: String,
    plugins: BTreeMap<String, Vec<String>>,
    skills: BTreeMap<String, AgentSkills>,
}

/// 1つの起動に渡すもの。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedPlugins {
    /// `--plugin-dir` に渡すフォルダ（commit のフォルダの中の実際のパス）。
    pub dirs: Vec<PathBuf>,
    /// 使った別リポジトリの名前と commit。
    pub used: Vec<UsedAgentConfig>,
    /// システムプロンプトに足す、使う skill の名前の案内（[`AgentSkills`] の `before_push`・`cross_lane`）。
    /// 渡せたプラグインの別リポジトリの分だけ書く（渡せなかった skill の名前は書かない）。
    pub guide: Option<String>,
}

/// 独立レビュー1回に足すもの。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedReview {
    /// 指示の後ろに足す skill の本文のファイル（commit のフォルダの中の実際のパス）。
    pub files: Vec<PathBuf>,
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
        let names = repos.iter().map(|repo| repo.name.clone()).collect();
        let repos = repos
            .iter()
            .filter(|repo| !repo.plugins.is_empty() || !repo.skills.is_empty())
            .map(|repo| RepoUse {
                name: repo.name.clone(),
                plugins: repo.plugins.clone(),
                skills: repo.skills.clone(),
            })
            .collect();
        Self { dir, repos, names }
    }

    pub fn is_empty(&self) -> bool {
        self.dir.is_none() || self.names.is_empty()
    }

    /// 今選べるハーネス：各別リポジトリの今の `current` の `harnesses/` にあって、読めて決まりを守るもの
    /// （設定の順、その中は名前の順）。`current` がない・`harnesses/` が決まりを守らない別リポジトリは
    /// 出さず、ログに名前だけを出す。
    pub fn harness_choices(&self) -> Vec<deck_api::HarnessChoice> {
        let Some(dir) = &self.dir else {
            return Vec::new();
        };
        let mut choices = Vec::new();
        for repo in &self.names {
            let found = current_commit(&dir.join(repo))
                .map_err(str::to_string)
                .and_then(|(commit, commit_dir)| {
                    let names = crate::harness::check_harnesses(&commit_dir)?;
                    names
                        .iter()
                        .map(|name| crate::harness::load_harness(&commit_dir, name))
                        .collect::<Result<Vec<_>, _>>()
                        .map(|loaded| (commit, loaded))
                });
            match found {
                Ok((commit, loaded)) => {
                    choices.extend(loaded.into_iter().map(|harness| deck_api::HarnessChoice {
                        harness: deck_api::HarnessRef {
                            repo: repo.clone(),
                            name: harness.name,
                        },
                        commit: commit.clone(),
                        description: harness.description,
                    }))
                }
                Err(reason) if reason == "current がない" || reason == "置き場所がない" =>
                    {}
                Err(reason) => {
                    eprintln!(
                        "deck-service: AI の構成 {repo} のハーネスを選べるものに出さない（{reason}）"
                    )
                }
            }
        }
        choices
    }

    /// 選んだハーネスを、今の `current` で読む。読めなければ理由を返す（その企画の作業は始めない）。
    pub fn load_harness(
        &self,
        harness: &deck_api::HarnessRef,
    ) -> Result<(UsedAgentConfig, crate::LoadedHarness), String> {
        let dir = self.dir.as_ref().ok_or("AI の構成の置き場所がない")?;
        if !self.names.contains(&harness.repo) {
            return Err(format!("設定にない別リポジトリ: {}", harness.repo));
        }
        let (commit, commit_dir) =
            current_commit(&dir.join(&harness.repo)).map_err(str::to_string)?;
        let loaded = crate::harness::load_harness(&commit_dir, &harness.name)?;
        Ok((
            UsedAgentConfig {
                name: harness.repo.clone(),
                commit,
            },
            loaded,
        ))
    }

    /// 企画 `project` のプラグインを、今の `current` で解く。用意がない別リポジトリ（`current` がない、
    /// 決まりの外を指す、書いたフォルダがない）は渡さず、ログに名前だけを出す。
    pub fn resolve(&self, project: &str) -> ResolvedPlugins {
        let mut resolved = ResolvedPlugins::default();
        let Some(dir) = &self.dir else {
            return resolved;
        };
        let (mut before_push, mut cross_lane) = (Vec::new(), Vec::new());
        for repo in &self.repos {
            let name = &repo.name;
            let Some(wanted) = repo.plugins.get(project).filter(|dirs| !dirs.is_empty()) else {
                continue;
            };
            match resolve_repo(&dir.join(name), wanted) {
                Ok((commit, dirs)) => {
                    resolved.dirs.extend(dirs);
                    resolved.used.push(UsedAgentConfig {
                        name: name.clone(),
                        commit,
                    });
                    if let Some(skills) = repo.skills.get(project) {
                        before_push.extend(skills.before_push.iter().cloned());
                        cross_lane.extend(skills.cross_lane.iter().cloned());
                    }
                }
                Err(reason) => eprintln!(
                    "deck-service: AI の構成 {name} を作業セッションに渡さない（{reason}）"
                ),
            }
        }
        resolved.guide = skill_guide(&before_push, &cross_lane);
        resolved
    }

    /// 企画 `project` の独立レビューに足す skill の本文のファイルを、今の `current` で解く。用意がない
    /// 別リポジトリ（`current` がない、ファイルがない・大きすぎる・commit のフォルダの外を指す）は足さず、
    /// ログに名前だけを出す（レビューは組み込みの指示だけで続ける）。
    pub fn resolve_review(&self, project: &str) -> ResolvedReview {
        let mut resolved = ResolvedReview::default();
        let Some(dir) = &self.dir else {
            return resolved;
        };
        for repo in &self.repos {
            let name = &repo.name;
            let Some(wanted) = repo
                .skills
                .get(project)
                .map(|skills| &skills.review)
                .filter(|files| !files.is_empty())
            else {
                continue;
            };
            match resolve_review_files(&dir.join(name), wanted) {
                Ok((commit, files)) => {
                    resolved.files.extend(files);
                    resolved.used.push(UsedAgentConfig {
                        name: name.clone(),
                        commit,
                    });
                }
                Err(reason) => {
                    eprintln!("deck-service: AI の構成 {name} をレビューに足さない（{reason}）")
                }
            }
        }
        resolved
    }
}

/// 作業セッションのシステムプロンプトに足す、skill の名前の案内。名前は設定で形を確かめたもので、
/// skill の中身は書かない。
fn skill_guide(before_push: &[String], cross_lane: &[String]) -> Option<String> {
    let list = |names: &[String]| {
        names
            .iter()
            .map(|name| format!("`{name}`"))
            .collect::<Vec<_>>()
            .join("・")
    };
    let mut lines = Vec::new();
    if !before_push.is_empty() {
        lines.push(format!(
            "- push の前に、{} を使って確かめてください。",
            list(before_push)
        ));
    }
    if !cross_lane.is_empty() {
        lines.push(format!(
            "- ほかの区画（docs/lanes.md）のファイルも変える前に、{} を使ってください。",
            list(cross_lane)
        ));
    }
    if lines.is_empty() {
        return None;
    }
    Some(format!(
        "［AI の構成］この企画では、読み込んだプラグインの次の skill を使ってください。\n{}",
        lines.join("\n")
    ))
}

/// `<base>/current` を commit のフォルダに解く。
fn current_commit(base: &Path) -> Result<(String, PathBuf), &'static str> {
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
    Ok((commit, commit_dir))
}

/// `<base>/current` を commit のフォルダに解き、`wanted` のレビューの決まりのファイルの実際のパスを返す。
fn resolve_review_files(
    base: &Path,
    wanted: &[String],
) -> Result<(String, Vec<PathBuf>), &'static str> {
    let (commit, commit_dir) = current_commit(base)?;
    let mut files = Vec::with_capacity(wanted.len());
    for file in wanted {
        if !plugin_dir_ok(file) || !file.ends_with(".md") {
            return Err("レビューの決まりのファイルの形が違う");
        }
        let path = commit_dir
            .join(file)
            .canonicalize()
            .map_err(|_| "設定のレビューの決まりのファイルがない")?;
        if !path.starts_with(&commit_dir) {
            return Err("設定のレビューの決まりのファイルが commit のフォルダの外を指す");
        }
        let meta =
            std::fs::metadata(&path).map_err(|_| "設定のレビューの決まりのファイルがない")?;
        if !meta.is_file() {
            return Err("設定のレビューの決まりがファイルでない");
        }
        if meta.len() > MAX_REVIEW_GUIDE_BYTES {
            return Err("設定のレビューの決まりのファイルが大きすぎる");
        }
        files.push(path);
    }
    Ok((commit, files))
}

/// `<base>/current` を commit のフォルダに解き、`wanted` のフォルダの実際のパスを返す。
fn resolve_repo(base: &Path, wanted: &[String]) -> Result<(String, Vec<PathBuf>), &'static str> {
    let (commit, commit_dir) = current_commit(base)?;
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
            r#"[{"name": "s", "path": "/s", "skills": {"p": {"before_push": ["a:b"]}}}]"#,
            r#"[{"name": "s", "path": "/s", "plugins": {"p": ["a"]}, "skills": {"p": {"before_push": ["a b"]}}}]"#,
            r#"[{"name": "s", "path": "/s", "plugins": {"p": ["a"]}, "skills": {"p": {"cross_lane": ["a:b:c"]}}}]"#,
            r#"[{"name": "s", "path": "/s", "plugins": {"p": ["a"]}, "skills": {"p": {"cross_lane": ["`x`"]}}}]"#,
            r#"[{"name": "s", "path": "/s", "skills": {"p": {"review": ["../x.md"]}}}]"#,
            r#"[{"name": "s", "path": "/s", "skills": {"p": {"review": ["review/SKILL.txt"]}}}]"#,
            r#"[{"name": "s", "path": "/s", "skills": {"-p": {"review": ["a.md"]}}}]"#,
            r#"[{"name": "s", "path": "/s", "skills": {"p": {"prompt": "x"}}}]"#,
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
    fn skills_parse_and_name_only_what_was_given() {
        let repos = repo(
            r#"[{"name": "skills", "path": "/srv/skills",
                 "plugins": {"p": ["plugins/dev"]},
                 "skills": {"p": {"before_push": ["dev:check", "lint"], "cross_lane": ["dev:lanes"],
                                  "review": ["review/SKILL.md"]},
                            "q": {"review": ["review/SKILL.md"]}}}]"#,
        )
        .unwrap();
        assert_eq!(repos[0].skills["p"].before_push, ["dev:check", "lint"]);
        let guide = skill_guide(
            &repos[0].skills["p"].before_push,
            &repos[0].skills["p"].cross_lane,
        )
        .unwrap();
        assert!(
            guide.contains("push の前に、`dev:check`・`lint` を使って"),
            "{guide}"
        );
        assert!(guide.contains("区画（docs/lanes.md）のファイルも変える前に、`dev:lanes`"));
        assert_eq!(skill_guide(&[], &[]), None);
        let only_push = skill_guide(&["a".into()], &[]).unwrap();
        assert!(!only_push.contains("区画"));
    }

    /// `<dir>/skills/<commit>/` に `plugins/dev` と `review/SKILL.md` を置く。
    fn layout_with_review(dir: &Path, commit: &str, review: &[u8]) -> PathBuf {
        layout(dir, commit);
        let file = dir.join("skills").join(commit).join("review/SKILL.md");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, review).unwrap();
        file
    }

    fn with_skills(dir: &Path) -> AgentPlugins {
        let repos = repo(
            r#"[{"name": "skills", "path": "/srv/skills",
                 "plugins": {"p": ["plugins/dev"]},
                 "skills": {"p": {"before_push": ["dev:check"], "review": ["review/SKILL.md"]}}}]"#,
        )
        .unwrap();
        AgentPlugins::new(Some(dir.to_path_buf()), &repos)
    }

    #[test]
    fn the_guide_comes_only_with_the_plugins_it_names() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let plugins = with_skills(&dir);
        // 用意がなければ、プラグインも skill の名前も渡さない。
        assert_eq!(plugins.resolve("p"), ResolvedPlugins::default());
        layout(&dir, A);
        point(&dir, A);
        let resolved = plugins.resolve("p");
        assert_eq!(resolved.dirs.len(), 1);
        assert!(resolved.guide.unwrap().contains("`dev:check`"));
        // ほかの企画には何もない。
        assert_eq!(plugins.resolve("other"), ResolvedPlugins::default());
    }

    #[test]
    fn review_files_come_from_current_and_are_checked() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let plugins = with_skills(&dir);
        assert_eq!(plugins.resolve_review("p"), ResolvedReview::default());
        let file = layout_with_review(&dir, A, b"rules");
        point(&dir, A);
        let resolved = plugins.resolve_review("p");
        assert_eq!(resolved.files, [file]);
        assert_eq!(resolved.used[0].commit, A);
        assert_eq!(plugins.resolve_review("other"), ResolvedReview::default());

        // 大きすぎるファイルは足さない。
        let big = vec![b'x'; MAX_REVIEW_GUIDE_BYTES as usize + 1];
        layout_with_review(&dir, B, &big);
        point(&dir, B);
        assert_eq!(plugins.resolve_review("p"), ResolvedReview::default());
        // commit のフォルダの外を指すリンクは足さない。
        let outside = dir.join("outside.md");
        std::fs::write(&outside, "x").unwrap();
        let inside = dir.join("skills").join(B).join("review/SKILL.md");
        std::fs::remove_file(&inside).unwrap();
        std::os::unix::fs::symlink(&outside, &inside).unwrap();
        assert_eq!(plugins.resolve_review("p"), ResolvedReview::default());
        // ファイルでなくフォルダなら足さない。
        std::fs::remove_file(&inside).unwrap();
        std::fs::create_dir(&inside).unwrap();
        assert_eq!(plugins.resolve_review("p"), ResolvedReview::default());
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
        let review =
            repo(r#"[{"name": "s", "path": "/s", "skills": {"p": {"review": ["a.md"]}}}]"#)
                .unwrap();
        assert!(check_agent_config_dir(None, &review).is_err());
    }
}
