//! 起こす前の予約と守りの表 `executor_bindings`（V46、#90）。

use deck_api::{AgentSession, DeckEvent, IdempotencyKey, Rev, SessionId, Timestamp};
use rusqlite::{Connection, Row, params};

use super::{
    SqliteStore, apply_events, bot_control, bot_outbox, known_response, messages, read,
    remember_response, schema, send_queue,
};
use crate::executors::{already, check_events, check_reservation, thread_taken};
use crate::{
    BotTable, ExecutorBinding, ExecutorGuard, ExecutorStore, NewExecutorBinding, NewMessage,
    Reserved, SessionReservation, StoreError,
};

fn binding(row: &Row<'_>) -> Result<ExecutorBinding, StoreError> {
    let guard: String = row.get("guard")?;
    Ok(ExecutorBinding {
        binding: NewExecutorBinding {
            session: SessionId(row.get("session")?),
            route: row.get("route")?,
            host_id: row.get("host_id")?,
            service_boot: row.get::<_, i64>("service_boot")?.cast_unsigned(),
            generation: row.get("generation")?,
            workdir: row.get("workdir")?,
            worktree: row.get("worktree")?,
            codex_home: row.get("codex_home")?,
            codex_home_hash: row.get("codex_home_hash")?,
            profile: row.get("profile")?,
            profile_version: row.get("profile_version")?,
            permission_limit: row.get("permission_limit")?,
        },
        guard: ExecutorGuard::of(&guard),
        thread: row.get("thread")?,
    })
}

fn find(c: &Connection, session: &SessionId) -> Result<Option<ExecutorBinding>, StoreError> {
    if !schema::has_executor_tables(c)? {
        return Ok(None);
    }
    let sql = "SELECT * FROM executor_bindings WHERE session = ?1";
    Ok(read::many(c, sql, [&session.0], binding)?.pop())
}

fn exists(c: &Connection, sql: &str, id: &str) -> Result<bool, StoreError> {
    Ok(c.query_row(&format!("SELECT EXISTS({sql})"), [id], |row| row.get(0))?)
}

/// 守りが終わっていない行があるか。表を足す前の版の形の保存先では、いつもない。
pub(super) fn any_live(c: &Connection) -> Result<bool, StoreError> {
    Ok(schema::has_executor_tables(c)?
        && exists(
            c,
            "SELECT 1 FROM executor_bindings WHERE guard <> ?1",
            ExecutorGuard::Reclaimed.name(),
        )?)
}

/// 守りの続いている、この世代の行。
fn live(
    c: &Connection,
    session: &SessionId,
    generation: &str,
) -> Result<Option<ExecutorBinding>, StoreError> {
    schema::require_executor_tables(c)?;
    Ok(find(c, session)?.filter(|found| {
        found.guard == ExecutorGuard::Live && found.binding.generation == generation
    }))
}

