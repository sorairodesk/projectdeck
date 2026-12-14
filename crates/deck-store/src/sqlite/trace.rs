//! エージェントの実行の記録（トレース、#160）の表。

use deck_api::{SessionId, SpanDetail, SpanKind, SpanStatus, SpanTokens, TraceSpan, TurnId};
use rusqlite::types::Value as SqlValue;
use rusqlite::{OptionalExtension, Row, params, params_from_iter};

use super::SqliteStore;
use super::read::many;
use super::value::time;
use crate::{SpanDetailRecord, SpanFilter, StoreError, TraceStore};

/// [`TraceStore::session_spans`] が1回に返す上限。長い会話で一度に返しすぎない。
const SESSION_SPANS_MAX: u32 = 5_000;

/// スパンに、Claude Code 自身のトレースから分かった細かいこと（#524）をつないで読む。
const SELECT: &str = "SELECT t.*, d.ttft_ms AS d_ttft_ms, d.attempts AS d_attempts,
        d.error_class AS d_error_class, d.run_ms AS d_run_ms, d.waited_ms AS d_waited_ms
    FROM trace_spans AS t
    LEFT JOIN trace_span_details AS d ON d.session = t.session AND d.span_id = t.span_id";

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
        detail: None,
    })
    .and_then(|mut span| {
        let detail = SpanDetail {
            ttft_ms: row
                .get::<_, Option<i64>>("d_ttft_ms")?
                .map(|v| to_u32(Some(v))),
            attempts: row
                .get::<_, Option<i64>>("d_attempts")?
                .map(|v| to_u32(Some(v))),
            error_class: row.get("d_error_class")?,
            run_ms: row
                .get::<_, Option<i64>>("d_run_ms")?
                .map(|v| to_u32(Some(v))),
        };
        let waited: Option<i64> = row.get("d_waited_ms")?;
        if detail != SpanDetail::default() {
            span.detail = Some(detail);
        }
        if let Some(waited) = waited {
            span.waited_ms = Some(to_u32(Some(waited)));
        }
        Ok(span)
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
                &format!(
                    "{SELECT} WHERE t.session = ?1 AND (t.turn_id = ?2 OR t.span_id = ?2)
                     ORDER BY t.started_ms, t.rowid LIMIT ?3"
                ),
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
            &format!(
                "{SELECT} WHERE t.session = ?1 AND t.started_ms >= ?2
                 ORDER BY t.started_ms DESC, t.rowid DESC LIMIT ?3"
            ),
            params![session.0, since, SESSION_SPANS_MAX],
            span,
        )?;
        spans.reverse();
        Ok(spans)
    }

    fn find_spans(&self, filter: &SpanFilter) -> Result<Vec<TraceSpan>, StoreError> {
        let mut sql = format!(
            "{SELECT} WHERE t.started_ms >= ?1
             AND COALESCE(t.duration_ms, MAX(?2 - t.started_ms, 0)) >= ?3"
        );
        let mut values: Vec<SqlValue> = vec![
            filter.since_ms.into(),
            filter.now_ms.into(),
            i64::from(filter.min_ms).into(),
        ];
        if let Some(kind) = filter.kind {
            values.push(kind.as_str().to_string().into());
            sql.push_str(&format!(" AND t.kind = ?{}", values.len()));
        }
        if let Some(status) = filter.status {
            values.push(status.as_str().to_string().into());
            sql.push_str(&format!(" AND t.status = ?{}", values.len()));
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
                " AND t.session IN (SELECT value FROM json_each(?{}))",
                values.len()
            ));
        }
        values.push(i64::from(filter.limit).into());
        sql.push_str(&format!(
            " ORDER BY COALESCE(t.duration_ms, MAX(?2 - t.started_ms, 0)) DESC, t.started_ms DESC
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

    fn put_span_details(&mut self, details: &[SpanDetailRecord]) -> Result<(), StoreError> {
        if details.is_empty() {
            return Ok(());
        }
        let tx = self.write_transaction()?;
        {
            let mut statement = tx.prepare_cached(
                "INSERT INTO trace_span_details(session, span_id, ttft_ms, attempts, error_class,
                     run_ms, waited_ms, received_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(session, span_id) DO UPDATE SET
                     ttft_ms = COALESCE(?3, ttft_ms), attempts = COALESCE(?4, attempts),
                     error_class = COALESCE(?5, error_class), run_ms = COALESCE(?6, run_ms),
                     waited_ms = COALESCE(?7, waited_ms), received_ms = MAX(?8, received_ms)",
            )?;
            for record in details {
                let detail = &record.detail;
                statement.execute(params![
                    record.session.0,
                    record.span_id,
                    detail.ttft_ms,
                    detail.attempts,
                    detail.error_class,
                    detail.run_ms,
                    record.waited_ms,
                    record.received_ms,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn prune_span_details(
        &mut self,
        before_ms: i64,
        orphan_before_ms: i64,
    ) -> Result<usize, StoreError> {
        Ok(self.connection.execute(
            "DELETE FROM trace_span_details WHERE received_ms < ?1
                OR (received_ms < ?2 AND NOT EXISTS (
                    SELECT 1 FROM trace_spans t
                    WHERE t.session = trace_span_details.session
                      AND t.span_id = trace_span_details.span_id))",
            [before_ms, orphan_before_ms],
        )?)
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
            detail: None,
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

    #[test]
    fn details_join_their_span_whichever_arrives_first() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = store(&dir);
        let record = |span_id: &str, detail: SpanDetail, waited_ms, received_ms| SpanDetailRecord {
            session: SessionId("s1".into()),
            span_id: span_id.into(),
            detail,
            waited_ms,
            received_ms,
        };
        // 細かいことが先に届き、あとからスパンが記録される。
        store
            .put_span_details(&[record(
                "toolu_1",
                SpanDetail {
                    run_ms: Some(900),
                    ..SpanDetail::default()
                },
                None,
                10,
            )])
            .unwrap();
        let mut tool = span_at("s1", "toolu_1", SpanKind::Tool, 3_000_000);
        tool.status = SpanStatus::Ok;
        tool.duration_ms = Some(6_000);
        tool.waited_ms = Some(4_000);
        let llm = span_at("s1", "llm:msg_A", SpanKind::Llm, 2_990_000);
        store.put_spans(&[tool, llm]).unwrap();
        // 権限の待ちと失敗の種類が別に届く。前の欄は残る。
        store
            .put_span_details(&[
                record(
                    "toolu_1",
                    SpanDetail {
                        error_class: Some("ShellError".into()),
                        ..SpanDetail::default()
                    },
                    Some(4_800),
                    20,
                ),
                record(
                    "llm:msg_A",
                    SpanDetail {
                        ttft_ms: Some(700),
                        attempts: Some(2),
                        ..SpanDetail::default()
                    },
                    None,
                    20,
                ),
            ])
            .unwrap();

        let spans = store
            .session_spans(&SessionId("s1".into()), None, 20)
            .unwrap();
        let llm = &spans[0];
        assert_eq!(
            llm.detail,
            Some(SpanDetail {
                ttft_ms: Some(700),
                attempts: Some(2),
                ..SpanDetail::default()
            })
        );
        let tool = &spans[1];
        assert_eq!(tool.waited_ms, Some(4_800), "届いた待ちの長さにする");
        assert_eq!(
            tool.detail,
            Some(SpanDetail {
                run_ms: Some(900),
                error_class: Some("ShellError".into()),
                ..SpanDetail::default()
            })
        );
        let filter = SpanFilter {
            sessions: Some(vec![SessionId("s1".into())]),
            kind: Some(SpanKind::Tool),
            status: None,
            min_ms: 0,
            since_ms: 0,
            now_ms: 4_000_000,
            limit: 10,
        };
        assert_eq!(store.find_spans(&filter).unwrap()[0].waited_ms, Some(4_800));

        assert_eq!(
            store.prune_span_details(15, 15).unwrap(),
            0,
            "受け取りは 20 に進んでいる"
        );
        // 結ぶ先のない送りは、早めに消す。
        store
            .put_span_details(&[SpanDetailRecord {
                session: SessionId("s1".into()),
                span_id: "toolu_nowhere".into(),
                detail: SpanDetail {
                    run_ms: Some(1),
                    ..SpanDetail::default()
                },
                waited_ms: None,
                received_ms: 20,
            }])
            .unwrap();
        assert_eq!(store.prune_span_details(15, 21).unwrap(), 1);
        assert_eq!(store.prune_span_details(21, 21).unwrap(), 2);
        let spans = store
            .session_spans(&SessionId("s1".into()), None, 20)
            .unwrap();
        assert_eq!(spans[1].detail, None);
        assert_eq!(spans[1].waited_ms, Some(4_000));
    }
}
