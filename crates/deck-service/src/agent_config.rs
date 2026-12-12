//! AI の構成（skill のプラグインなど）を置いた別リポジトリの設定（`agent_repos`）。
//!
//! clone・書き出し・確かめ・`current` の付け替えは `deploy/deckctl agent-sync` が行う
//! （docs/agent-config.md）。deckctl は同じ決まりを自分でも確かめるので、ここを変えたら
//! deckctl の `agent_repos` も合わせる。

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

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
}
