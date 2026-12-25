//! 版を確かめて答える確認の表 `approvals`（V46、#90）。

use deck_api::{AttentionId, DeckEvent, Rev, SessionId, Timestamp, delivery_states};
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::{SqliteStore, apply_events, known_response, read, remember_response, schema};
use crate::approvals::{Verdict, check_extra, close, judge, openings};
use crate::{
    ApprovalEnd, ApprovalHooks, ApprovalOpening, ApprovalRecord, ApprovalResolution, ApprovalStore,
    ApprovalWinner, HumanApproval, SERVICE_STOPPED, StoreError,
};

/// 記録1つ。
///
/// 表を足す前の版の形の保存先（前の版の挙動を確かめる試験）では、いつも `None`。移行済みなのに表がなければ、失敗で返す
/// （行がないことにすると、版を確かめる確認がふつうの確認に見える）。
pub(super) fn record(
    c: &Connection,
    attention: &AttentionId,
) -> Result<Option<ApprovalRecord>, StoreError> {
    if !schema::has_executor_tables(c)? {
        return Ok(None);
    }
    let rows = read::many(
        c,
        "SELECT * FROM approvals WHERE attention = ?1",
        [&attention.0],
        |row| {
            let choices: String = row.get("choices")?;
            Ok(ApprovalRecord {
                route: row.get("route")?,
                session: SessionId(row.get("session")?),
                generation: row.get("generation")?,
                fingerprint: row.get("fingerprint")?,
                // 読めなければ、状態の全体を読めなくせず、選べる答えなしとして読む。
                choices: serde_json::from_str(&choices).unwrap_or_default(),
                choice: row.get("choice")?,
                delivery: row.get("delivery")?,
                reason: row.get("reason")?,
                recovery: row.get("recovery")?,
            })
        },
    )?;
    Ok(rows.into_iter().next())
}

/// 開く確認の記録を入れる。
pub(super) fn open(
    tx: &Transaction<'_>,
    at: Timestamp,
    events: &[DeckEvent],
    routes: &[ApprovalOpening],
) -> Result<(), StoreError> {
    for (id, opened) in openings(events, routes)? {
        if record(tx, &id)?.is_some() {
            return Err(StoreError::Conflict(format!("{id} はもうある")));
        }
        let choices = choices_json(&opened.choices)?;
        tx.execute(
            "INSERT INTO approvals(attention, route, session, generation, fingerprint, choices,
                 created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
            params![
                id.0,
                opened.route,
                opened.session.0,
                opened.generation,
                opened.fingerprint,
                choices,
                at.unix_secs()
            ],
        )?;
    }
    Ok(())
}

fn choices_json(choices: &[String]) -> Result<String, StoreError> {
    serde_json::to_string(choices).map_err(|error| StoreError::Io(error.to_string()))
}

/// 確認の行だけを変えた書き込みで、`rev` を進める。セッションの今の行を、変えずに書き直す。
fn show(tx: &Transaction<'_>, at: Timestamp, session: String) -> Result<(Rev, usize), StoreError> {
    // 観測の時刻は、版を作らずに書かれた新しい方を使う（版の行から写すと巻き戻る）。
    let events: Vec<DeckEvent> = read::current_session(tx, &SessionId(session))?
        .map(DeckEvent::SessionUpdated)
        .into_iter()
        .collect();
    Ok((apply_events(tx, at, &events)?, events.len()))
}

impl ApprovalStore for SqliteStore {
    fn approval(&self, attention: &AttentionId) -> Result<Option<ApprovalRecord>, StoreError> {
        record(&self.connection, attention)
    }

    fn resolve_approval(
        &mut self,
        attention: &AttentionId,
        human: Option<&HumanApproval>,
        hooks: &mut dyn ApprovalHooks,
    ) -> Result<ApprovalResolution, StoreError> {
        let tx = self.write_transaction()?;
        if let Some(human) = human
            && let Some(response) = known_response(&tx, &human.key)?
        {
            return Ok(ApprovalResolution::KeyKnown(response));
        }
        let mut item = read::attention(&tx, attention)?;
        let Some(record) = record(&tx, attention)? else {
            return Ok(ApprovalResolution::NotVersioned);
        };
        let (by, at) = match judge(&item, &record, human, hooks)? {
            Verdict::Stop(resolution) => return Ok(resolution),
            Verdict::Decide(by, at) => (by, at),
        };
        let choice = human
            .filter(|_| by == ApprovalWinner::Human)
            .map(|human| human.seen.choice.name());
        tx.execute(
            "UPDATE approvals SET choice = ?2, delivery = ?3, updated_at = ?4 WHERE attention = ?1",
            params![
                attention.0,
                choice,
                delivery_states::PENDING,
                at.unix_secs()
            ],
        )?;
        let mut events = vec![close(&mut item, human, by, at)];
        let extra = hooks.events(&item, by, at);
        check_extra(&extra)?;
        events.extend(extra);
        let rev = apply_events(&tx, at, &events)?;
        if let Some(human) = human.filter(|_| by == ApprovalWinner::Human) {
            remember_response(&tx, &human.key, &hooks.response(&item)?)?;
        }
        tx.commit()?;
        Ok(ApprovalResolution::Decided {
            by,
            at,
            rev,
            count: events.len(),
            item: Box::new(item),
        })
    }

    fn finish_approval(
        &mut self,
        at: Timestamp,
        attention: &AttentionId,
        end: &ApprovalEnd,
    ) -> Result<Option<(Rev, usize)>, StoreError> {
        let tx = self.write_transaction()?;
        let session: Option<String> = tx
            .query_row(
                "UPDATE approvals SET delivery = ?2, reason = ?3, recovery = ?4, updated_at = ?5
                 WHERE attention = ?1 AND delivery = ?6 RETURNING session",
                params![
                    attention.0,
                    end.state.name(),
                    end.reason,
                    end.recovery,
                    at.unix_secs(),
                    delivery_states::PENDING
                ],
                |row| row.get(0),
            )
            .optional()?;
        let Some(session) = session else {
            return Ok(None);
        };
        let shown = show(&tx, at, session)?;
        tx.commit()?;
        Ok(Some(shown))
    }

    fn update_approval_choices(
        &mut self,
        at: Timestamp,
        attention: &AttentionId,
        generation: &str,
        choices: &[String],
    ) -> Result<Option<(Rev, usize)>, StoreError> {
        let tx = self.write_transaction()?;
        let session: Option<String> = tx
            .query_row(
                "UPDATE approvals SET choices = ?3, updated_at = ?4
                 WHERE attention = ?1 AND generation = ?2 AND choices <> ?3
                     AND EXISTS (SELECT 1 FROM attention
                         WHERE id = ?1 AND resolution_rev IS NULL)
                 RETURNING session",
                params![
                    attention.0,
                    generation,
                    choices_json(choices)?,
                    at.unix_secs()
                ],
                |row| row.get(0),
            )
            .optional()?;
        let Some(session) = session else {
            return Ok(None);
        };
        let shown = show(&tx, at, session)?;
        tx.commit()?;
        Ok(Some(shown))
    }

    fn forget_approval_sends(&mut self, at: Timestamp) -> Result<usize, StoreError> {
        Ok(self.connection.execute(
            "UPDATE approvals SET delivery = ?1, reason = ?2, updated_at = ?3 WHERE delivery = ?4",
            params![
                delivery_states::UNKNOWN,
                SERVICE_STOPPED,
                at.unix_secs(),
                delivery_states::PENDING
            ],
        )?)
    }
}
