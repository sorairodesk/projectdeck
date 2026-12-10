//! 統括 dot の索引と世代の履歴の表。記憶と引き継ぎの本文は Markdown のファイルで、ここには持たない。

use deck_api::{CoordinatorId, ProjectId, SessionId};
use rusqlite::{Row, params};

use super::SqliteStore;
use super::read::many;
use super::value::{parse_opt, text_opt, time, time_opt};
use crate::{CoordinatorRecord, CoordinatorSessionRecord, CoordinatorStore, StoreError};

fn coordinator(row: &Row<'_>) -> Result<CoordinatorRecord, StoreError> {
    Ok(CoordinatorRecord {
        id: CoordinatorId(row.get("id")?),
        project: row.get::<_, Option<String>>("project")?.map(ProjectId),
        created_at: time(row.get("created_at")?)?,
        generation: row.get("generation")?,
        session: row.get::<_, Option<String>>("session")?.map(SessionId),
        generation_started_at: time_opt(row.get("generation_started_at")?)?,
        used: row.get("used")?,
        context_tokens: row.get("context_tokens")?,
        last_handoff_at: time_opt(row.get("last_handoff_at")?)?,
        last_handoff_file: row.get("last_handoff_file")?,
        last_error: row.get("last_error")?,
    })
}

fn session(row: &Row<'_>) -> Result<CoordinatorSessionRecord, StoreError> {
    Ok(CoordinatorSessionRecord {
        coordinator: CoordinatorId(row.get("coordinator")?),
        session: SessionId(row.get("session")?),
        generation: row.get("generation")?,
        started_at: time(row.get("started_at")?)?,
        ended_at: time_opt(row.get("ended_at")?)?,
        reason: parse_opt(row.get("reason")?)?,
        handoff_file: row.get("handoff_file")?,
    })
}

impl CoordinatorStore for SqliteStore {
    fn coordinators(&self) -> Result<Vec<CoordinatorRecord>, StoreError> {
        many(
            &self.connection,
            "SELECT * FROM coordinators ORDER BY rowid",
            [],
            coordinator,
        )
    }

    fn put_coordinator(&mut self, record: &CoordinatorRecord) -> Result<(), StoreError> {
        self.connection.execute(
            "INSERT INTO coordinators(id, project, created_at, generation, session,
                 generation_started_at, used, context_tokens, last_handoff_at, last_handoff_file,
                 last_error)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(id) DO UPDATE SET generation = ?4, session = ?5,
                 generation_started_at = ?6, used = ?7, context_tokens = ?8, last_handoff_at = ?9,
                 last_handoff_file = ?10, last_error = ?11",
            params![
                record.id.0,
                record.project.as_ref().map(|project| &project.0),
                record.created_at.unix_secs(),
                record.generation,
                record.session.as_ref().map(|session| &session.0),
                record.generation_started_at.map(|at| at.unix_secs()),
                record.used,
                record.context_tokens,
                record.last_handoff_at.map(|at| at.unix_secs()),
                record.last_handoff_file,
                record.last_error,
            ],
        )?;
        Ok(())
    }

    fn coordinator_sessions(
        &self,
        id: &CoordinatorId,
        limit: u32,
    ) -> Result<Vec<CoordinatorSessionRecord>, StoreError> {
        many(
            &self.connection,
            "SELECT * FROM coordinator_sessions WHERE coordinator = ?1
             ORDER BY started_at DESC, rowid DESC LIMIT ?2",
            params![id.0, limit],
            session,
        )
    }

    fn put_coordinator_session(
        &mut self,
        record: &CoordinatorSessionRecord,
    ) -> Result<(), StoreError> {
        self.connection.execute(
            "INSERT INTO coordinator_sessions(coordinator, session, generation, started_at,
                 ended_at, reason, handoff_file)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(coordinator, session) DO UPDATE SET ended_at = ?5, reason = ?6,
                 handoff_file = ?7",
            params![
                record.coordinator.0,
                record.session.0,
                record.generation,
                record.started_at.unix_secs(),
                record.ended_at.map(|at| at.unix_secs()),
                text_opt(record.reason.as_ref())?,
                record.handoff_file,
            ],
        )?;
        Ok(())
    }
}
