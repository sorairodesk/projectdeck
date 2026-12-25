//! Bot 一時停止（#773）の永続表（[`BotControlStore`]）。

use deck_api::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};

use super::SqliteStore;
use super::read::many;
use super::{executors, schema};
use crate::{
    BotControlCommit, BotControlRow, BotControlStore, BotReaderRows, BotReaderRule, BotTable,
    StoreError, boot_id,
};

/// 起動の記録の、いちばん新しい番号。
pub(super) fn newest_boot(c: &Connection) -> Result<u64, StoreError> {
    let ids: Vec<String> = many(c, "SELECT id FROM bot_service_boots", [], |row| {
        Ok(row.get(0)?)
    })?;
    Ok(ids
        .iter()
        .filter_map(|id| id.parse().ok())
        .max()
        .unwrap_or(0))
}

/// `min_reader` を、理由ごとに要る版の最大にする。移行の下限より下げない。決まり（`rule`）がなければ、`rule` の理由が
/// 分からないので下げず、守りの行（`guard` はそれを知る最初の版）の分を上げるだけにする。
///
/// 自分より新しい版が作った保存先では、知らない理由があり得るので下げない。
pub(super) fn update_min_reader(
    tx: &Connection,
    rule: Option<BotReaderRule>,
    guard: Option<u32>,
    at: Timestamp,
) -> Result<u32, StoreError> {
    let current = schema::min_reader(tx)?.unwrap_or(schema::MIN_READER);
    let guard = match guard {
        Some(version) if executors::any_live(tx)? => version,
        _ => schema::MIN_READER,
    };
    let Some(rule) = rule else {
        return write_min_reader(tx, current, current.max(guard));
    };
    let bodies = |table: BotTable| -> Result<Vec<String>, StoreError> {
        let sql = format!("SELECT body FROM {} ORDER BY id", table.table_name());
        many(tx, &sql, [], |row| Ok(row.get(0)?))
    };
    let rows = BotReaderRows {
        control: tx
            .query_row("SELECT body FROM bot_control WHERE id = 1", [], |row| {
                row.get(0)
            })
            .optional()?,
        issuance: bodies(BotTable::Issuance)?,
        test_ideas: bodies(BotTable::TestIdeas)?,
    };
    // 判断の説明パックの区分を一度でも有効にしたか。無効に戻しても残す。
    let explained: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM decision_explanation_scopes WHERE generation >= 1)",
        [],
        |row| row.get(0),
    )?;
    let mut floor = guard;
    if explained {
        floor = floor.max(schema::DECISION_EXPLANATION_VERSION);
    }
    if rule(&rows, at) {
        floor = floor.max(schema::BOT_CONTROL_VERSION);
    }
    let version: u32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version > schema::SUPPORTED.0 {
        floor = floor.max(current);
    }
    write_min_reader(tx, current, floor)
}

