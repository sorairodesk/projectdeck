//! 注意予算と生成側の背圧（#272）の新ポリシーの表。設計 v2.7 §5.1。

use deck_api::{
    DEFAULT_ATTENTION_HOLD_LIMIT, IdempotencyKey, Mode, PressureRecord, ProjectId, ReleaseSource,
    StageConfig, Timestamp,
};
use rusqlite::{OptionalExtension, Row, Transaction, params};

use super::SqliteStore;
use super::read::many;
use super::value::time;
use crate::{
    AttentionPressureStore, IdempotentResponse, PressureAudit, PressureBase, PressureCommit,
    StoreError, StoredSettingsResponse,
};

/// トランザクションの中で読む、今の保存状態（世代・実効旧上限）。
fn current_base(tx: &Transaction<'_>, project: &ProjectId) -> Result<PressureBase, StoreError> {
    let generation: Option<i64> = tx
        .query_row(
            "SELECT generation FROM attention_pressure_policy WHERE project = ?1",
            params![project.0],
            |row| row.get(0),
        )
        .optional()?;
    let hold: Option<i64> = tx
        .query_row(
            "SELECT hold_limit FROM project_attention_limits WHERE project = ?1",
            params![project.0],
            |row| row.get(0),
        )
        .optional()?;
    Ok(PressureBase {
        generation: u64::try_from(generation.unwrap_or(0).max(0)).unwrap_or(0),
        effective_hold_limit: hold.map_or(DEFAULT_ATTENTION_HOLD_LIMIT, |hold| {
            u32::try_from(hold.max(1)).unwrap_or(u32::MAX)
        }),
    })
}

fn insert_audit(tx: &Transaction<'_>, audit: &PressureAudit) -> Result<(), StoreError> {
    tx.execute(
        "INSERT INTO attention_pressure_audit(project, at, operation, principal, generation, detail)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            audit.project.0,
            audit.at.unix_secs(),
            audit.operation,
            audit.principal,
            i64::try_from(audit.generation).unwrap_or(i64::MAX),
            audit.detail,
        ],
    )?;
    Ok(())
}

fn mode_text(mode: Mode) -> &'static str {
    match mode {
        Mode::Observe => "observe",
        Mode::Enforce => "enforce",
    }
}

fn source_text(source: Option<ReleaseSource>) -> Option<&'static str> {
    source.map(|s| match s {
        ReleaseSource::Default => "default",
        ReleaseSource::Explicit => "explicit",
    })
}

fn source(text: Option<String>) -> Option<ReleaseSource> {
    match text.as_deref() {
        Some("default") => Some(ReleaseSource::Default),
        Some("explicit") => Some(ReleaseSource::Explicit),
        _ => None,
    }
}

fn number(row: &Row<'_>, column: &str) -> Result<Option<u32>, StoreError> {
    let value: Option<i64> = row.get(column)?;
    Ok(value.map(|n| u32::try_from(n.max(0)).unwrap_or(u32::MAX)))
}

fn since(row: &Row<'_>, column: &str) -> Result<Option<Timestamp>, StoreError> {
    let value: Option<i64> = row.get(column)?;
    value.map(time).transpose()
}

fn stage(row: &Row<'_>, prefix: &str) -> Result<Option<StageConfig>, StoreError> {
    let Some(trigger) = number(row, &format!("{prefix}_trigger"))? else {
        return Ok(None);
    };
    Ok(Some(StageConfig {
        trigger,
        release: number(row, &format!("{prefix}_release"))?,
        source: source(row.get(format!("{prefix}_source").as_str())?),
    }))
}

