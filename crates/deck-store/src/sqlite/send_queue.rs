//! 送る欄の順番待ちの表。

use deck_api::{CoordinatorId, QueuedMessageId, SessionId};
use rusqlite::{Row, Transaction, params};

use super::read::many;
use super::value::time;
use super::{SqliteStore, messages};
use crate::{MessageQueue, QueueRow, QueueTarget, QueuedRecord, SendQueueStore, StoreError};

/// `origin` の値。足した側が利用者の発言と知っている（#773）。前の版は欄を書かないので空になる。
pub(super) const USER: &str = "user";

pub(super) fn columns(target: &QueueTarget) -> (&'static str, &str) {
    match target {
        QueueTarget::Session(id) => ("session", &id.0),
        QueueTarget::Coordinator(id) => ("coordinator", &id.0),
    }
}

pub(super) fn target_of(kind: &str, id: String) -> Result<QueueTarget, StoreError> {
    match kind {
        "session" => Ok(QueueTarget::Session(SessionId(id))),
        "coordinator" => Ok(QueueTarget::Coordinator(CoordinatorId(id))),
        other => Err(StoreError::Io(format!("知らない送り先の種類: {other}"))),
    }
}

pub(super) fn record(row: &Row<'_>) -> Result<QueuedRecord, StoreError> {
    let kind: String = row.get("target_kind")?;
    Ok(QueuedRecord {
        id: QueuedMessageId(row.get("id")?),
        target: target_of(&kind, row.get("target")?)?,
        text: row.get("text")?,
        queued_at: time(row.get("queued_at")?)?,
    })
}

/// 発言を順番待ちの最後に足す。[`crate::DeckStore::write`] が、再送の鍵と同じトランザクションで呼ぶ。
pub(super) fn append(tx: &Transaction<'_>, records: &[QueuedRecord]) -> Result<(), StoreError> {
    for record in records {
        let (kind, target) = columns(&record.target);
        messages::begin(tx, MessageQueue::User, &record.id)?;
        tx.execute(
            "INSERT INTO send_queue(id, target_kind, target, text, queued_at, origin)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                record.id.0,
                kind,
                target,
                record.text,
                record.queued_at.unix_secs(),
                USER
            ],
        )?;
    }
    Ok(())
}

impl SendQueueStore for SqliteStore {
    fn queue_rows(&self, target: &QueueTarget) -> Result<Vec<QueueRow>, StoreError> {
        let (kind, id) = columns(target);
        many(
            &self.connection,
            "SELECT * FROM send_queue WHERE target_kind = ?1 AND target = ?2 ORDER BY seq",
            params![kind, id],
            |row| {
                let origin: Option<String> = row.get("origin")?;
                Ok(QueueRow {
                    seq: row.get("seq")?,
                    user: origin.as_deref() == Some(USER),
                    record: record(row)?,
                })
            },
        )
    }

    fn queued_messages(&self, target: &QueueTarget) -> Result<Vec<QueuedRecord>, StoreError> {
        let (kind, id) = columns(target);
        many(
            &self.connection,
            "SELECT * FROM send_queue WHERE target_kind = ?1 AND target = ?2 ORDER BY seq",
            params![kind, id],
            record,
        )
    }

    fn queue_targets(&self) -> Result<Vec<QueueTarget>, StoreError> {
        many(
            &self.connection,
            "SELECT target_kind, target FROM send_queue GROUP BY target_kind, target
             ORDER BY min(seq)",
            [],
            |row| target_of(&row.get::<_, String>(0)?, row.get(1)?),
        )
    }

    fn queued_message(&self, id: &QueuedMessageId) -> Result<Option<QueuedRecord>, StoreError> {
        let mut found = many(
            &self.connection,
            "SELECT * FROM send_queue WHERE id = ?1",
            [&id.0],
            record,
        )?;
        Ok(found.pop())
    }

