//! 動いたまま入れ替えられる、企画の一覧。GitHub を読み書きする部品（[`crate::GitHubSource`]・
//! [`crate::GitHubBoards`]・[`crate::GitHubIssueWriter`]）が1つを共有する。
//!
//! どの仕事も、始めに [`ProjectCatalog::snapshot`] を1回だけ取り、終わりまでそれを使う。途中で一覧が
//! 入れ替わっても、その回の結果に新しい企画と古い企画が混ざらず、次の回から新しい一覧になる。

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use deck_api::RepoRef;

use crate::ProjectConfig;

/// ある時点の企画の一覧と、リポジトリごとの起点の枝。2つはいつも一緒に入れ替わる。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogSnapshot {
    projects: Vec<ProjectConfig>,
    /// 鍵は `owner/name`（小文字）。
    bases: HashMap<String, String>,
}

impl CatalogSnapshot {
    /// `bases` は、既定ブランチと違う枝から作業を始めるリポジトリの分だけを渡す。
    pub fn new(
        projects: Vec<ProjectConfig>,
        bases: impl IntoIterator<Item = (RepoRef, String)>,
    ) -> Self {
        Self {
            projects,
            bases: bases
                .into_iter()
                .map(|(repo, base)| (repo_key(&repo), base))
                .collect(),
        }
    }

    pub fn projects(&self) -> &[ProjectConfig] {
        &self.projects
    }

    /// `repo` の起点の枝。決めていなければ `None`（既定ブランチ）。
    pub fn base(&self, repo: &RepoRef) -> Option<&str> {
        self.bases.get(&repo_key(repo)).map(String::as_str)
    }
}

/// GitHub は owner とリポジトリの名前の大文字と小文字を区別しない。
fn repo_key(repo: &RepoRef) -> String {
    format!("{}/{}", repo.owner, repo.name).to_ascii_lowercase()
}

/// 共有する企画の一覧。複製は同じ一覧を指し、どれか1つの [`ProjectCatalog::replace`] が全部に効く。
#[derive(Debug, Clone, Default)]
pub struct ProjectCatalog(Arc<RwLock<Arc<CatalogSnapshot>>>);

impl ProjectCatalog {
    pub fn new(snapshot: CatalogSnapshot) -> Self {
        Self(Arc::new(RwLock::new(Arc::new(snapshot))))
    }

    /// 今の一覧。あとで入れ替わっても、返した写しは変わらない。
    pub fn snapshot(&self) -> Arc<CatalogSnapshot> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// 一覧を入れ替える。もう写しを取った仕事は、前の一覧のまま終わる。
    pub fn replace(&self, snapshot: CatalogSnapshot) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(snapshot);
    }
}

impl From<Vec<ProjectConfig>> for ProjectCatalog {
    fn from(projects: Vec<ProjectConfig>) -> Self {
        Self::new(CatalogSnapshot::new(projects, []))
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{Column, ProjectId};

    use super::*;

    fn repo(owner: &str, name: &str) -> RepoRef {
        RepoRef {
            owner: owner.into(),
            name: name.into(),
        }
    }

    fn project(id: &str) -> ProjectConfig {
        ProjectConfig {
            id: ProjectId(id.into()),
            name: id.into(),
            column: Column::InProgress,
            priority: None,
            tags: Vec::new(),
            repos: vec![repo("o", id)],
            board: None,
        }
    }

    #[test]
    fn a_snapshot_stays_while_every_clone_sees_the_replacement() {
        let catalog = ProjectCatalog::from(vec![project("a")]);
        let shared = catalog.clone();
        let before = shared.snapshot();
        catalog.replace(CatalogSnapshot::new(
            vec![project("a"), project("b")],
            [(repo("O", "B"), "develop".to_string())],
        ));
        assert_eq!(before.projects(), [project("a")]);
        assert_eq!(before.base(&repo("o", "b")), None);
        let after = shared.snapshot();
        assert_eq!(after.projects(), [project("a"), project("b")]);
        // 大文字と小文字は区別しない。
        assert_eq!(after.base(&repo("o", "b")), Some("develop"));
        assert_eq!(after.base(&repo("o", "a")), None);
    }
}