fn record(row: &Row<'_>) -> Result<PressureRecord, StoreError> {
    let mode: String = row.get("mode")?;
    let generation: i64 = row.get("generation")?;
    Ok(PressureRecord {
        generation: u64::try_from(generation.max(0)).unwrap_or(0),
        mode: if mode == "enforce" {
            Mode::Enforce
        } else {
            Mode::Observe
        },
        l1: stage(row, "l1")?,
        l2: stage(row, "l2")?,
        l3_release: number(row, "l3_release")?,
        l3_source: source(row.get("l3_source")?),
        max_concurrent_auto_generations: number(row, "max_concurrent")?,
        needs_hold_limit_confirmation: row.get::<_, i64>("needs_reconfirm")? != 0,
        blocked_l1: row.get::<_, i64>("blocked_l1")? != 0,
        blocked_l2: row.get::<_, i64>("blocked_l2")? != 0,
        checked_hold_limit: number(row, "checked_hold_limit")?,
        since: [
            since(row, "since_l1")?,
            since(row, "since_l2")?,
            since(row, "since_l3")?,
        ],
    })
}

const COLUMNS: &str = "generation, mode, l1_trigger, l1_release, l1_source, l2_trigger, l2_release,
    l2_source, l3_release, l3_source, max_concurrent, needs_reconfirm, blocked_l1, blocked_l2,
    checked_hold_limit, since_l1, since_l2, since_l3";

fn write_record(
    tx: &Transaction<'_>,
    project: &ProjectId,
    r: &PressureRecord,
    at: Timestamp,
) -> Result<(), StoreError> {
    let generation = i64::try_from(r.generation).unwrap_or(i64::MAX);
    let secs = |t: Option<Timestamp>| t.map(|t| t.unix_secs());
    tx.execute(
        "INSERT INTO attention_pressure_policy(project, generation, mode, l1_trigger, l1_release,
             l1_source, l2_trigger, l2_release, l2_source, l3_release, l3_source, max_concurrent,
             needs_reconfirm, blocked_l1, blocked_l2, checked_hold_limit, since_l1, since_l2,
             since_l3, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19,
             ?20)
         ON CONFLICT(project) DO UPDATE SET
             generation = excluded.generation, mode = excluded.mode,
             l1_trigger = excluded.l1_trigger, l1_release = excluded.l1_release,
             l1_source = excluded.l1_source, l2_trigger = excluded.l2_trigger,
             l2_release = excluded.l2_release, l2_source = excluded.l2_source,
             l3_release = excluded.l3_release, l3_source = excluded.l3_source,
             max_concurrent = excluded.max_concurrent, needs_reconfirm = excluded.needs_reconfirm,
             blocked_l1 = excluded.blocked_l1, blocked_l2 = excluded.blocked_l2,
             checked_hold_limit = excluded.checked_hold_limit,
             since_l1 = excluded.since_l1, since_l2 = excluded.since_l2,
             since_l3 = excluded.since_l3, updated_at = excluded.updated_at",
        params![
            project.0,
            generation,
            mode_text(r.mode),
            r.l1.map(|s| s.trigger),
            r.l1.and_then(|s| s.release),
            source_text(r.l1.and_then(|s| s.source)),
            r.l2.map(|s| s.trigger),
            r.l2.and_then(|s| s.release),
            source_text(r.l2.and_then(|s| s.source)),
            r.l3_release,
            source_text(r.l3_source),
            r.max_concurrent_auto_generations,
            r.needs_hold_limit_confirmation,
            r.blocked_l1,
            r.blocked_l2,
            r.checked_hold_limit,
            secs(r.since[0]),
            secs(r.since[1]),
            secs(r.since[2]),
            at.unix_secs(),
        ],
    )?;
    Ok(())
}

impl AttentionPressureStore for SqliteStore {
    fn pressure_record(&self, project: &ProjectId) -> Result<Option<PressureRecord>, StoreError> {
        let sql = format!("SELECT {COLUMNS} FROM attention_pressure_policy WHERE project = ?1");
        let rows = many(&self.connection, &sql, params![project.0], record)?;
        Ok(rows.into_iter().next())
    }

