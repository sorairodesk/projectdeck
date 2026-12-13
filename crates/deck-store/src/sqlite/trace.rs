//! エージェントの実行の記録（トレース、#160）の表。

use deck_api::{SessionId, SpanKind, SpanStatus, SpanTokens, TraceSpan, TurnId};
use rusqlite::types::Value as SqlValue;
use rusqlite::{OptionalExtension, Row, params, params_from_iter};

use super::SqliteStore;
use super::read::many;
use super::value::time;
use crate::{SpanFilter, StoreError, TraceStore};

/// [`TraceStore::session_spans`] が1回に返す上限。長い会話で一度に返しすぎない。
const SESSION_SPANS_MAX: u32 = 5_000;

fn span(row: &Row<'_>) -> Result<TraceSpan, StoreError> {
    let kind: String = row.get("kind")?;
    let status: String = row.get("status")?;
    let started_ms: i64 = row.get("started_ms")?;
    let input: Option<i64> = row.get("input_tokens")?;
    let output: Option<i64> = row.get("output_tokens")?;
    let cache_read: Option<i64> = row.get("cache_read_tokens")?;
    let tokens = match (input, output, cache_read) {
        (None, None, None) => None,
        (input, output, cache_read) => Some(SpanTokens {
            input: to_u32(input),
            output: to_u32(output),
            cache_read: to_u32(cache_read),
        }),
    };
    Ok(TraceSpan {
        session: SessionId(row.get("session")?),
        span_id: row.get("span_id")?,
        parent_id: row.get("parent_id")?,
        turn_id: row.get::<_, Option<String>>("turn_id")?.map(TurnId),
        kind: SpanKind::parse(&kind)
            .ok_or_else(|| StoreError::Io(format!("知らないスパンの種類: {kind}")))?,
        name: row.get("name")?,
        status: SpanStatus::parse(&status)
            .ok_or_else(|| StoreError::Io(format!("知らないスパンの状態: {status}")))?,
        started_at: time(started_ms.div_euclid(1000))?,
        started_ms,
        duration_ms: row
            .get::<_, Option<i64>>("duration_ms")?
            .map(|v| to_u32(Some(v))),
        tokens,
        waited_ms: row
            .get::<_, Option<i64>>("waited_ms")?
            .map(|v| to_u32(Some(v))),
        error: row.get("error")?,
    })
}

fn to_u32(value: Option<i64>) -> u32 {
    value.unwrap_or(0).clamp(0, i64::from(u32::MAX)) as u32
}