    fn put_queued_message(&mut self, record: &QueuedRecord) -> Result<(), StoreError> {
        let (kind, target) = columns(&record.target);
        let tx = self.write_transaction()?;
        messages::edit(&tx, MessageQueue::User, &record.id)?;
        tx.execute(
            "INSERT INTO send_queue(id, target_kind, target, text, queued_at, origin)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET text = excluded.text",
            params![
                record.id.0,
                kind,
                target,
                record.text,
                record.queued_at.unix_secs(),
                USER
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn remove_queued_message(&mut self, id: &QueuedMessageId) -> Result<bool, StoreError> {
        let tx = self.write_transaction()?;
        let removed = messages::remove(&tx, MessageQueue::User, id)?;
        tx.commit()?;
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{IdempotencyKey, Timestamp};

    use super::*;
    use crate::fake::MemoryStore;
    use crate::{DeckStore, IdempotentResponse, StoreLocation, StoreWrite};

    fn queued(id: &str, target: QueueTarget, text: &str, secs: i64) -> QueuedRecord {
        QueuedRecord {
            id: QueuedMessageId(id.into()),
            target,
            text: text.into(),
            queued_at: Timestamp::from_unix_secs(secs).unwrap(),
        }
    }

    fn check(store: &mut dyn DeckStore) {
        let s1 = QueueTarget::Session(SessionId("s1".into()));
        let dot = QueueTarget::Coordinator(CoordinatorId("global".into()));
        assert!(store.queue_targets().unwrap().is_empty());
        // 同じ秒に足しても、足した順に並ぶ。
        store
            .put_queued_message(&queued("q1", s1.clone(), "一つ目", 10))
            .unwrap();
        store
            .put_queued_message(&queued("q2", dot.clone(), "dot へ", 10))
            .unwrap();
        store
            .put_queued_message(&queued("q3", s1.clone(), "二つ目", 10))
            .unwrap();
        assert_eq!(
            store.queue_targets().unwrap(),
            vec![s1.clone(), dot.clone()]
        );

        // 書き直しても並びと時刻は変えない。
        let mut edited = queued("q1", s1.clone(), "一つ目（直した）", 99);
        store.put_queued_message(&edited).unwrap();
        edited.queued_at = Timestamp::from_unix_secs(10).unwrap();
        assert_eq!(
            store.queued_messages(&s1).unwrap(),
            vec![edited.clone(), queued("q3", s1.clone(), "二つ目", 10)]
        );
        assert_eq!(
            store.queued_message(&QueuedMessageId("q1".into())).unwrap(),
            Some(edited)
        );

        assert!(
            store
                .remove_queued_message(&QueuedMessageId("q1".into()))
                .unwrap()
        );
        assert!(
            !store
                .remove_queued_message(&QueuedMessageId("q1".into()))
                .unwrap()
        );
        assert_eq!(
            store.queued_message(&QueuedMessageId("q1".into())).unwrap(),
            None
        );
        assert_eq!(
            store.queued_messages(&dot).unwrap(),
            vec![queued("q2", dot.clone(), "dot へ", 10)]
        );
        let last = store.queue_rows(&s1).unwrap()[0].seq;
        // 送り先の並びは、残っているいちばん古い発言の順。
        assert_eq!(
            store.queue_targets().unwrap(),
            vec![dot.clone(), s1.clone()]
        );
        assert!(
            store
                .remove_queued_message(&QueuedMessageId("q2".into()))
                .unwrap()
        );
        assert!(
            store
                .remove_queued_message(&QueuedMessageId("q3".into()))
                .unwrap()
        );
        assert!(store.queue_targets().unwrap().is_empty());

        // 並びの番号は、消えても使い回さない。
        store
            .put_queued_message(&queued("q4", s1.clone(), "三つ目", 11))
            .unwrap();
        let rows = store.queue_rows(&s1).unwrap();
        assert!(rows.len() == 1 && rows[0].user);
        assert!(rows[0].seq > last, "番号を使い回した: {last}");
        store
            .remove_queued_message(&QueuedMessageId("q4".into()))
            .unwrap();
    }

    fn with_key(rows: &[QueuedRecord], key: &str) -> StoreWrite {
        StoreWrite {
            queue: rows.to_vec(),
            response: Some(IdempotentResponse {
                key: IdempotencyKey(key.into()),
                response: "ok".into(),
            }),
            ..StoreWrite::default()
        }
    }

    /// 発言は、再送の鍵と一緒に足すか、どちらも残さない（#804）。
    fn check_with_key(store: &mut dyn DeckStore) {
        let at = Timestamp::from_unix_secs(10).unwrap();
        let target = QueueTarget::Session(SessionId("s1".into()));
        let (first, second) = (
            queued("k1", target.clone(), "一つ目", 10),
            queued("k2", target.clone(), "二つ目", 10),
        );
        let before = store.state().unwrap().rev;
        let one = std::slice::from_ref(&first);
        assert_eq!(store.write(at, with_key(one, "a")).unwrap(), before);
        assert!(store.queue_rows(&target).unwrap()[0].user);
        let kept = store.idempotent_response(&IdempotencyKey("a".into()));
        assert_eq!(kept.unwrap().as_deref(), Some("ok"));

        // もう記録した鍵では足さない。
        let two = std::slice::from_ref(&second);
        assert!(store.write(at, with_key(two, "a")).is_err());
        // 途中の1行を足せなければ、前の行も鍵も残さない。
        let both = [second.clone(), first.clone()];
        assert!(store.write(at, with_key(&both, "b")).is_err());
        let lost = store.idempotent_response(&IdempotencyKey("b".into()));
        assert_eq!(lost.unwrap(), None);
        assert_eq!(
            store.queued_messages(&target).unwrap(),
            std::slice::from_ref(&first)
        );

        store.write(at, with_key(two, "b")).unwrap();
        assert_eq!(store.queued_messages(&target).unwrap(), [first, second]);
    }

    #[test]
    fn memory_adds_a_message_with_its_key_or_not_at_all() {
        check_with_key(&mut MemoryStore::default());
    }

    #[test]
    fn sqlite_adds_a_message_with_its_key_or_not_at_all() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = SqliteStore::open(StoreLocation {
            database: dir.path().join("deck.sqlite3"),
            backup_dir: dir.path().join("backups"),
        })
        .unwrap();
        check_with_key(&mut store);

        // 行を足したあとで鍵を書けなければ、足した行も残らない。
        store
            .connection
            .execute_batch(
                "CREATE TRIGGER no_key BEFORE INSERT ON idempotency
                 BEGIN SELECT RAISE(ABORT, 'no key'); END;",
            )
            .unwrap();
        let target = QueueTarget::Session(SessionId("s2".into()));
        let row = queued("k3", target.clone(), "残さない", 11);
        let at = Timestamp::from_unix_secs(11).unwrap();
        assert!(store.write(at, with_key(&[row], "c")).is_err());
        assert!(store.queued_messages(&target).unwrap().is_empty());
    }

    #[test]
    fn sqlite_keeps_the_send_queue_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let location = StoreLocation {
            database: dir.path().join("deck.sqlite3"),
            backup_dir: dir.path().join("backups"),
        };
        let mut store = SqliteStore::open(location.clone()).unwrap();
        check(&mut store);
        // 開き直しても残る。
        let target = QueueTarget::Session(SessionId("s9".into()));
        store
            .put_queued_message(&queued("q9", target.clone(), "残る", 20))
            .unwrap();
        drop(store);
        let store = SqliteStore::open(location).unwrap();
        assert_eq!(
            store.queued_messages(&target).unwrap(),
            vec![queued("q9", target, "残る", 20)]
        );
    }

    #[test]
    fn memory_keeps_the_send_queue_in_order() {
        check(&mut MemoryStore::default());
    }
}
