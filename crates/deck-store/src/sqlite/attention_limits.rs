//! 企画ごとの判断待ちの上限と1日の目安の表（#272）。

use deck_api::{ProjectAttentionLimit, ProjectId, Timestamp};
use rusqlite::{Connection, Row, params};

use super::SqliteStore;
use super::read::many;
use super::value::time;
use crate::{AttentionLimitStore, StoreError};

fn limit(row: &Row<'_>) -> Result<ProjectAttentionLimit, StoreError> {
    let hold_limit: i64 = row.get("hold_limit")?;
    let daily_target: Option<i64> = row.get("daily_target")?;
    Ok(ProjectAttentionLimit {
        project: ProjectId(row.get("project")?),
        // 書くときに 1 以上を確かめている。手で書き換えた行でも読めるように、範囲の外は寄せる。
        hold_limit: u32::try_from(hold_limit.max(1)).unwrap_or(u32::MAX),
        daily_target: daily_target
            .filter(|n| *n > 0)
            .map(|n| u32::try_from(n).unwrap_or(u32::MAX)),
        updated_at: time(row.get("updated_at")?)?,
    })
}

/// 決めた企画の上限と目安（企画の ID の順）。
pub(super) fn read(c: &Connection) -> Result<Vec<ProjectAttentionLimit>, StoreError> {
    many(
        c,
        "SELECT project, hold_limit, daily_target, updated_at FROM project_attention_limits
         ORDER BY project",
        params![],
        limit,
    )
}

impl AttentionLimitStore for SqliteStore {
    fn set_attention_limit(
        &mut self,
        project: &ProjectId,
        limit: Option<(u32, Option<u32>)>,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        match limit {
            Some((hold_limit, daily_target)) => self.connection.execute(
                "INSERT INTO project_attention_limits(project, hold_limit, daily_target, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(project) DO UPDATE SET
                     hold_limit = excluded.hold_limit, daily_target = excluded.daily_target,
                     updated_at = excluded.updated_at",
                params![project.0, hold_limit, daily_target, at.unix_secs()],
            )?,
            None => self.connection.execute(
                "DELETE FROM project_attention_limits WHERE project = ?1",
                params![project.0],
            )?,
        };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::DeckStore;

    use super::*;

    #[test]
    fn a_limit_is_kept_replaced_and_removed_per_project() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = SqliteStore::open(crate::StoreLocation {
            database: dir.path().join("deck.sqlite3"),
            backup_dir: dir.path().join("backups"),
        })
        .unwrap();
        let at = |secs: i64| Timestamp::from_unix_secs(secs).unwrap();
        let a = ProjectId("a".into());
        let b = ProjectId("b".into());
        let rev = store.state().unwrap().rev;
        store
            .set_attention_limit(&b, Some((5, Some(20))), at(10))
            .unwrap();
        store
            .set_attention_limit(&a, Some((3, None)), at(11))
            .unwrap();
        store
            .set_attention_limit(&a, Some((4, Some(8))), at(12))
            .unwrap();
        let state = store.state().unwrap();
        assert_eq!(state.rev, rev, "出来事ではないので rev は進めない");
        assert_eq!(
            state.attention_limits,
            [
                ProjectAttentionLimit {
                    project: a.clone(),
                    hold_limit: 4,
                    daily_target: Some(8),
                    updated_at: at(12),
                },
                ProjectAttentionLimit {
                    project: b.clone(),
                    hold_limit: 5,
                    daily_target: Some(20),
                    updated_at: at(10),
                },
            ]
        );
        store.set_attention_limit(&a, None, at(13)).unwrap();
        store.set_attention_limit(&a, None, at(14)).unwrap();
        assert_eq!(store.state().unwrap().attention_limits.len(), 1);
    }
}