    fn settings_idempotency(
        &self,
        principal: &str,
        route: &str,
        project: &ProjectId,
        key: &IdempotencyKey,
    ) -> Result<Option<StoredSettingsResponse>, StoreError> {
        Ok(self
            .connection
            .query_row(
                "SELECT fingerprint, status, headers, body FROM attention_settings_idempotency
                 WHERE principal = ?1 AND route = ?2 AND project = ?3 AND key = ?4",
                params![principal, route, project.0, key.0],
                |row| {
                    Ok(StoredSettingsResponse {
                        fingerprint: row.get(0)?,
                        status: u16::try_from(row.get::<_, i64>(1)?).unwrap_or(500),
                        headers: row.get(2)?,
                        body: row.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    fn commit_pressure(&mut self, commit: PressureCommit) -> Result<(), StoreError> {
        let tx = self.write_transaction()?;
        // 世代・旧上限の照合は、書くトランザクションの中で行う（読んだあとに変わった更新を拒む）。
        if let Some(expect) = commit.expect {
            let now = current_base(&tx, &commit.project)?;
            if now != expect {
                return Err(StoreError::Conflict(format!(
                    "設定が読んだあとに変わった（世代 {}→{}、実効旧上限 {}→{}）",
                    expect.generation,
                    now.generation,
                    expect.effective_hold_limit,
                    now.effective_hold_limit
                )));
            }
        }
        write_record(&tx, &commit.project, &commit.record, commit.at)?;
        match &commit.legacy {
            Some(Some((hold_limit, daily_target))) => {
                tx.execute(
                    "INSERT INTO project_attention_limits(project, hold_limit, daily_target, updated_at)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(project) DO UPDATE SET
                         hold_limit = excluded.hold_limit, daily_target = excluded.daily_target,
                         updated_at = excluded.updated_at",
                    params![commit.project.0, hold_limit, daily_target, commit.at.unix_secs()],
                )?;
            }
            Some(None) => {
                tx.execute(
                    "DELETE FROM project_attention_limits WHERE project = ?1",
                    params![commit.project.0],
                )?;
            }
            None => {}
        }
        if let Some(saved) = &commit.idempotency {
            tx.execute(
                "INSERT INTO attention_settings_idempotency(principal, route, project, key,
                     fingerprint, status, headers, body, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    saved.principal,
                    saved.route,
                    saved.project.0,
                    saved.key.0,
                    saved.fingerprint,
                    saved.status,
                    saved.headers,
                    saved.body,
                    commit.at.unix_secs(),
                ],
            )?;
        }
        if let Some(IdempotentResponse { key, response }) = &commit.older_version_reply {
            tx.execute(
                "INSERT INTO idempotency(key, response) VALUES (?1, ?2) ON CONFLICT(key) DO NOTHING",
                params![key.0, response],
            )?;
        }
        for audit in &commit.audit {
            insert_audit(&tx, audit)?;
        }
        tx.commit()?;
        Ok(())
    }

    fn pressure_audit(&self, project: &ProjectId) -> Result<Vec<PressureAudit>, StoreError> {
        many(
            &self.connection,
            "SELECT at, project, operation, principal, generation, detail
             FROM attention_pressure_audit WHERE project = ?1 ORDER BY seq",
            params![project.0],
            |row| {
                Ok(PressureAudit {
                    at: time(row.get("at")?)?,
                    project: ProjectId(row.get("project")?),
                    operation: row.get("operation")?,
                    principal: row.get("principal")?,
                    generation: u64::try_from(row.get::<_, i64>("generation")?.max(0)).unwrap_or(0),
                    detail: row.get("detail")?,
                })
            },
        )
    }

    fn prune_pressure(&mut self, before: Timestamp) -> Result<usize, StoreError> {
        let tx = self.write_transaction()?;
        let replies = tx.execute(
            "DELETE FROM attention_settings_idempotency WHERE created_at < ?1",
            [before.unix_secs()],
        )?;
        let audits = tx.execute(
            "DELETE FROM attention_pressure_audit WHERE at < ?1",
            [before.unix_secs()],
        )?;
        tx.commit()?;
        Ok(replies + audits)
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{ReleaseSource, StageConfig};

    use crate::{DeckStore, StoreLocation};

    use super::*;

    fn open(dir: &std::path::Path) -> SqliteStore {
        SqliteStore::open(StoreLocation {
            database: dir.join("deck.sqlite3"),
            backup_dir: dir.join("backups"),
        })
        .unwrap()
    }

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn sample() -> PressureRecord {
        PressureRecord {
            generation: 3,
            mode: Mode::Enforce,
            l1: Some(StageConfig {
                trigger: 5,
                release: Some(3),
                source: Some(ReleaseSource::Default),
            }),
            l2: Some(StageConfig {
                trigger: 8,
                release: None,
                source: None,
            }),
            l3_release: Some(8),
            l3_source: Some(ReleaseSource::Explicit),
            max_concurrent_auto_generations: Some(3),
            needs_hold_limit_confirmation: true,
            blocked_l1: false,
            blocked_l2: true,
            checked_hold_limit: Some(6),
            since: [Some(at(100)), None, Some(at(300))],
        }
    }

    fn commit(project: &ProjectId, record: PressureRecord, key: &str) -> PressureCommit {
        PressureCommit {
            project: project.clone(),
            record,
            legacy: Some(Some((6, Some(20)))),
            idempotency: Some(crate::SettingsIdempotency {
                principal: "deck-api".into(),
                route: "PUT".into(),
                project: project.clone(),
                key: IdempotencyKey(key.into()),
                fingerprint: "fp".into(),
                status: 200,
                headers: r#"{"etag":"\"x\""}"#.into(),
                body: "{}".into(),
            }),
            older_version_reply: None,
            audit: vec![PressureAudit {
                at: at(10),
                project: project.clone(),
                operation: "set_policy".into(),
                principal: "deck-api".into(),
                generation: 3,
                detail: "d".into(),
            }],
            at: at(10),
            expect: None,
        }
    }

    #[test]
    fn a_policy_its_legacy_limit_the_reply_and_the_audit_are_kept_together_across_a_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectId("p".into());
        let mut store = open(dir.path());
        assert_eq!(store.pressure_record(&project).unwrap(), None);
        store
            .commit_pressure(commit(&project, sample(), "k"))
            .unwrap();
        drop(store);

        let store = open(dir.path());
        assert_eq!(store.pressure_record(&project).unwrap(), Some(sample()));
        let limits = store.state().unwrap().attention_limits;
        assert_eq!(
            (limits[0].hold_limit, limits[0].daily_target),
            (6, Some(20))
        );
        let saved = store
            .settings_idempotency("deck-api", "PUT", &project, &IdempotencyKey("k".into()))
            .unwrap()
            .unwrap();
        assert_eq!((saved.fingerprint.as_str(), saved.status), ("fp", 200));
        assert_eq!(saved.headers, r#"{"etag":"\"x\""}"#);
        // 検索キーは主体・route・企画・キー。どれかが違えば見つからない。
        for (principal, route, p, k) in [
            ("other", "PUT", "p", "k"),
            ("deck-api", "POST", "p", "k"),
            ("deck-api", "PUT", "q", "k"),
            ("deck-api", "PUT", "p", "j"),
        ] {
            assert!(
                store
                    .settings_idempotency(
                        principal,
                        route,
                        &ProjectId(p.into()),
                        &IdempotencyKey(k.into())
                    )
                    .unwrap()
                    .is_none()
            );
        }
        assert_eq!(store.pressure_audit(&project).unwrap().len(), 1);
    }

    #[test]
    fn a_failure_in_the_middle_rolls_back_the_policy_the_legacy_row_and_the_reply() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectId("p".into());
        let mut store = open(dir.path());
        let mut first = sample();
        first.generation = 1;
        store
            .commit_pressure(commit(&project, first.clone(), "k1"))
            .unwrap();
        // 監査の挿入を失敗させて、確定の途中の障害を作る。
        store
            .connection
            .execute_batch(
                "CREATE TRIGGER fail_audit BEFORE INSERT ON attention_pressure_audit
                 BEGIN SELECT RAISE(ABORT, 'boom'); END;",
            )
            .unwrap();
        let mut second = sample();
        second.generation = 2;
        let mut broken = commit(&project, second, "k2");
        broken.legacy = Some(None);
        assert!(store.commit_pressure(broken).is_err());
        assert_eq!(store.pressure_record(&project).unwrap(), Some(first));
        assert_eq!(
            store.state().unwrap().attention_limits.len(),
            1,
            "旧設定の行も戻る"
        );
        assert!(
            store
                .settings_idempotency("deck-api", "PUT", &project, &IdempotencyKey("k2".into()))
                .unwrap()
                .is_none(),
            "応答の控えも片側だけ残らない"
        );
    }

    #[test]
    fn a_failure_in_the_middle_of_pruning_keeps_both_the_replies_and_the_audits() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectId("p".into());
        let mut store = open(dir.path());
        store
            .commit_pressure(commit(&project, sample(), "k"))
            .unwrap();
        store
            .connection
            .execute_batch(
                "CREATE TRIGGER fail_prune BEFORE DELETE ON attention_pressure_audit
                 BEGIN SELECT RAISE(ABORT, 'boom'); END;",
            )
            .unwrap();
        assert!(store.prune_pressure(at(11)).is_err());
        assert_eq!(store.pressure_audit(&project).unwrap().len(), 1);
        assert!(
            store
                .settings_idempotency("deck-api", "PUT", &project, &IdempotencyKey("k".into()))
                .unwrap()
                .is_some(),
            "控えだけが消えて残らない"
        );
    }

    #[test]
    fn a_runtime_only_update_replaces_the_row_and_keeps_the_other_projects() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(dir.path());
        let (a, b) = (ProjectId("a".into()), ProjectId("b".into()));
        for project in [&a, &b] {
            let mut commit = commit(project, sample(), "k");
            commit.legacy = None;
            commit.idempotency = None;
            store.commit_pressure(commit).unwrap();
        }
        let mut moved = sample();
        moved.since = [None; 3];
        let mut update = commit(&a, moved.clone(), "x");
        update.legacy = None;
        update.idempotency = None;
        store.commit_pressure(update).unwrap();
        assert_eq!(store.pressure_record(&a).unwrap(), Some(moved));
        assert_eq!(store.pressure_record(&b).unwrap(), Some(sample()));
        assert!(
            store.state().unwrap().attention_limits.is_empty(),
            "legacy: None は旧設定に触らない"
        );
    }

    #[test]
    fn a_commit_based_on_a_stale_generation_or_legacy_limit_is_refused_inside_the_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectId("p".into());
        let mut store = open(dir.path());
        let base = |generation, hold| PressureBase {
            generation,
            effective_hold_limit: hold,
        };
        // 行がない企画は世代0・実効旧上限10。
        let mut first = commit(&project, sample(), "k1");
        first.expect = Some(base(0, 10));
        first.legacy = None;
        store.commit_pressure(first).unwrap();

        // 別の更新が世代を進めた（3）。世代0を前提にした更新は、何も書かずに拒む。
        let mut stale = commit(&project, PressureRecord::default(), "k2");
        stale.expect = Some(base(0, 10));
        let error = store.commit_pressure(stale).unwrap_err();
        assert!(matches!(error, StoreError::Conflict(_)), "{error}");
        assert_eq!(store.pressure_record(&project).unwrap(), Some(sample()));
        assert!(
            store
                .settings_idempotency("deck-api", "PUT", &project, &IdempotencyKey("k2".into()))
                .unwrap()
                .is_none()
        );

        // 旧上限が変わった（6 を書く）あと、10 を前提にした更新も拒む。
        let mut legacy = commit(&project, sample(), "k3");
        legacy.expect = Some(base(3, 10));
        store.commit_pressure(legacy).unwrap();
        let mut stale_limit = commit(&project, sample(), "k4");
        stale_limit.expect = Some(base(3, 10));
        assert!(matches!(
            store.commit_pressure(stale_limit),
            Err(StoreError::Conflict(_))
        ));
        let mut fresh = commit(&project, sample(), "k5");
        fresh.expect = Some(base(3, 6));
        store.commit_pressure(fresh).unwrap();
    }
}
