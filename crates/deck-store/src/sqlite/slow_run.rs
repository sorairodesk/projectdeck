//! 「遅い」のしきい値と記録の表（#1769、`slow_run_settings`・`slow_runs`）。

use deck_api::{
    AgentSession, ProjectId, Rev, SessionId, SessionState, SlowRun, SlowRunThreshold, Timestamp,
    TrackId,
};
use rusqlite::{OptionalExtension, Row, params};

use super::SqliteStore;
use super::read::{self, many};
use super::value::{text, time, time_opt};
use crate::{OpenSlowRun, SlowRunStore, StoreError, WorkingRun};

/// 表の分の列は、NULL が「警告しない」。
fn threshold(minutes: Option<u32>) -> SlowRunThreshold {
    minutes.map_or(SlowRunThreshold::Off, SlowRunThreshold::Minutes)
}

fn slow_run(row: &Row<'_>) -> Result<SlowRun, StoreError> {
    Ok(SlowRun {
        track: TrackId(row.get("track")?),
        session: SessionId(row.get("session")?),
        running_since: time(row.get("running_since")?)?,
        threshold_minutes: row.get("threshold_minutes")?,
        noticed_at: time(row.get("noticed_at")?)?,
        ended_at: time_opt(row.get("ended_at")?)?,
    })
}

impl SlowRunStore for SqliteStore {
    fn slow_run_thresholds(&self) -> Result<Vec<(ProjectId, SlowRunThreshold)>, StoreError> {
        many(
            &self.connection,
            "SELECT project, minutes FROM slow_run_settings ORDER BY project",
            params![],
            |row| {
                Ok((
                    ProjectId(row.get("project")?),
                    threshold(row.get("minutes")?),
                ))
            },
        )
    }

    fn set_slow_run_threshold(
        &mut self,
        project: &ProjectId,
        threshold: Option<SlowRunThreshold>,
    ) -> Result<(), StoreError> {
        let minutes = match threshold {
            None => {
                self.connection.execute(
                    "DELETE FROM slow_run_settings WHERE project = ?1",
                    params![project.0],
                )?;
                return Ok(());
            }
            Some(SlowRunThreshold::Minutes(minutes)) => Some(minutes),
            Some(SlowRunThreshold::Off) => None,
        };
        self.connection.execute(
            "INSERT INTO slow_run_settings(project, minutes) VALUES (?1, ?2)
             ON CONFLICT(project) DO UPDATE SET minutes = excluded.minutes",
            params![project.0, minutes],
        )?;
        Ok(())
    }

    fn working_run(&self, session: &SessionId) -> Result<Option<WorkingRun>, StoreError> {
        let first: Option<(i64, i64)> = self
            .connection
            .prepare_cached(
                "SELECT v.rev, e.at FROM session_versions v JOIN events e ON e.rev = v.rev
                 WHERE v.id = ?1 AND v.rev > coalesce(
                     (SELECT rev FROM session_versions
                      WHERE id = ?1 AND state <> ?2 ORDER BY rev DESC LIMIT 1), 0)
                 ORDER BY v.rev LIMIT 1",
            )?
            .query_row(params![session.0, text(&SessionState::Working)?], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()?;
        first
            .map(|(rev, at)| {
                Ok(WorkingRun {
                    first: Rev(rev),
                    since: time(at)?,
                })
            })
            .transpose()
    }

    fn working_run_end(
        &self,
        session: &SessionId,
        first: Rev,
    ) -> Result<Option<(AgentSession, Timestamp)>, StoreError> {
        let tx = self.connection.unchecked_transaction()?;
        let end: Option<(i64, i64)> = tx
            .prepare_cached(
                "SELECT v.rev, e.at FROM session_versions v JOIN events e ON e.rev = v.rev
                 WHERE v.id = ?1 AND v.rev > ?2 AND v.state <> ?3 ORDER BY v.rev LIMIT 1",
            )?
            .query_row(
                params![session.0, first.0, text(&SessionState::Working)?],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        // 版の列だけでなく、再起動のあとの扱いも埋めて読む（終わった時刻が分かるかの判断に要る）。
        end.map(|(rev, at)| Ok((read::session(&tx, Rev(rev))?, time(at)?)))
            .transpose()
    }

    fn record_slow_run(&mut self, run: &SlowRun, first: Rev) -> Result<(), StoreError> {
        self.connection.execute(
            "INSERT INTO slow_runs(track, session, running_since, first_rev, threshold_minutes,
                 noticed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(track, session, running_since) DO NOTHING",
            params![
                run.track.0,
                run.session.0,
                run.running_since.unix_secs(),
                first.0,
                run.threshold_minutes,
                run.noticed_at.unix_secs()
            ],
        )?;
        Ok(())
    }

    fn open_slow_runs(&self) -> Result<Vec<OpenSlowRun>, StoreError> {
        many(
            &self.connection,
            "SELECT track, session, running_since, first_rev FROM slow_runs WHERE closed = 0",
            params![],
            |row| {
                Ok(OpenSlowRun {
                    track: TrackId(row.get("track")?),
                    session: SessionId(row.get("session")?),
                    running_since: time(row.get("running_since")?)?,
                    first: Rev(row.get("first_rev")?),
                })
            },
        )
    }

    fn end_slow_run(
        &mut self,
        run: &OpenSlowRun,
        ended_at: Option<Timestamp>,
    ) -> Result<(), StoreError> {
        self.connection.execute(
            "UPDATE slow_runs SET ended_at = ?4, closed = 1
             WHERE track = ?1 AND session = ?2 AND running_since = ?3",
            params![
                run.track.0,
                run.session.0,
                run.running_since.unix_secs(),
                ended_at.map(Timestamp::unix_secs)
            ],
        )?;
        Ok(())
    }

    fn slow_runs(&self, track: Option<&TrackId>) -> Result<Vec<SlowRun>, StoreError> {
        many(
            &self.connection,
            "SELECT * FROM slow_runs WHERE ?1 IS NULL OR track = ?1
             ORDER BY running_since DESC, track, session",
            params![track.map(|track| &track.0)],
            slow_run,
        )
    }
}
