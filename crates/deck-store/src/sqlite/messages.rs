//! 渡そうとした発言の印の表 `send_queue_marks`（V46、#90）。

use deck_api::{QueuedMessageId, SessionState, Timestamp};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

use super::value::time;
use super::{SqliteStore, bot_outbox, read, schema, send_queue};
use crate::messages::{Finish, check_edit, check_settled, finish};
use crate::{
    Accepted, Attempt, BotMessageState, IdempotentResponse, MarkState, MessageEnd, MessageMark,
    MessageQueue, MessageRef, MessageStore, NewMessage, QueueTarget, Resent, SERVICE_STOPPED,
    StoreError,
};

/// 発言のある表の名前。印の `queue` にもそのまま入れる。
fn table(queue: MessageQueue) -> &'static str {
    match queue {
        MessageQueue::User => "send_queue",
        MessageQueue::Bot => "bot_outbox",
    }
}

fn mark_row(row: &Row<'_>) -> Result<MessageMark, StoreError> {
    let state: String = row.get("state")?;
    Ok(MessageMark {
        state: MarkState::of(&state),
        attempt: Attempt {
            generation: row.get("generation")?,
            attempt: row.get("attempt")?,
        },
        reason: row.get("reason")?,
        at: time(row.get("updated_at")?)?,
    })
}

/// 発言の印。表を足す前の版の形の保存先では、いつも `None`。
fn mark(
    c: &Connection,
    queue: MessageQueue,
    id: &QueuedMessageId,
) -> Result<Option<MessageMark>, StoreError> {
    if !schema::has_executor_tables(c)? {
        return Ok(None);
    }
    let rows = read::many(
        c,
        "SELECT * FROM send_queue_marks WHERE queue = ?1 AND message = ?2",
        [table(queue), &id.0],
        mark_row,
    )?;
    Ok(rows.into_iter().next())
}

/// 印を付ける・外す口は、表のない保存先では動かない（付けたことにすると、二度渡る）。
fn require_marks(c: &Connection) -> Result<(), StoreError> {
    match schema::has_executor_tables(c)? {
        true => Ok(()),
        false => Err(StoreError::Conflict(
            "この版の保存先には、発言の印を書けない".into(),
        )),
    }
}

fn unmark(c: &Connection, queue: MessageQueue, id: &QueuedMessageId) -> Result<(), StoreError> {
    c.execute(
        "DELETE FROM send_queue_marks WHERE queue = ?1 AND message = ?2",
        [table(queue), &id.0],
    )?;
    Ok(())
}

/// 発言を足す前に呼ぶ。前の版が発言だけを消して残った印を、新しい発言が引き継がないように。
pub(super) fn begin(
    tx: &Transaction<'_>,
    queue: MessageQueue,
    id: &QueuedMessageId,
) -> Result<(), StoreError> {
    match schema::has_executor_tables(tx)? {
        true => unmark(tx, queue, id),
        false => Ok(()),
    }
}

/// 書き直してよいかを見て、受け付けられなかった印を外す。書き直しと同じトランザクションで呼ぶ。
pub(super) fn edit(
    tx: &Transaction<'_>,
    queue: MessageQueue,
    id: &QueuedMessageId,
) -> Result<(), StoreError> {
    if let Some(mark) = mark(tx, queue, id)? {
        let id = id.clone();
        let message = MessageRef { queue, id };
        if exists(tx, &message)? {
            check_edit(&message.id, Some(&mark))?;
        }
        unmark(tx, queue, &message.id)?;
    }
    Ok(())
}

/// 発言を、印と一緒に消す。返事を待っている発言は消さない。なければ `false`。
pub(super) fn remove(
    tx: &Transaction<'_>,
    queue: MessageQueue,
    id: &QueuedMessageId,
) -> Result<bool, StoreError> {
    let mark = mark(tx, queue, id)?;
    check_settled(id, mark.as_ref())?;
    delete(tx, queue, id, mark.is_some())
}

fn delete(
    tx: &Transaction<'_>,
    queue: MessageQueue,
    id: &QueuedMessageId,
    marked: bool,
) -> Result<bool, StoreError> {
    if marked {
        unmark(tx, queue, id)?;
    }
    let sql = format!("DELETE FROM {} WHERE id = ?1", table(queue));
    Ok(tx.execute(&sql, [&id.0])? > 0)
}