fn write_min_reader(tx: &Connection, current: u32, floor: u32) -> Result<u32, StoreError> {
    if floor != current
        && tx.execute(
            "UPDATE deck_compat SET min_reader = ?1 WHERE id = 1",
            [floor],
        )? == 0
    {
        return Err(StoreError::Conflict(
            "保存先の min_reader を書けないので、全体を戻す".into(),
        ));
    }
    Ok(floor)
}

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
        let (rule, guard) = (self.bot_reader_rule, self.guard_version);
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
        for rewrite in &commit.boots {
            if rewrite.newest_only && newest_boot(&tx)? != rewrite.boot {
                return Err(StoreError::Conflict(format!(
                    "起動 {} より新しい起動の記録がある",
                    rewrite.boot
                )));
            }
            let written = tx.execute(
                "UPDATE bot_service_boots SET body = ?1, updated_at = ?2 WHERE id = ?3 AND body = ?4",
                params![rewrite.body, at, boot_id(rewrite.boot), rewrite.seen],
            )?;
            if written == 0 {
                return Err(StoreError::Conflict(format!(
                    "起動 {} の記録が、読んだときと違う",
                    rewrite.boot
                )));
            }
        }
        for (table, id, body) in &commit.docs {
            let name = table.table_name();
            if *table == BotTable::ServiceBoots {
                return Err(StoreError::Conflict("起動の記録は上書きしない".into()));
            }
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
        update_min_reader(&tx, rule, guard, commit.at)?;
        tx.commit()?;
        Ok(next)
    }

    fn bot_boot_open(
        &mut self,
        at: Timestamp,
        body: &dyn Fn(u64) -> String,
    ) -> Result<u64, StoreError> {
        let tx = self.write_transaction()?;
        let boot = newest_boot(&tx)? + 1;
        tx.execute(
            "INSERT INTO bot_service_boots(id, body, updated_at) VALUES (?1, ?2, ?3)",
            params![boot_id(boot), body(boot), at.unix_secs()],
        )?;
        tx.commit()?;
        Ok(boot)
    }

    fn set_bot_reader_rule(&mut self, rule: BotReaderRule) {
        self.bot_reader_rule = Some(rule);
    }

    fn refresh_min_reader(&mut self, at: Timestamp) -> Result<u32, StoreError> {
        let (rule, guard) = (self.bot_reader_rule, self.guard_version);
        let tx = self.write_transaction()?;
        let floor = update_min_reader(&tx, rule, guard, at)?;
        tx.commit()?;
        Ok(floor)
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
    use crate::{BootRewrite, DeckStore, StoreLocation};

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
            boots: vec![],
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

        // 起動の記録は、番号を決めて足すだけ。ほかの表の行と同じ書き方では触れない。
        let open = |store: &mut dyn DeckStore, nonce: &str| {
            store
                .bot_boot_open(at(), &|boot| format!("{boot}/{nonce}/false"))
                .unwrap()
        };
        assert_eq!(open(store, "a"), 1);
        let mut overwrite = commit(0, None);
        overwrite.docs = vec![(BotTable::ServiceBoots, boot_id(1), "x".into())];
        assert!(store.bot_control_commit(&overwrite).is_err());
        let boot = |store: &dyn DeckStore, n| {
            store
                .bot_doc(BotTable::ServiceBoots, &boot_id(n))
                .unwrap()
                .unwrap()
        };
        assert_eq!(boot(store, 1), "1/a/false");

        // 書き直しは、読んだときの本文のままのときだけ。別の乱数の記録（番号だけが同じ起動）には書かない。
        let rewrite = |boot, seen: &str, body: &str, newest_only| {
            let mut write = commit(0, None);
            write.audit = vec![format!("rewrite {body}")];
            write.boots = vec![BootRewrite {
                boot,
                seen: seen.into(),
                body: body.into(),
                newest_only,
            }];
            write
        };
        let audits = store.bot_audit(100).unwrap().len();
        for refused in [
            rewrite(1, "1/b/false", "1/b/true", true),
            rewrite(9, "9/a/false", "9/a/true", false),
        ] {
            assert!(matches!(
                store.bot_control_commit(&refused),
                Err(StoreError::Conflict(_))
            ));
        }
        assert_eq!(boot(store, 1), "1/a/false");
        assert_eq!(store.bot_audit(100).unwrap().len(), audits);

        // 実行を起こすことの記録（`newest_only`）と、新しい起動の記録。順がどちらでも、前の起動が「起こした」と
        // 書けるのは、新しい起動がまだ読んでいないときだけ。
        store
            .bot_control_commit(&rewrite(1, "1/a/false", "1/a/true", true))
            .unwrap();
        assert_eq!(open(store, "b"), 2);
        assert_eq!(boot(store, 1), "1/a/true");
        assert_eq!(open(store, "c"), 3);
        assert!(matches!(
            store.bot_control_commit(&rewrite(2, "2/b/false", "2/b/true", true)),
            Err(StoreError::Conflict(_))
        ));
        assert_eq!(boot(store, 2), "2/b/false");
        // 前の起動を確かめたことは、新しい起動があっても書ける。
        store
            .bot_control_commit(&rewrite(1, "1/a/true", "1/a/cleared", false))
            .unwrap();
        assert_eq!(boot(store, 1), "1/a/cleared");
    }

    /// 独立した2つの接続から同時に起動の記録を足しても、番号は重ならず、どちらの記録も残る。先に書いた「実行を
    /// 起こした」も消えない。
    #[test]
    fn boots_opened_at_the_same_time_never_share_a_number() {
        let dir = tempfile::tempdir().unwrap();
        let location = StoreLocation {
            database: dir.path().join("deck.sqlite3"),
            backup_dir: dir.path().join("backups"),
        };
        drop(SqliteStore::open(location.clone()).unwrap());
        let gate = std::sync::Barrier::new(2);
        let opened: Vec<(u64, String)> = std::thread::scope(|scope| {
            let runs: Vec<_> = ["x", "y"]
                .into_iter()
                .map(|nonce| {
                    let (location, gate) = (location.clone(), &gate);
                    scope.spawn(move || {
                        let mut store = SqliteStore::open(location).unwrap();
                        gate.wait();
                        (0..20)
                            .map(|_| {
                                let boot = store
                                    .bot_boot_open(at(), &|boot| format!("{boot}/{nonce}"))
                                    .unwrap();
                                let seen = format!("{boot}/{nonce}");
                                let mut write = commit(0, None);
                                write.boots = vec![BootRewrite {
                                    boot,
                                    body: format!("{seen}/true"),
                                    seen: seen.clone(),
                                    newest_only: true,
                                }];
                                let started = store.bot_control_commit(&write).is_ok();
                                (
                                    boot,
                                    if started {
                                        format!("{seen}/true")
                                    } else {
                                        seen
                                    },
                                )
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            runs.into_iter().flat_map(|r| r.join().unwrap()).collect()
        });
        let store = SqliteStore::open(location).unwrap();
        let saved = store.bot_docs(BotTable::ServiceBoots).unwrap();
        assert_eq!(saved.len(), 40);
        let mut expected: Vec<_> = opened
            .iter()
            .map(|(n, b)| (boot_id(*n), b.clone()))
            .collect();
        expected.sort();
        assert_eq!(saved, expected);
    }

    /// `min_reader` は、理由ごとに要る版の最大。理由がなくなれば下がり、移行の下限より下がらない。判断の説明パックを
    /// 一度でも有効にした保存先では、その版より下がらない。
    #[test]
    fn min_reader_is_the_largest_of_the_reasons_that_still_hold() {
        fn rule(rows: &BotReaderRows, at: Timestamp) -> bool {
            rows.control.as_deref() == Some("paused")
                || rows.issuance.iter().any(|row| row == "open")
                || rows
                    .test_ideas
                    .iter()
                    .any(|row| row.parse::<i64>().unwrap() > at.unix_secs())
        }
        let dir = tempfile::tempdir().unwrap();
        let location = StoreLocation {
            database: dir.path().join("deck.sqlite3"),
            backup_dir: dir.path().join("backups"),
        };
        let mut store = SqliteStore::open(location.clone()).unwrap();
        let floor = |store: &SqliteStore| schema::min_reader(&store.connection).unwrap().unwrap();
        // 決まりを渡していない道具は、値を変えない。
        store
            .bot_control_commit(&commit(0, Some("paused")))
            .unwrap();
        assert_eq!(store.refresh_min_reader(at()).unwrap(), schema::MIN_READER);
        store.set_bot_reader_rule(rule);
        assert_eq!(
            store.refresh_min_reader(at()).unwrap(),
            schema::BOT_CONTROL_VERSION
        );
        // 開き直しても下がらない（移行の下限は書くが、理由がなくなったかは分からない）。
        drop(store);
        // この表を知らない版は、開くのを断る。
        let before = &schema::MIGRATIONS[..schema::BOT_CONTROL_VERSION as usize - 1];
        assert!(matches!(
            SqliteStore::open_with(location.clone(), before),
            Err(StoreError::NewerSchema { .. })
        ));
        let mut store = SqliteStore::open(location.clone()).unwrap();
        assert_eq!(floor(&store), schema::BOT_CONTROL_VERSION);
        store.set_bot_reader_rule(rule);
        // 状態の書き込みと同じ取引で変わる。断られた書き込みでは変わらない。
        assert!(store.bot_control_commit(&commit(9, Some("run"))).is_err());
        assert_eq!(floor(&store), schema::BOT_CONTROL_VERSION);
        store.bot_control_commit(&commit(1, Some("run"))).unwrap();
        assert_eq!(floor(&store), schema::MIN_READER);
        drop(SqliteStore::open_with(location.clone(), before).expect("理由がなくなれば開ける"));
        let mut row = commit(0, None);
        row.docs = vec![(BotTable::Issuance, "op".into(), "open".into())];
        store.bot_control_commit(&row).unwrap();
        assert_eq!(floor(&store), schema::BOT_CONTROL_VERSION);
        // 1つの理由がなくなっても、ほかの理由の分は残る。
        store
            .connection
            .execute_batch(
                "PRAGMA foreign_keys = OFF;
                 INSERT INTO decision_explanation_scopes
                     (project, scope, enabled, revision, generation, updated_at, changed_rev)
                 VALUES ('p', 'ordinary', 0, 2, 1, 0, 0);",
            )
            .unwrap();
        row.docs[0].2 = "done".into();
        store.bot_control_commit(&row).unwrap();
        assert_eq!(floor(&store), schema::DECISION_EXPLANATION_VERSION);
        // 時間でなくなる理由は、書き込みがなくても計算し直せば下がる。
        let until = at().unix_secs() + 60;
        row.docs = vec![(BotTable::TestIdeas, "t".into(), until.to_string())];
        store.bot_control_commit(&row).unwrap();
        assert_eq!(floor(&store), schema::BOT_CONTROL_VERSION);
        let later = Timestamp::from_unix_secs(until).unwrap();
        assert_eq!(
            store.refresh_min_reader(later).unwrap(),
            schema::DECISION_EXPLANATION_VERSION
        );
        // 自分より新しい版が作った保存先では下げない。
        store
            .connection
            .execute_batch(&format!(
                "PRAGMA user_version = {0}; UPDATE deck_compat SET min_reader = {0};",
                schema::SUPPORTED.0 + 1
            ))
            .unwrap();
        assert_eq!(
            store.refresh_min_reader(later).unwrap(),
            schema::SUPPORTED.0 + 1
        );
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
