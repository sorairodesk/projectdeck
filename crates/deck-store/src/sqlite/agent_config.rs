//! 作業セッションの起動に使った AI の構成の表。

use deck_api::{AgentConfigUse, SessionId};
use rusqlite::{Row, params};

use super::SqliteStore;
use super::read::many;
use super::value::time;
use crate::{AgentConfigStore, StoreError};

fn used(row: &Row<'_>) -> Result<AgentConfigUse, StoreError> {
    Ok(AgentConfigUse {
        name: row.get("name")?,
        commit: row.get("commit_id")?,
        at: time(row.get("at")?)?,
    })
}

impl AgentConfigStore for SqliteStore {
    fn agent_config_uses(&self, session: &SessionId) -> Result<Vec<AgentConfigUse>, StoreError> {
        many(
            &self.connection,
            "SELECT name, commit_id, at FROM session_agent_configs WHERE session = ?1
             ORDER BY rowid",
            params![session.0],
            used,
        )
    }

    fn add_agent_config_uses(
        &mut self,
        session: &SessionId,
        uses: &[AgentConfigUse],
    ) -> Result<(), StoreError> {
        let tx = self.connection.transaction()?;
        for entry in uses {
            tx.execute(
                "INSERT INTO session_agent_configs(session, name, commit_id, at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![session.0, entry.name, entry.commit, entry.at.unix_secs()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::Timestamp;

    #[test]
    fn uses_are_kept_per_session_in_launch_order() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = SqliteStore::open(crate::StoreLocation {
            database: dir.path().join("deck.sqlite3"),
            backup_dir: dir.path().join("backups"),
        })
        .unwrap();
        let a = SessionId("a".into());
        let entry = |commit: &str, secs: i64| AgentConfigUse {
            name: "skills".into(),
            commit: commit.into(),
            at: Timestamp::from_unix_secs(secs).unwrap(),
        };
        store.add_agent_config_uses(&a, &[entry("c1", 10)]).unwrap();
        store
            .add_agent_config_uses(&SessionId("b".into()), &[entry("x", 11)])
            .unwrap();
        store.add_agent_config_uses(&a, &[entry("c2", 20)]).unwrap();
        assert_eq!(
            store.agent_config_uses(&a).unwrap(),
            [entry("c1", 10), entry("c2", 20)]
        );
        assert!(
            store
                .agent_config_uses(&SessionId("none".into()))
                .unwrap()
                .is_empty()
        );
    }
}
