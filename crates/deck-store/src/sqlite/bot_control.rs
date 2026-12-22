//! Bot 一時停止（#773）の永続表（[`BotControlStore`]）。

use rusqlite::{OptionalExtension, params};

use super::SqliteStore;
use super::read::many;
use crate::{BotControlCommit, BotControlRow, BotControlStore, BotTable, StoreError};

impl BotControlStore for SqliteStore {
    fn bot_control_load(&self) -> Result<Option<BotControlRow>, StoreError> {
        Ok(self
            .connection
            .query_row(
                "SELECT revision, body FROM bot_control WHERE id = 1",
                [],
                |row| {
                    Ok(BotControlRow {
                        revision: row.get(0)?,
                        body: row.get(1)?,
                    })
                },
            )
            .optional()?)
    }

    fn bot_control_commit(&mut self, commit: &BotControlCommit) -> Result<i64, StoreError> {
        let tx = self.write_transaction()?;
        let current: Option<i64> = tx
            .query_row("SELECT revision FROM bot_control WHERE id = 1", [], |row| {
                row.get(0)
            })
            .optional()?;
        let revision = current.unwrap_or(0);
        let at = commit.at.unix_secs();
        let mut next = revision;
        if let Some(body) = &commit.control {
            if revision != commit.expected_revision {
                return Err(StoreError::Conflict(format!(
                    "bot 制御の版が違う（今は {revision}、要求は {}）",
                    commit.expected_revision
                )));
            }
            next = revision + 1;
            tx.execute(
                "INSERT INTO bot_control(id, revision, body, updated_at) VALUES (1, ?1, ?2, ?3)
                 ON CONFLICT(id) DO UPDATE SET revision = ?1, body = ?2, updated_at = ?3",
                params![next, body, at],
            )?;
        }
        for body in &commit.audit {
            tx.execute(
                "INSERT INTO bot_control_audit(at, body) VALUES (?1, ?2)",
                params![at, body],
            )?;
        }
        for (table, id, body) in &commit.docs {
            let name = table.table_name();
            if *table == BotTable::Requests {
                let exists: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM bot_control_requests WHERE id = ?1)",
                    [id],
                    |row| row.get(0),
                )?;
                if exists {
                    return Err(StoreError::Conflict(format!("要求 {id} はもう記録した")));
                }
            }
            tx.execute(
                &format!(
                    "INSERT INTO {name}(id, body, updated_at) VALUES (?1, ?2, ?3)
                     ON CONFLICT(id) DO UPDATE SET body = ?2, updated_at = ?3"
                ),
                params![id, body, at],
            )?;
        }
        for (table, id) in &commit.remove {
            tx.execute(
                &format!("DELETE FROM {} WHERE id = ?1", table.table_name()),
                [id],
            )?;
        }
        tx.commit()?;
        Ok(next)
    }

    fn bot_doc(&self, table: BotTable, id: &str) -> Result<Option<String>, StoreError> {
        let sql = format!("SELECT body FROM {} WHERE id = ?1", table.table_name());
        Ok(self
            .connection
            .query_row(&sql, [id], |row| row.get(0))
            .optional()?)
    }

    fn bot_docs(&self, table: BotTable) -> Result<Vec<(String, String)>, StoreError> {
        let sql = format!("SELECT id, body FROM {} ORDER BY id", table.table_name());
        many(&self.connection, &sql, [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
    }

    fn bot_audit(&self, limit: usize) -> Result<Vec<String>, StoreError> {
        many(
            &self.connection,
            "SELECT body FROM bot_control_audit ORDER BY seq DESC LIMIT ?1",
            [limit as i64],
            |row| Ok(row.get(0)?),
        )
    }
}

#[cfg(test)]
mod tests {
    use deck_api::Timestamp;

    use super::*;
    use crate::fake::MemoryStore;
    use crate::{DeckStore, StoreLocation};

    fn at() -> Timestamp {
        Timestamp::from_unix_secs(1_796_117_400).unwrap()
    }

    fn commit(expected: i64, control: Option<&str>) -> BotControlCommit {
        BotControlCommit {
            at: at(),
            expected_revision: expected,
            control: control.map(str::to_string),
            audit: vec![],
            docs: vec![],
            remove: vec![],
        }
    }

    fn check(store: &mut dyn DeckStore) {
        assert_eq!(store.bot_control_load().unwrap(), None);

        // 版の比較更新。初めは版 0 から。
        let mut first = commit(0, Some("{\"phase\":\"pausing\"}"));
        first.audit = vec!["a1".into(), "a2".into()];
        first.docs = vec![
            (BotTable::Requests, "r1".into(), "result-1".into()),
            (BotTable::Issuance, "op1".into(), "{\"v\":1}".into()),
        ];
        assert_eq!(store.bot_control_commit(&first).unwrap(), 1);
        let row = store.bot_control_load().unwrap().unwrap();
        assert_eq!(
            (row.revision, row.body.as_str()),
            (1, "{\"phase\":\"pausing\"}")
        );
        assert_eq!(store.bot_audit(10).unwrap(), vec!["a2", "a1"]);
        assert_eq!(
            store.bot_doc(BotTable::Requests, "r1").unwrap().as_deref(),
            Some("result-1")
        );

        // 古い版の更新は断り、何も書かない（監査も行も）。
        let mut stale = commit(0, Some("x"));
        stale.audit = vec!["stale".into()];
        stale.docs = vec![(BotTable::Issuance, "op2".into(), "{}".into())];
        assert!(matches!(
            store.bot_control_commit(&stale),
            Err(StoreError::Conflict(_))
        ));
        assert_eq!(store.bot_control_load().unwrap().unwrap().revision, 1);
        assert_eq!(store.bot_audit(10).unwrap().len(), 2);
        assert_eq!(store.bot_doc(BotTable::Issuance, "op2").unwrap(), None);

        // 要求IDの2回目は断り、同じ取引の制御状態の更新も巻き戻る。
        let mut dup = commit(1, Some("{\"phase\":\"paused\"}"));
        dup.docs = vec![(BotTable::Requests, "r1".into(), "other".into())];
        assert!(matches!(
            store.bot_control_commit(&dup),
            Err(StoreError::Conflict(_))
        ));
        let row = store.bot_control_load().unwrap().unwrap();
        assert_eq!(row.revision, 1);
        assert_eq!(
            store.bot_doc(BotTable::Requests, "r1").unwrap().as_deref(),
            Some("result-1")
        );

        // 制御状態を触らない書き込みは版を進めず、置き換え表は上書きする。
        let mut docs_only = commit(999, None);
        docs_only.docs = vec![(BotTable::Issuance, "op1".into(), "{\"v\":2}".into())];
        assert_eq!(store.bot_control_commit(&docs_only).unwrap(), 1);
        assert_eq!(
            store.bot_docs(BotTable::Issuance).unwrap(),
            vec![("op1".to_string(), "{\"v\":2}".to_string())]
        );
        assert!(store.bot_docs(BotTable::Grants).unwrap().is_empty());

        // 行を消すのは、ほかの行の書き込みと同じ取引。ない行を消しても失敗しない。断られた書き込みでは消えない。
        let mut idea = commit(0, None);
        idea.docs = vec![
            (BotTable::TestIdeas, "t1".into(), "{}".into()),
            (BotTable::TestIdeas, "t2".into(), "{}".into()),
        ];
        store.bot_control_commit(&idea).unwrap();
        let mut refused = commit(1, None);
        refused.docs = vec![(BotTable::Requests, "r1".into(), "again".into())];
        refused.remove = vec![(BotTable::TestIdeas, "t1".into())];
        assert!(store.bot_control_commit(&refused).is_err());
        assert_eq!(store.bot_docs(BotTable::TestIdeas).unwrap().len(), 2);
        let mut remove = commit(0, None);
        remove.docs = vec![(BotTable::Issuance, "op1".into(), "{\"v\":3}".into())];
        remove.remove = vec![
            (BotTable::TestIdeas, "t1".into()),
            (BotTable::TestIdeas, "none".into()),
        ];
        store.bot_control_commit(&remove).unwrap();
        assert_eq!(
            store.bot_docs(BotTable::TestIdeas).unwrap(),
            vec![("t2".to_string(), "{}".to_string())]
        );
        assert_eq!(
            store.bot_doc(BotTable::Issuance, "op1").unwrap().as_deref(),
            Some("{\"v\":3}")
        );

        // 次の版へ。
        assert_eq!(store.bot_control_commit(&commit(1, Some("{}"))).unwrap(), 2);
    }

    #[test]
    fn memory_store_follows_the_contract() {
        check(&mut MemoryStore::default());
    }

    #[test]
    fn sqlite_store_follows_the_contract() {
        let dir = tempfile::tempdir().unwrap();
        let location = StoreLocation {
            database: dir.path().join("deck.sqlite3"),
            backup_dir: dir.path().join("backups"),
        };
        check(&mut SqliteStore::open(location).unwrap());
    }

    /// 開き直しても制御状態・台帳が残る（サービスの再起動で Paused を失わない）。
    #[test]
    fn sqlite_state_survives_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let location = StoreLocation {
            database: dir.path().join("deck.sqlite3"),
            backup_dir: dir.path().join("backups"),
        };
        {
            let mut store = SqliteStore::open(location.clone()).unwrap();
            let mut write = commit(0, Some("{\"phase\":\"paused\"}"));
            write.docs = vec![(BotTable::Issuance, "op1".into(), "{}".into())];
            store.bot_control_commit(&write).unwrap();
        }
        let store = SqliteStore::open(location).unwrap();
        assert_eq!(store.bot_control_load().unwrap().unwrap().revision, 1);
        assert_eq!(store.bot_docs(BotTable::Issuance).unwrap().len(), 1);
    }
}
