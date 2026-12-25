//! すぐには渡せなかった bot の発言の表（#773）。

use deck_api::{QueuedMessageId, RepoRef, Timestamp};
use rusqlite::{OptionalExtension, Row, Transaction, TransactionBehavior, params};

use super::read::many;
use super::send_queue::{columns, target_of};
use super::value::time;
use super::{SqliteStore, messages};
use crate::{
    BotMessage, BotMessageState, BotOutboxStore, MessageQueue, NewBotMessage, QueueTarget,
    StoreError,
};

fn state_name(state: BotMessageState) -> &'static str {
    match state {
        BotMessageState::Waiting => "waiting",
        BotMessageState::Sending => "sending",
        BotMessageState::Unknown => "unknown",
    }
}

fn state_of(name: &str) -> Result<BotMessageState, StoreError> {
    match name {
        "waiting" => Ok(BotMessageState::Waiting),
        "sending" => Ok(BotMessageState::Sending),
        "unknown" => Ok(BotMessageState::Unknown),
        other => Err(StoreError::Io(format!(
            "知らない bot の発言の状態: {other}"
        ))),
    }
}

/// `owner/name` を空白で区切って並べる。
fn repos_text(repos: &[RepoRef]) -> String {
    let names: Vec<String> = repos
        .iter()
        .map(|repo| format!("{}/{}", repo.owner, repo.name))
        .collect();
    names.join(" ")
}

fn repos_of(text: &str) -> Result<Vec<RepoRef>, StoreError> {
    text.split_whitespace()
        .map(|repo| {
            let (owner, name) = repo
                .split_once('/')
                .ok_or_else(|| StoreError::Io(format!("リポジトリの形が正しくない: {repo}")))?;
            Ok(RepoRef {
                owner: owner.into(),
                name: name.into(),
            })
        })
        .collect()
}

pub(super) fn message(row: &Row<'_>) -> Result<BotMessage, StoreError> {
    let kind: String = row.get("target_kind")?;
    let state: String = row.get("state")?;
    let repos: String = row.get("repos")?;
    Ok(BotMessage {
        seq: row.get("seq")?,
        after_seq: row.get("after_seq")?,
        state: state_of(&state)?,
        message: NewBotMessage {
            id: QueuedMessageId(row.get("id")?),
            target: target_of(&kind, row.get("target")?)?,
            repos: repos_of(&repos)?,
            text: row.get("text")?,
            queued_at: time(row.get("queued_at")?)?,
        },
    })
}

/// bot の発言を最後に足す。[`crate::DeckStore::write`] は、再送の鍵と同じトランザクションで呼ぶ。
pub(super) fn append(tx: &Transaction<'_>, messages: &[NewBotMessage]) -> Result<(), StoreError> {
    if messages.is_empty() {
        return Ok(());
    }
    // 行が消えても戻らない、最後に割り当てた番号。まだ1行も足していなければ、ない。
    let after: i64 = tx
        .query_row(
            "SELECT seq FROM sqlite_sequence WHERE name = 'send_queue'",
            [],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(0);
    for new in messages {
        let (kind, target) = columns(&new.target);
        super::messages::begin(tx, MessageQueue::Bot, &new.id)?;
        tx.execute(
            "INSERT INTO bot_outbox
                 (id, target_kind, target, repos, text, queued_at, state, after_seq)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                new.id.0,
                kind,
                target,
                repos_text(&new.repos),
                new.text,
                new.queued_at.unix_secs(),
                state_name(BotMessageState::Waiting),
                after
            ],
        )?;
    }
    Ok(())
}

impl BotOutboxStore for SqliteStore {
    fn bot_messages(&self) -> Result<Vec<BotMessage>, StoreError> {
        many(
            &self.connection,
            "SELECT * FROM bot_outbox ORDER BY seq",
            [],
            message,
        )
    }

    fn bot_messages_for(&self, target: &QueueTarget) -> Result<Vec<BotMessage>, StoreError> {
        let (kind, id) = columns(target);
        many(
            &self.connection,
            "SELECT * FROM bot_outbox WHERE target_kind = ?1 AND target = ?2 ORDER BY seq",
            params![kind, id],
            message,
        )
    }