impl TraceStore for SqliteStore {
    fn put_spans(&mut self, spans: &[TraceSpan]) -> Result<(), StoreError> {
        if spans.is_empty() {
            return Ok(());
        }
        let tx = self.write_transaction()?;
        {
            let mut statement = tx.prepare_cached(
                "INSERT INTO trace_spans(session, span_id, parent_id, turn_id, kind, name, status,
                     started_ms, duration_ms, input_tokens, output_tokens, cache_read_tokens,
                     waited_ms, error)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
                 ON CONFLICT(session, span_id) DO UPDATE SET
                     parent_id = ?3, turn_id = ?4, kind = ?5, name = ?6, status = ?7,
                     started_ms = ?8, duration_ms = ?9, input_tokens = ?10, output_tokens = ?11,
                     cache_read_tokens = ?12, waited_ms = ?13, error = ?14
                 WHERE trace_spans.status = 'running' OR excluded.status <> 'running'",
            )?;
            for span in spans {
                let tokens = span.tokens.as_ref();
                statement.execute(params![
                    span.session.0,
                    span.span_id,
                    span.parent_id,
                    span.turn_id.as_ref().map(|turn| &turn.0),
                    span.kind.as_str(),
                    span.name,
                    span.status.as_str(),
                    span.started_ms,
                    span.duration_ms,
                    tokens.map(|t| t.input),
                    tokens.map(|t| t.output),
                    tokens.map(|t| t.cache_read),
                    span.waited_ms,
                    span.error,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn session_spans(
        &self,
        session: &SessionId,
        turn: Option<&TurnId>,
        turns: u32,
    ) -> Result<Vec<TraceSpan>, StoreError> {
        if let Some(turn) = turn {
            return many(
                &self.connection,
                "SELECT * FROM trace_spans WHERE session = ?1 AND (turn_id = ?2 OR span_id = ?2)
                 ORDER BY started_ms, rowid LIMIT ?3",
                params![session.0, turn.0, SESSION_SPANS_MAX],
                span,
            );
        }
        // 新しいターンから `turns` 個目が始まった時刻。ターンがそれより少なければ全部。
        let since: i64 = self
            .connection
            .query_row(
                "SELECT started_ms FROM trace_spans WHERE session = ?1 AND kind = 'turn'
                 ORDER BY started_ms DESC LIMIT 1 OFFSET ?2",
                params![session.0, turns.max(1) - 1],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(i64::MIN);
        // 新しい側から上限まで取り、始まった順に並べ直す。
        let mut spans = many(
            &self.connection,
            "SELECT * FROM trace_spans WHERE session = ?1 AND started_ms >= ?2
             ORDER BY started_ms DESC, rowid DESC LIMIT ?3",
            params![session.0, since, SESSION_SPANS_MAX],
            span,
        )?;
        spans.reverse();
        Ok(spans)
    }

    fn find_spans(&self, filter: &SpanFilter) -> Result<Vec<TraceSpan>, StoreError> {
        let mut sql = String::from(
            "SELECT * FROM trace_spans WHERE started_ms >= ?1
             AND COALESCE(duration_ms, MAX(?2 - started_ms, 0)) >= ?3",
        );
        let mut values: Vec<SqlValue> = vec![
            filter.since_ms.into(),
            filter.now_ms.into(),
            i64::from(filter.min_ms).into(),
        ];
        if let Some(kind) = filter.kind {
            values.push(kind.as_str().to_string().into());
            sql.push_str(&format!(" AND kind = ?{}", values.len()));
        }
        if let Some(status) = filter.status {
            values.push(status.as_str().to_string().into());
            sql.push_str(&format!(" AND status = ?{}", values.len()));
        }
        if let Some(sessions) = &filter.sessions {
            if sessions.is_empty() {
                return Ok(Vec::new());
            }
            // セッションが多くても変数の上限に当たらないよう、JSON の配列1つで渡す。
            let ids: Vec<&str> = sessions.iter().map(|s| s.0.as_str()).collect();
            let ids = serde_json::to_string(&ids)
                .map_err(|error| StoreError::Io(format!("セッションの一覧を作れない: {error}")))?;
            values.push(ids.into());
            sql.push_str(&format!(
                " AND session IN (SELECT value FROM json_each(?{}))",
                values.len()
            ));
        }
        values.push(i64::from(filter.limit).into());
        sql.push_str(&format!(
            " ORDER BY COALESCE(duration_ms, MAX(?2 - started_ms, 0)) DESC, started_ms DESC
             LIMIT ?{}",
            values.len()
        ));
        let mut statement = self.connection.prepare(&sql)?;
        let mut rows = statement.query(params_from_iter(values))?;
        let mut spans = Vec::new();
        while let Some(row) = rows.next()? {
            spans.push(span(row)?);
        }
        Ok(spans)
    }

    fn prune_spans(&mut self, before_ms: i64) -> Result<usize, StoreError> {
        Ok(self
            .connection
            .execute("DELETE FROM trace_spans WHERE started_ms < ?1", [before_ms])?)
    }

    fn interrupt_running_spans(&mut self, error: &str) -> Result<usize, StoreError> {
        Ok(self.connection.execute(
            "UPDATE trace_spans SET status = 'interrupted', error = COALESCE(error, ?1),
                 duration_ms = MAX(0, (
                     SELECT MAX(last.started_ms + COALESCE(last.duration_ms, 0))
                     FROM trace_spans AS last WHERE last.session = trace_spans.session
                 ) - started_ms)
             WHERE status = 'running'",
            [error],
        )?)
    }
}

#[cfg(test)]
mod tests {
    use deck_api::Timestamp;

    use super::*;

    fn store(dir: &tempfile::TempDir) -> SqliteStore {
        SqliteStore::open(crate::StoreLocation {
            database: dir.path().join("deck.sqlite3"),
            backup_dir: dir.path().join("backups"),
        })
        .unwrap()
    }

    fn span_at(session: &str, id: &str, kind: SpanKind, started_ms: i64) -> TraceSpan {
        TraceSpan {
            session: SessionId(session.into()),
            span_id: id.into(),
            parent_id: None,
            turn_id: None,
            kind,
            name: kind.as_str().into(),
            status: SpanStatus::Running,
            started_at: Timestamp::from_unix_secs(started_ms / 1000).unwrap(),
            started_ms,
            duration_ms: None,
            tokens: None,
            waited_ms: None,
            error: None,
        }
    }

    #[test]
    fn a_span_is_rewritten_when_it_ends_and_old_ones_are_pruned() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = store(&dir);
        let mut tool = span_at("s1", "toolu_1", SpanKind::Tool, 1_700_000_000_500);
        tool.parent_id = Some("turn-1".into());
        tool.turn_id = Some(TurnId("turn-1".into()));
        store.put_spans(std::slice::from_ref(&tool)).unwrap();
        tool.status = SpanStatus::Error;
        tool.duration_ms = Some(1_250);
        tool.waited_ms = Some(800);
        tool.error = Some("失敗".into());
        store.put_spans(std::slice::from_ref(&tool)).unwrap();
        let mut turn = span_at("s1", "turn-1", SpanKind::Turn, 1_700_000_000_000);
        turn.turn_id = Some(TurnId("turn-1".into()));
        turn.tokens = Some(SpanTokens {
            input: 10,
            output: 20,
            cache_read: 30,
        });
        store.put_spans(&[turn.clone()]).unwrap();

        let spans = store
            .session_spans(&SessionId("s1".into()), None, 20)
            .unwrap();
        assert_eq!(spans, vec![turn.clone(), tool.clone()]);
        let one = store
            .session_spans(&SessionId("s1".into()), Some(&TurnId("turn-1".into())), 1)
            .unwrap();
        assert_eq!(one.len(), 2);

        assert_eq!(store.prune_spans(1_700_000_000_100).unwrap(), 1);
        let spans = store
            .session_spans(&SessionId("s1".into()), None, 20)
            .unwrap();
        assert_eq!(spans, vec![tool]);
    }

    #[test]
    fn spans_are_found_longest_first_with_running_ones_measured_until_now() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = store(&dir);
        let mut done = span_at("s1", "toolu_done", SpanKind::Tool, 1_000_000);
        done.status = SpanStatus::Ok;
        done.duration_ms = Some(5_000);
        let running = span_at("s2", "toolu_running", SpanKind::Tool, 1_000_000);
        let mut short = span_at("s1", "llm:msg", SpanKind::Llm, 1_000_000);
        short.status = SpanStatus::Ok;
        short.duration_ms = Some(100);
        store
            .put_spans(&[done.clone(), running.clone(), short.clone()])
            .unwrap();
        let filter = SpanFilter {
            sessions: None,
            kind: None,
            status: None,
            min_ms: 1_000,
            since_ms: 0,
            now_ms: 1_000_000 + 60_000,
            limit: 10,
        };
        let found = store.find_spans(&filter).unwrap();
        assert_eq!(found, vec![running.clone(), done.clone()]);

        let only_s1_tools = SpanFilter {
            sessions: Some(vec![SessionId("s1".into())]),
            kind: Some(SpanKind::Tool),
            min_ms: 0,
            ..filter.clone()
        };
        assert_eq!(store.find_spans(&only_s1_tools).unwrap(), vec![done]);
        let running_only = SpanFilter {
            status: Some(SpanStatus::Running),
            min_ms: 0,
            ..filter
        };
        assert_eq!(store.find_spans(&running_only).unwrap(), vec![running]);
    }

    #[test]
    fn a_finished_span_is_not_rewritten_as_running_and_leftovers_are_interrupted() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = store(&dir);
        let mut call = span_at("s1", "llm:msg", SpanKind::Llm, 2_000_000);
        let started = call.clone();
        call.status = SpanStatus::Ok;
        call.duration_ms = Some(3_000);
        store.put_spans(&[call.clone(), started]).unwrap();
        let tool = span_at("s1", "toolu_1", SpanKind::Tool, 2_001_000);
        let turn = span_at("s1", "turn-1", SpanKind::Turn, 1_999_000);
        let other = span_at("s2", "turn-2", SpanKind::Turn, 5_000_000);
        store.put_spans(&[tool, turn, other]).unwrap();
        assert_eq!(
            store
                .session_spans(&SessionId("s1".into()), None, 20)
                .unwrap()[1],
            call,
            "終わった呼び出しは running に戻らない"
        );

        assert_eq!(store.interrupt_running_spans("落ちた").unwrap(), 3);
        let spans = store
            .session_spans(&SessionId("s1".into()), None, 20)
            .unwrap();
        let turn = spans.iter().find(|s| s.span_id == "turn-1").unwrap();
        assert_eq!(turn.status, SpanStatus::Interrupted);
        // s1 で最後に記録されたのは呼び出しの終わり（2_003_000）。
        assert_eq!(turn.duration_ms, Some(4_000));
        assert_eq!(turn.error.as_deref(), Some("落ちた"));
        let tool = spans.iter().find(|s| s.span_id == "toolu_1").unwrap();
        assert_eq!(tool.duration_ms, Some(2_000));
        let other = store
            .session_spans(&SessionId("s2".into()), None, 20)
            .unwrap();
        assert_eq!(other[0].duration_ms, Some(0));
    }
}