impl ExecutorStore for SqliteStore {
    fn reserve_session(
        &mut self,
        at: Timestamp,
        reservation: &SessionReservation,
        key: Option<&IdempotencyKey>,
        response: &mut dyn FnMut(&AgentSession) -> Result<String, StoreError>,
    ) -> Result<Reserved, StoreError> {
        let (rule, guard) = (self.bot_reader_rule, self.guard_version);
        let tx = self.write_transaction()?;
        schema::require_executor_tables(&tx)?;
        if let Some(key) = key
            && let Some(response) = known_response(&tx, key)?
        {
            return Ok(Reserved::KeyKnown(response));
        }
        check_reservation(reservation, bot_control::newest_boot(&tx)?)?;
        let new = &reservation.binding;
        let id = &new.session;
        let origins = BotTable::SessionOrigins.table_name();
        // 守りの行があれば、セッションの記録も必ずある。
        if exists(&tx, "SELECT 1 FROM sessions WHERE id = ?1", &id.0)?
            || exists(
                &tx,
                &format!("SELECT 1 FROM {origins} WHERE id = ?1"),
                &id.0,
            )?
        {
            return Err(already(id));
        }
        let rev = apply_events(&tx, at, &reservation.events)?;
        tx.execute(
            "INSERT INTO executor_bindings(session, route, host_id, service_boot, generation, guard,
                 workdir, worktree, codex_home, codex_home_hash, profile, profile_version,
                 permission_limit, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?14)",
            params![
                id.0,
                new.route,
                new.host_id,
                new.service_boot.cast_signed(),
                new.generation,
                ExecutorGuard::Live.name(),
                new.workdir,
                new.worktree,
                new.codex_home,
                new.codex_home_hash,
                new.profile,
                new.profile_version,
                new.permission_limit,
                at.unix_secs()
            ],
        )?;
        if let Some(body) = &reservation.origin {
            tx.execute(
                &format!("INSERT INTO {origins}(id, body, updated_at) VALUES (?1, ?2, ?3)"),
                params![id.0, body, at.unix_secs()],
            )?;
        }
        match &reservation.first {
            Some(NewMessage::User(record)) => {
                send_queue::append(&tx, std::slice::from_ref(record))?;
            }
            Some(NewMessage::Bot(message)) => {
                bot_outbox::append(&tx, std::slice::from_ref(message))?;
            }
            None => {}
        }
        if let Some(key) = key {
            let mut session = read::current_session(&tx, id)?.ok_or(StoreError::NotFound)?;
            session.started_at = Some(at);
            remember_response(&tx, key, &response(&session)?)?;
        }
        bot_control::update_min_reader(&tx, rule, guard, at)?;
        tx.commit()?;
        self.remember_started(id, at);
        let count = reservation.events.len();
        Ok(Reserved::Reserved { rev, count })
    }

    fn executor_binding(&self, session: &SessionId) -> Result<Option<ExecutorBinding>, StoreError> {
        find(&self.connection, session)
    }

    fn live_executors(&self) -> Result<Vec<ExecutorBinding>, StoreError> {
        if !schema::has_executor_tables(&self.connection)? {
            return Ok(Vec::new());
        }
        read::many(
            &self.connection,
            "SELECT * FROM executor_bindings WHERE guard <> ?1 ORDER BY rowid",
            [ExecutorGuard::Reclaimed.name()],
            binding,
        )
    }

    fn keep_thread(
        &mut self,
        at: Timestamp,
        session: &SessionId,
        generation: &str,
        thread: &str,
    ) -> Result<bool, StoreError> {
        let tx = self.write_transaction()?;
        let Some(found) = live(&tx, session, generation)? else {
            return Ok(false);
        };
        if let Some(kept) = found.thread {
            return Ok(kept == thread);
        }
        // 自分の行はまだ空なので、見つかるのはほかのセッションの行だけ。
        let taken = "SELECT 1 FROM executor_bindings WHERE thread = ?1";
        if exists(&tx, taken, thread)? {
            return Err(thread_taken(session));
        }
        tx.execute(
            "UPDATE executor_bindings SET thread = ?2, updated_at = ?3 WHERE session = ?1",
            params![session.0, thread, at.unix_secs()],
        )?;
        tx.commit()?;
        Ok(true)
    }

    fn reclaim_executor(
        &mut self,
        at: Timestamp,
        session: &SessionId,
        generation: &str,
        reason: &str,
        events: &[DeckEvent],
    ) -> Result<Option<(Rev, usize)>, StoreError> {
        let (rule, guard) = (self.bot_reader_rule, self.guard_version);
        let tx = self.write_transaction()?;
        if live(&tx, session, generation)?.is_none() {
            return Ok(None);
        }
        check_events(events, session)?;
        tx.execute(
            "UPDATE executor_bindings SET guard = ?2, updated_at = ?3 WHERE session = ?1",
            params![session.0, ExecutorGuard::Reclaimed.name(), at.unix_secs()],
        )?;
        messages::lose(&tx, at, generation, reason)?;
        let rev = apply_events(&tx, at, events)?;
        bot_control::update_min_reader(&tx, rule, guard, at)?;
        tx.commit()?;
        Ok(Some((rev, events.len())))
    }
}