    fn put_bot_messages(&mut self, messages: &[NewBotMessage]) -> Result<(), StoreError> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        append(&tx, messages)?;
        tx.commit()?;
        Ok(())
    }

    fn mark_bot_messages(
        &mut self,
        ids: &[QueuedMessageId],
        state: BotMessageState,
    ) -> Result<(), StoreError> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for id in ids {
            let changed = tx.execute(
                "UPDATE bot_outbox SET state = ?2 WHERE id = ?1",
                params![id.0, state_name(state)],
            )?;
            if changed == 0 {
                return Err(StoreError::NotFound);
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn edit_bot_message(&mut self, id: &QueuedMessageId, text: &str) -> Result<bool, StoreError> {
        let tx = self.write_transaction()?;
        messages::edit(&tx, MessageQueue::Bot, id)?;
        let changed = tx.execute(
            "UPDATE bot_outbox SET text = ?2 WHERE id = ?1 AND state = ?3",
            params![id.0, text, state_name(BotMessageState::Waiting)],
        )?;
        if changed > 0 {
            tx.commit()?;
        }
        Ok(changed > 0)
    }

    fn remove_bot_messages(&mut self, ids: &[QueuedMessageId]) -> Result<(), StoreError> {
        self.swap_bot_messages(ids, &[])
    }

    fn swap_bot_messages(
        &mut self,
        gone: &[QueuedMessageId],
        new: &[NewBotMessage],
    ) -> Result<(), StoreError> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for id in gone {
            messages::remove(&tx, MessageQueue::Bot, id)?;
        }
        append(&tx, new)?;
        tx.commit()?;
        Ok(())
    }

    fn settle_bot_messages(&mut self, before: Timestamp) -> Result<(), StoreError> {
        let unknown = state_name(BotMessageState::Unknown);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE bot_outbox SET state = ?1 WHERE state = ?2",
            params![unknown, state_name(BotMessageState::Sending)],
        )?;
        tx.execute(
            "DELETE FROM bot_outbox WHERE state = ?1 AND queued_at < ?2",
            params![unknown, before.unix_secs()],
        )?;
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{CoordinatorId, IdempotencyKey, SessionId};

    use super::*;
    use crate::fake::MemoryStore;
    use crate::{DeckStore, IdempotentResponse, QueuedRecord, StoreLocation, StoreWrite};

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn id(id: &str) -> QueuedMessageId {
        QueuedMessageId(id.into())
    }

    fn new(name: &str, target: &QueueTarget, repos: &[&str], secs: i64) -> NewBotMessage {
        NewBotMessage {
            id: id(name),
            target: target.clone(),
            repos: repos
                .iter()
                .map(|name| RepoRef {
                    owner: "o".into(),
                    name: (*name).into(),
                })
                .collect(),
            text: format!("{name} の本文"),
            queued_at: at(secs),
        }
    }

    fn user(store: &mut dyn DeckStore, name: &str, target: &QueueTarget) {
        store
            .put_queued_message(&QueuedRecord {
                id: id(name),
                target: target.clone(),
                text: name.into(),
                queued_at: at(1),
            })
            .unwrap();
    }

    fn check(store: &mut dyn DeckStore) {
        let session = QueueTarget::Session(SessionId("s1".into()));
        let dot = QueueTarget::Coordinator(CoordinatorId("global".into()));
        store
            .put_bot_messages(&[new("b1", &session, &["r"], 1)])
            .unwrap();
        user(store, "u1", &session);
        user(store, "u2", &session);
        // 渡し終えて表が空になっても、番号は戻らない。
        store.remove_queued_message(&id("u1")).unwrap();
        store.remove_queued_message(&id("u2")).unwrap();
        store
            .put_bot_messages(&[new("b2", &dot, &["r", "x"], 2), new("b3", &session, &[], 3)])
            .unwrap();
        let all = store.bot_messages().unwrap();
        assert_eq!(
            all.iter().map(|m| (m.seq, m.after_seq)).collect::<Vec<_>>(),
            [(1, 0), (2, 2), (3, 2)]
        );
        assert_eq!(all[1].message, new("b2", &dot, &["r", "x"], 2));
        let texts = |store: &dyn DeckStore| -> Vec<String> {
            let rows = store.bot_messages_for(&session).unwrap();
            rows.into_iter().map(|m| m.message.text).collect()
        };
        assert_eq!(texts(store), ["b1 の本文", "b3 の本文"]);

        // 同じ番号の2つ目は断り、一緒に足すものも足さない。
        assert!(
            store
                .put_bot_messages(&[new("b9", &session, &[], 4), new("b1", &session, &[], 4)])
                .is_err()
        );
        assert_eq!(store.bot_messages().unwrap().len(), 3);

        // 書き直せるのは待っているものだけ。
        assert!(store.edit_bot_message(&id("b3"), "直した").unwrap());
        store
            .mark_bot_messages(&[id("b1"), id("b3")], BotMessageState::Sending)
            .unwrap();
        assert!(!store.edit_bot_message(&id("b3"), "もう一度").unwrap());
        assert!(!store.edit_bot_message(&id("none"), "x").unwrap());
        assert_eq!(texts(store), ["b1 の本文", "直した"]);
        // ない行があれば、ほかの行も変えない。
        assert!(
            store
                .mark_bot_messages(&[id("b2"), id("none")], BotMessageState::Sending)
                .is_err()
        );

        // 起動時：渡している途中のものは「分からない」になり、古いものは消える。
        store.settle_bot_messages(at(3)).unwrap();
        let left: Vec<_> = store
            .bot_messages()
            .unwrap()
            .into_iter()
            .map(|m| (m.message.id, m.state))
            .collect();
        assert_eq!(
            left,
            [
                (id("b2"), BotMessageState::Waiting),
                (id("b3"), BotMessageState::Unknown)
            ]
        );
        // 消すのと足すのは、どちらかが書けなければ、どちらもしない。
        let swapped = store.swap_bot_messages(&[id("b3")], &[new("b2", &dot, &[], 5)]);
        assert!(swapped.is_err());
        assert_eq!(texts(store), ["直した"]);
        store
            .swap_bot_messages(&[id("b3")], &[new("b4", &dot, &[], 5)])
            .unwrap();
        let ids = store.bot_messages().unwrap().into_iter();
        assert!(ids.map(|m| m.message.id).eq([id("b2"), id("b4")]));
        store.remove_bot_messages(&[id("b2"), id("none")]).unwrap();
        assert_eq!(store.bot_messages().unwrap().len(), 1);
    }

    fn with_key(rows: &[NewBotMessage], queue: &[QueuedRecord], key: &str) -> StoreWrite {
        StoreWrite {
            queue: queue.to_vec(),
            bot_queue: rows.to_vec(),
            response: Some(IdempotentResponse {
                key: IdempotencyKey(key.into()),
                response: "ok".into(),
            }),
            ..StoreWrite::default()
        }
    }

    /// bot の発言は、再送の鍵と一緒に足すか、どちらも残さない（#1565）。
    fn check_with_key(store: &mut dyn DeckStore) {
        let session = QueueTarget::Session(SessionId("s1".into()));
        let before = store.state().unwrap().rev;
        user(store, "u1", &session);
        let first = new("b1", &session, &["r"], 1);
        let one = std::slice::from_ref(&first);
        // 同じ書き込みの利用者の発言は、先に足す。
        let user_row = QueuedRecord {
            id: id("u2"),
            target: session.clone(),
            text: "u2".into(),
            queued_at: at(1),
        };
        let write = with_key(one, &[user_row], "a");
        assert_eq!(store.write(at(1), write).unwrap(), before);
        let kept = store.bot_messages().unwrap();
        assert_eq!((kept.len(), kept[0].after_seq), (1, 2));
        assert_eq!(kept[0].message, first);

        // もう記録した鍵では足さない。同じ ID の行があれば、前の行も鍵も残さない。
        let second = new("b2", &session, &[], 2);
        let two = std::slice::from_ref(&second);
        assert!(store.write(at(2), with_key(two, &[], "a")).is_err());
        let both = [second.clone(), first.clone()];
        assert!(store.write(at(2), with_key(&both, &[], "b")).is_err());
        let lost = store.idempotent_response(&IdempotencyKey("b".into()));
        assert_eq!(lost.unwrap(), None);
        assert_eq!(store.bot_messages().unwrap().len(), 1);
        store.write(at(2), with_key(two, &[], "b")).unwrap();
        assert_eq!(store.bot_messages().unwrap()[1].message, second);
    }

    #[test]
    fn memory_adds_a_message_of_the_bot_with_its_key_or_not_at_all() {
        check_with_key(&mut MemoryStore::default());
    }

    #[test]
    fn sqlite_adds_a_message_of_the_bot_with_its_key_or_not_at_all() {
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
        let session = QueueTarget::Session(SessionId("s2".into()));
        let row = new("b3", &session, &[], 3);
        assert!(store.write(at(3), with_key(&[row], &[], "c")).is_err());
        assert!(store.bot_messages_for(&session).unwrap().is_empty());
    }

    #[test]
    fn sqlite_keeps_the_messages_of_the_bot_apart_from_the_queue() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = SqliteStore::open(StoreLocation {
            database: dir.path().join("deck.sqlite3"),
            backup_dir: dir.path().join("backups"),
        })
        .unwrap();
        check(&mut store);
    }

    #[test]
    fn memory_keeps_the_messages_of_the_bot_apart_from_the_queue() {
        check(&mut MemoryStore::default());
    }
}
