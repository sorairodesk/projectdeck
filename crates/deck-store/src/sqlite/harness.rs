//! 企画ごとに選んだハーネスの表（#296）。

use deck_api::{HarnessRef, ProjectHarness, ProjectId, Timestamp};
use rusqlite::{Row, params};

use super::SqliteStore;
use super::read::many;
use super::value::time;
use crate::{HarnessStore, StoreError};

fn selected(row: &Row<'_>) -> Result<ProjectHarness, StoreError> {
    Ok(ProjectHarness {
        project: ProjectId(row.get("project")?),
        harness: HarnessRef {
            repo: row.get("repo")?,
            name: row.get("name")?,
        },
        updated_at: time(row.get("updated_at")?)?,
    })
}

impl HarnessStore for SqliteStore {
    fn project_harnesses(&self) -> Result<Vec<ProjectHarness>, StoreError> {
        many(
            &self.connection,
            "SELECT project, repo, name, updated_at FROM project_harness ORDER BY project",
            params![],
            selected,
        )
    }

    fn set_project_harness(
        &mut self,
        project: &ProjectId,
        harness: Option<&HarnessRef>,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        match harness {
            Some(harness) => self.connection.execute(
                "INSERT INTO project_harness(project, repo, name, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(project) DO UPDATE SET
                     repo = excluded.repo, name = excluded.name, updated_at = excluded.updated_at",
                params![project.0, harness.repo, harness.name, at.unix_secs()],
            )?,
            None => self.connection.execute(
                "DELETE FROM project_harness WHERE project = ?1",
                params![project.0],
            )?,
        };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_selection_is_kept_replaced_and_removed_per_project() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = SqliteStore::open(crate::StoreLocation {
            database: dir.path().join("deck.sqlite3"),
            backup_dir: dir.path().join("backups"),
        })
        .unwrap();
        let at = |secs: i64| Timestamp::from_unix_secs(secs).unwrap();
        let pick = |name: &str| HarnessRef {
            repo: "skills".into(),
            name: name.into(),
        };
        let b = ProjectId("b".into());
        let a = ProjectId("a".into());
        store
            .set_project_harness(&b, Some(&pick("loop")), at(10))
            .unwrap();
        store
            .set_project_harness(&a, Some(&pick("loop")), at(11))
            .unwrap();
        store
            .set_project_harness(&a, Some(&pick("graph")), at(12))
            .unwrap();
        assert_eq!(
            store.project_harnesses().unwrap(),
            [
                ProjectHarness {
                    project: a.clone(),
                    harness: pick("graph"),
                    updated_at: at(12),
                },
                ProjectHarness {
                    project: b.clone(),
                    harness: pick("loop"),
                    updated_at: at(10),
                },
            ]
        );
        store.set_project_harness(&a, None, at(13)).unwrap();
        store.set_project_harness(&a, None, at(14)).unwrap();
        assert_eq!(store.project_harnesses().unwrap().len(), 1);
    }
}