#[cfg(test)]
mod tests {
    use deck_api::SessionState;

    use super::*;
    use crate::{BotControlCommit, BotControlStore, BotReaderRows, DeckStore, StoreLocation};

    const GUARD: u32 = schema::SUPPORTED.0 + 1;

    fn at() -> Timestamp {
        Timestamp::from_unix_secs(1_796_117_400).unwrap()
    }

    fn rule(rows: &BotReaderRows, _: Timestamp) -> bool {
        rows.control.as_deref() == Some("paused")
    }

    fn floor(store: &SqliteStore) -> u32 {
        schema::min_reader(&store.connection).unwrap().unwrap()
    }

    fn opened(dir: &std::path::Path) -> SqliteStore {
        let mut store = SqliteStore::open(StoreLocation {
            database: dir.join("deck.sqlite3"),
            backup_dir: dir.join("backups"),
        })
        .unwrap();
        store.guard_version = Some(GUARD);
        store
    }

    fn reserve(store: &mut SqliteStore, name: &str) -> Result<Reserved, StoreError> {
        let session: AgentSession = serde_json::from_value(serde_json::json!({
            "id": name, "provider": "codex", "ownership": { "kind": "owned", "data": { "pid": 7 } },
            "state": "idle", "freshness": "fresh", "host": "h",
        }))
        .unwrap();
        assert_eq!(session.state, SessionState::Idle);
        let text = String::from;
        let reservation = SessionReservation {
            binding: NewExecutorBinding {
                session: session.id.clone(),
                route: text("codex"),
                host_id: text("h"),
                service_boot: bot_control::newest_boot(&store.connection)?,
                generation: text("g"),
                workdir: text("/w"),
                worktree: None,
                codex_home: text("/c"),
                codex_home_hash: text("x"),
                profile: text("p"),
                profile_version: text("1"),
                permission_limit: text("{}"),
            },
            events: vec![DeckEvent::SessionUpdated(session)],
            origin: None,
            first: None,
        };
        store.reserve_session(at(), &reservation, None, &mut |_| unreachable!())
    }

    fn reclaim(store: &mut SqliteStore, name: &str) -> Result<Option<(Rev, usize)>, StoreError> {
        store.reclaim_executor(at(), &SessionId(name.into()), "g", "x", &[])
    }

    fn control(revision: i64, body: &str) -> BotControlCommit {
        BotControlCommit {
            at: at(),
            expected_revision: revision,
            control: Some(body.into()),
            audit: Vec::new(),
            docs: Vec::new(),
            remove: Vec::new(),
            boots: Vec::new(),
        }
    }

    /// 守りの行が1つでも残っている間だけ、守りを知らない版に開かせない。行の書き込みと一緒に変わる。
    #[test]
    fn the_guard_raises_min_reader_while_a_row_is_live() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = opened(dir.path());
        store.bot_boot_open(at(), &|n| n.to_string()).unwrap();
        store.set_bot_reader_rule(rule);
        assert_eq!(store.refresh_min_reader(at()).unwrap(), schema::MIN_READER);

