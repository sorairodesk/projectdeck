//! 動いたまま入れ替えられる、企画の一覧。GitHub を読み書きする部品（[`crate::GitHubSource`]・
//! [`crate::GitHubBoards`]・[`crate::GitHubIssueWriter`]）が1つを共有する。
//!
//! どの仕事も、始めに [`ProjectCatalog::snapshot`] を1回だけ取り、終わりまでそれを使う。途中で一覧が
//! 入れ替わっても、その回の結果に新しい企画と古い企画が混ざらず、次の回から新しい一覧になる。

use std::sync::{Arc, RwLock};

use crate::ProjectConfig;

/// ある時点の企画の一覧。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogSnapshot {
    projects: Vec<ProjectConfig>,
}

impl CatalogSnapshot {
    pub fn new(projects: Vec<ProjectConfig>) -> Self {
        Self { projects }
    }

    pub fn projects(&self) -> &[ProjectConfig] {
        &self.projects
    }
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
        Self::new(CatalogSnapshot::new(projects))
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{Column, ProjectId, RepoRef};

    use super::*;

    fn project(id: &str) -> ProjectConfig {
        ProjectConfig {
            id: ProjectId(id.into()),
            name: id.into(),
            column: Column::InProgress,
            priority: None,
            tags: Vec::new(),
            repos: vec![RepoRef {
                owner: "o".into(),
                name: id.into(),
            }],
            board: None,
        }
    }

    #[test]
    fn a_snapshot_stays_while_every_clone_sees_the_replacement() {
        let catalog = ProjectCatalog::from(vec![project("a")]);
        let shared = catalog.clone();
        let before = shared.snapshot();
        catalog.replace(CatalogSnapshot::new(vec![project("a"), project("b")]));
        assert_eq!(before.projects(), [project("a")]);
        assert_eq!(shared.snapshot().projects(), [project("a"), project("b")]);
    }
}