/// 渡せる形の発言。bot の発言は、待っているもの（`waiting`）だけ。
fn waiting(c: &Connection, message: &MessageRef) -> Result<Option<NewMessage>, StoreError> {
    let id = [&message.id.0];
    let found = match message.queue {
        MessageQueue::User => read::many(
            c,
            "SELECT * FROM send_queue WHERE id = ?1",
            id,
            send_queue::record,
        )?
        .pop()
        .map(NewMessage::User),
        MessageQueue::Bot => read::many(
            c,
            "SELECT * FROM bot_outbox WHERE id = ?1",
            id,
            bot_outbox::message,
        )?
        .pop()
        .filter(|bot| bot.state == BotMessageState::Waiting)
        .map(|bot| NewMessage::Bot(bot.message)),
    };
    Ok(found)
}

fn exists(c: &Connection, message: &MessageRef) -> Result<bool, StoreError> {
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM {} WHERE id = ?1)",
        table(message.queue)
    );
    Ok(c.query_row(&sql, [&message.id.0], |row| row.get(0))?)
}

fn marks(
    c: &Connection,
    target: &QueueTarget,
) -> Result<Vec<(MessageRef, MessageMark)>, StoreError> {
    let mut found = Vec::new();
    if !schema::has_executor_tables(c)? {
        return Ok(found);
    }
    let (kind, target) = send_queue::columns(target);
    for queue in [MessageQueue::User, MessageQueue::Bot] {
        let table = table(queue);
        // 前の版が発言だけを消すことがあるので、発言のある印だけを読む。
        let sql = format!(
            "SELECT m.* FROM send_queue_marks m JOIN {table} q ON q.id = m.message
             WHERE m.queue = '{table}' AND q.target_kind = ?1 AND q.target = ?2 ORDER BY q.seq"
        );
        found.extend(read::many(c, &sql, params![kind, target], |row| {
            let id = QueuedMessageId(row.get("message")?);
            Ok((MessageRef { queue, id }, mark_row(row)?))
        })?);
    }
    Ok(found)
}

fn known(c: &Connection, key: &IdempotentResponse) -> Result<Option<String>, StoreError> {
    Ok(c.query_row(
        "SELECT response FROM idempotency WHERE key = ?1",
        [&key.key.0],
        |row| row.get(0),
    )
    .optional()?)
}

fn remember(c: &Connection, key: &IdempotentResponse) -> Result<(), StoreError> {
    c.execute(
        "INSERT INTO idempotency(key, response) VALUES (?1, ?2)",
        params![key.key.0, key.response],
    )?;
    Ok(())
}

impl MessageStore for SqliteStore {
    fn accept_message(
        &mut self,
        message: &NewMessage,
        key: Option<&IdempotentResponse>,
    ) -> Result<Accepted, StoreError> {
        let tx = self.write_transaction()?;
        if let Some(key) = key
            && let Some(response) = known(&tx, key)?
        {
            return Ok(Accepted::KeyKnown(response));
        }
        let QueueTarget::Session(id) = message.target() else {
            return Err(StoreError::Conflict(
                "セッションへの発言だけを受ける".into(),
            ));
        };
        let session = read::current_session(&tx, id)?.ok_or(StoreError::NotFound)?;
        if matches!(session.state, SessionState::Done | SessionState::Failed) {
            return Ok(Accepted::Ended);
        }
        match message {
            NewMessage::User(record) => send_queue::append(&tx, std::slice::from_ref(record))?,
            NewMessage::Bot(message) => bot_outbox::append(&tx, std::slice::from_ref(message))?,
        }
        if let Some(key) = key {
            remember(&tx, key)?;
        }
        tx.commit()?;
        Ok(Accepted::Queued)
    }

    fn message_marks(
        &self,
        target: &QueueTarget,
    ) -> Result<Vec<(MessageRef, MessageMark)>, StoreError> {
        marks(&self.connection, target)
    }