        reserve(&mut store, "a").unwrap();
        assert_eq!(floor(&store), GUARD);
        reserve(&mut store, "b").unwrap();
        assert_eq!(reclaim(&mut store, "a").unwrap(), Some((Rev(2), 0)));
        assert_eq!(floor(&store), GUARD);
        // ほかの理由がなくなっても、守りの分は残る。
        store.bot_control_commit(&control(0, "paused")).unwrap();
        store.bot_control_commit(&control(1, "run")).unwrap();
        assert_eq!(floor(&store), GUARD);
        // 守りがなくなっても、ほかの理由の分は残る。
        store.bot_control_commit(&control(2, "paused")).unwrap();
        reclaim(&mut store, "b").unwrap().unwrap();
        assert_eq!(floor(&store), schema::BOT_CONTROL_VERSION);
        store.bot_control_commit(&control(3, "run")).unwrap();
        assert_eq!(floor(&store), schema::MIN_READER);
        // 知らない名前の守りも数える。
        reserve(&mut store, "c").unwrap();
        let future = "UPDATE executor_bindings SET guard = 'future' WHERE session = 'c'";
        store.connection.execute_batch(future).unwrap();
        assert_eq!(store.refresh_min_reader(at()).unwrap(), GUARD);
        reclaim(&mut store, "c").unwrap().unwrap();
        assert_eq!(floor(&store), schema::MIN_READER);
    }

    /// 決まりを渡していない道具は、ほかの理由が分からないので、上げるだけで下げない。
    #[test]
    fn without_the_rule_min_reader_only_rises() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = opened(dir.path());
        store.bot_boot_open(at(), &|n| n.to_string()).unwrap();
        reserve(&mut store, "a").unwrap();
        assert_eq!(floor(&store), GUARD);
        reclaim(&mut store, "a").unwrap().unwrap();
        assert_eq!(floor(&store), GUARD);
        assert_eq!(store.refresh_min_reader(at()).unwrap(), GUARD);
        store.set_bot_reader_rule(rule);
        assert_eq!(store.refresh_min_reader(at()).unwrap(), schema::MIN_READER);
    }

    /// `min_reader` を書けなければ、予約も回収も戻る。
    #[test]
    fn a_min_reader_that_cannot_be_written_undoes_the_row() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = opened(dir.path());
        store.bot_boot_open(at(), &|n| n.to_string()).unwrap();
        store.set_bot_reader_rule(rule);
        let broken = "CREATE TRIGGER broken BEFORE UPDATE ON deck_compat
                      BEGIN SELECT RAISE(ABORT, 'x'); END;";
        store.connection.execute_batch(broken).unwrap();
        assert!(matches!(reserve(&mut store, "a"), Err(StoreError::Io(_))));
        assert_eq!(store.live_executors().unwrap(), []);
        assert_eq!(store.state().unwrap().sessions, []);
        let fixed = "DROP TRIGGER broken";
        store.connection.execute_batch(fixed).unwrap();
        reserve(&mut store, "a").unwrap();
        store.connection.execute_batch(broken).unwrap();
        assert!(matches!(reclaim(&mut store, "a"), Err(StoreError::Io(_))));
        assert_eq!(store.live_executors().unwrap().len(), 1);
    }

    /// 番号を決めるまでは、守りの行があっても今までの値のまま。
    #[test]
    fn without_a_guard_version_min_reader_does_not_move() {
        let dir = tempfile::tempdir().unwrap();
        for with_rule in [false, true] {
            let mut store = opened(dir.path());
            store.guard_version = schema::EXECUTOR_GUARD_VERSION;
            assert_eq!(store.guard_version, None);
            store.bot_boot_open(at(), &|n| n.to_string()).unwrap();
            if with_rule {
                store.set_bot_reader_rule(rule);
            }
            reserve(&mut store, if with_rule { "b" } else { "a" }).unwrap();
            assert_eq!(floor(&store), schema::MIN_READER);
            assert_eq!(store.refresh_min_reader(at()).unwrap(), schema::MIN_READER);
        }
    }

    /// 表を足す前の版の形の保存先でも、計算は失敗しない。
    #[test]
    fn a_store_before_the_table_has_no_guard() {
        let dir = tempfile::tempdir().unwrap();
        let location = StoreLocation {
            database: dir.path().join("deck.sqlite3"),
            backup_dir: dir.path().join("backups"),
        };
        let mut store = SqliteStore::create_up_to_version(location, 45).unwrap();
        store.guard_version = Some(GUARD);
        store.set_bot_reader_rule(rule);
        assert_eq!(store.refresh_min_reader(at()).unwrap(), schema::MIN_READER);
        store.bot_control_commit(&control(0, "run")).unwrap();
        assert_eq!(floor(&store), schema::MIN_READER);
    }
}