    fn start_message(
        &mut self,
        at: Timestamp,
        message: &MessageRef,
        attempt: &Attempt,
    ) -> Result<Option<NewMessage>, StoreError> {
        let tx = self.write_transaction()?;
        require_marks(&tx)?;
        let Some(found) = waiting(&tx, message)? else {
            return Ok(None);
        };
        if !marks(&tx, found.target())?.is_empty() {
            return Ok(None);
        }
        tx.execute(
            "INSERT INTO send_queue_marks(queue, message, state, generation, attempt, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                table(message.queue),
                message.id.0,
                MarkState::Sending.name(),
                attempt.generation,
                attempt.attempt,
                at.unix_secs()
            ],
        )?;
        tx.commit()?;
        Ok(Some(found))
    }

    fn finish_message(
        &mut self,
        at: Timestamp,
        message: &MessageRef,
        attempt: &Attempt,
        end: &MessageEnd,
    ) -> Result<bool, StoreError> {
        let tx = self.write_transaction()?;
        require_marks(&tx)?;
        let mark = match exists(&tx, message)? {
            true => mark(&tx, message.queue, &message.id)?,
            false => None,
        };
        match finish(mark.as_ref(), attempt, end) {
            Finish::Nothing => return Ok(false),
            Finish::Remove => {
                delete(&tx, message.queue, &message.id, true)?;
            }
            Finish::Mark(state, reason) => {
                tx.execute(
                    "UPDATE send_queue_marks SET state = ?3, reason = ?4, updated_at = ?5
                     WHERE queue = ?1 AND message = ?2",
                    params![
                        table(message.queue),
                        message.id.0,
                        state.name(),
                        reason,
                        at.unix_secs()
                    ],
                )?;
            }
        }
        tx.commit()?;
        Ok(true)
    }

    fn lose_messages(
        &mut self,
        at: Timestamp,
        generation: &str,
        reason: &str,
    ) -> Result<usize, StoreError> {
        require_marks(&self.connection)?;
        Ok(self.connection.execute(
            "UPDATE send_queue_marks SET state = ?1, reason = ?2, updated_at = ?3
             WHERE state = ?4 AND generation = ?5",
            params![
                MarkState::Unknown.name(),
                reason,
                at.unix_secs(),
                MarkState::Sending.name(),
                generation
            ],
        )?)
    }

    fn resend_message(
        &mut self,
        message: &MessageRef,
        key: &IdempotentResponse,
    ) -> Result<Resent, StoreError> {
        let tx = self.write_transaction()?;
        require_marks(&tx)?;
        if let Some(response) = known(&tx, key)? {
            return Ok(Resent::KeyKnown(response));
        }
        if !exists(&tx, message)? {
            return Err(StoreError::NotFound);
        }
        let mark = mark(&tx, message.queue, &message.id)?;
        check_settled(&message.id, mark.as_ref())?;
        // 印がなくても鍵を残す。残さないと、同じ要求の再送が、後で付いた印を外してもう一度渡す。
        remember(&tx, key)?;
        let resent = match mark {
            Some(_) => {
                unmark(&tx, message.queue, &message.id)?;
                Resent::Ready
            }
            None => Resent::NotMarked,
        };
        tx.commit()?;
        Ok(resent)
    }

    fn drop_unmarked(&mut self, messages: &[MessageRef]) -> Result<Vec<MessageRef>, StoreError> {
        let tx = self.write_transaction()?;
        let mut dropped = Vec::new();
        for message in messages {
            if mark(&tx, message.queue, &message.id)?.is_none()
                && delete(&tx, message.queue, &message.id, false)?
            {
                dropped.push(message.clone());
            }
        }
        tx.commit()?;
        Ok(dropped)
    }

    fn forget_message_sends(&mut self, at: Timestamp) -> Result<usize, StoreError> {
        let tx = self.write_transaction()?;
        require_marks(&tx)?;
        tx.execute(
            "DELETE FROM send_queue_marks
             WHERE NOT (queue = 'send_queue' AND message IN (SELECT id FROM send_queue))
               AND NOT (queue = 'bot_outbox' AND message IN (SELECT id FROM bot_outbox))",
            [],
        )?;
        let changed = tx.execute(
            "UPDATE send_queue_marks SET state = ?1, reason = ?2, updated_at = ?3
             WHERE state = ?4",
            params![
                MarkState::Unknown.name(),
                SERVICE_STOPPED,
                at.unix_secs(),
                MarkState::Sending.name()
            ],
        )?;
        tx.commit()?;
        Ok(changed)
    }
}
