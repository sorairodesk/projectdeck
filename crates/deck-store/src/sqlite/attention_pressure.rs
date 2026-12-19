//! 注意予算と生成側の背圧（#272）の新ポリシーの表。設計 v2.7 §5.1。

use deck_api::{
    AttentionId, DEFAULT_ATTENTION_HOLD_LIMIT, IdempotencyKey, Mode, PressureRecord, ProjectId,
    ReleaseSource, StageConfig, Timestamp,
};
use rusqlite::{OptionalExtension, Row, Transaction, params};

use super::SqliteStore;
use super::read::many;
use super::value::time;
use crate::{
    AttentionPressureStore, EmergencyEvidence, EmergencyState, PressureAudit, PressureBase,
    PressureCommit, ReleaseEvidence, Reservation, ReservationState, ReserveOutcome, StoreError,
    StoredSettingsResponse,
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

/// 緊急割込みの証跡と監査を、判断を書く同じトランザクションで固定する（[`crate::StoreWrite::emergency`]）。
/// 同じ重複キー（企画・対象・判断種・前提版）の提示済みの証跡があれば `Conflict`（呼び出し側が全体を捨てる）。
fn write_emergency(tx: &Transaction<'_>, new: &crate::EmergencyWrite) -> Result<(), StoreError> {
    let e = &new.evidence;
    let presented: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM attention_emergency_evidence
         WHERE project = ?1 AND target = ?2 AND decision_kind = ?3 AND premise = ?4
           AND state = 'presented')",
        params![e.project.0, e.target, e.decision_kind, e.premise],
        |row| row.get(0),
    )?;
    if presented {
        return Err(StoreError::Conflict(
            "同じ緊急の判断が既に提示されている".into(),
        ));
    }
    tx.execute(
        "INSERT INTO attention_emergency_evidence(project, target, decision_kind, premise,
             attention, source, deadline, verified_at, state)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'presented')
         ON CONFLICT(project, target, decision_kind, premise) DO UPDATE SET
             attention = excluded.attention, source = excluded.source,
             deadline = excluded.deadline, verified_at = excluded.verified_at,
             state = 'presented'",
        params![
            e.project.0,
            e.target,
            e.decision_kind,
            e.premise,
            e.attention.0,
            e.source,
            e.deadline.unix_secs(),
            e.verified_at.unix_secs(),
        ],
    )?;
    for line in &new.audit {
        insert_audit(tx, line)?;
    }
    Ok(())
}

/// 判断（正本）の作成と同じ取引で、生成側が渡した予約（企画・要求 ID・判断の ID）を解放する。
/// 判断の ID だけでは解放先が決まらない（結び付けは企画内でだけ一意）ので、企画・要求 ID・結び付け
/// （`decision:<id>`）が全部一致する1件だけを解放する。この書き込みが作らない判断を指す渡し方は
/// 所属を確かめられないので `Conflict`。隔離は外さない（権限者の監査付きの経路に限る）。冪等。
pub(super) fn release_with_decisions(
    tx: &Transaction<'_>,
    at: Timestamp,
    events: &[deck_api::DeckEvent],
    releases: &[crate::ReservationRelease],
) -> Result<usize, StoreError> {
    crate::reject_duplicate_release_decisions(releases)?;
    let mut released = 0;
    for release in releases {
        let opened = events.iter().any(|event| {
            matches!(event, deck_api::DeckEvent::AttentionOpened(item) if item.id == release.decision)
        });
        if !opened {
            return Err(StoreError::Conflict(
                "解放を求める判断が、この書き込みで作る判断にない".into(),
            ));
        }
        let proof = ReleaseEvidence::Decision {
            request_id: release.request_id.clone(),
            decision: release.decision.clone(),
        };
        released += release_one(tx, &release.project, &proof, at, false)?;
    }
    Ok(released)
}

/// 証跡1件を、対象の予約（企画・要求 ID）と結び付けで照合して解放する。`quarantined` が偽なら予約中だけを解放する。
fn release_one(
    tx: &Transaction<'_>,
    project: &ProjectId,
    proof: &ReleaseEvidence,
    at: Timestamp,
    release_quarantined: bool,
) -> Result<usize, StoreError> {
    let (Some(binding), Some(reason)) = (proof.binding(), proof.reason()) else {
        return Err(StoreError::Conflict(
            "予約の解放には、結び付いた起動・判断の ID か取消の証跡が要る".into(),
        ));
    };
    let row: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT state, binding FROM attention_generation_admission
             WHERE project = ?1 AND request_id = ?2",
            params![project.0, proof.request_id()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((state, bound)) = row else {
        return Err(StoreError::Conflict(
            "証跡が結び付く予約がない（企画・要求 ID が一致しない）".into(),
        ));
    };
    if bound.as_deref() != Some(binding.as_str()) {
        return Err(StoreError::Conflict(
            "証跡が予約の結び付けと一致しない（別の予約の証跡、または結べない予約）".into(),
        ));
    }
    if state == "reserved" || (release_quarantined && state == "quarantined") {
        return Ok(tx.execute(
            "UPDATE attention_generation_admission
             SET state = 'released', release_reason = ?3, released_at = ?4
             WHERE project = ?1 AND request_id = ?2",
            params![project.0, proof.request_id(), reason, at.unix_secs()],
        )?);
    }
    Ok(0)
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

fn reservation(row: &Row<'_>) -> Result<Reservation, StoreError> {
    let state: String = row.get("state")?;
    let reason: Option<String> = row.get("release_reason")?;
    Ok(Reservation {
        project: ProjectId(row.get("project")?),
        request_id: row.get("request_id")?,
        producer: row.get("producer")?,
        kind: row.get("kind")?,
        binding: row.get("binding")?,
        state: if state == "reserved" {
            ReservationState::Reserved
        } else if state == "quarantined" {
            ReservationState::Quarantined
        } else {
            ReservationState::Released(reason.unwrap_or_default())
        },
        reserved_at: time(row.get("reserved_at")?)?,
        expires_at: time(row.get("expires_at")?)?,
    })
}

fn evidence(row: &Row<'_>) -> Result<EmergencyEvidence, StoreError> {
    let state: String = row.get("state")?;
    Ok(EmergencyEvidence {
        project: ProjectId(row.get("project")?),
        target: row.get("target")?,
        decision_kind: row.get("decision_kind")?,
        premise: row.get("premise")?,
        attention: AttentionId(row.get("attention")?),
        source: row.get("source")?,
        deadline: time(row.get("deadline")?)?,
        verified_at: time(row.get("verified_at")?)?,
        state: if state == "closed" {
            EmergencyState::Closed
        } else {
            EmergencyState::Presented
        },
    })
}

const RESERVATION_COLUMNS: &str =
    "project, request_id, producer, kind, binding, state, release_reason, reserved_at, expires_at";
const EVIDENCE_COLUMNS: &str =
    "project, target, decision_kind, premise, attention, source, deadline, verified_at, state";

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
        since: [
            since(row, "since_l1")?,
            since(row, "since_l2")?,
            since(row, "since_l3")?,
        ],
    })
}

const COLUMNS: &str = "generation, mode, l1_trigger, l1_release, l1_source, l2_trigger, l2_release,
    l2_source, l3_release, l3_source, max_concurrent, needs_reconfirm, blocked_l1, blocked_l2,
    since_l1, since_l2, since_l3";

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
             needs_reconfirm, blocked_l1, blocked_l2, since_l1, since_l2, since_l3, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
         ON CONFLICT(project) DO UPDATE SET
             generation = excluded.generation, mode = excluded.mode,
             l1_trigger = excluded.l1_trigger, l1_release = excluded.l1_release,
             l1_source = excluded.l1_source, l2_trigger = excluded.l2_trigger,
             l2_release = excluded.l2_release, l2_source = excluded.l2_source,
             l3_release = excluded.l3_release, l3_source = excluded.l3_source,
             max_concurrent = excluded.max_concurrent, needs_reconfirm = excluded.needs_reconfirm,
             blocked_l1 = excluded.blocked_l1, blocked_l2 = excluded.blocked_l2,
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
            secs(r.since[0]),
            secs(r.since[1]),
            secs(r.since[2]),
            at.unix_secs(),
        ],
    )?;
    Ok(())
}

impl AttentionPressureStore for SqliteStore {
    fn commit_emergency(
        &mut self,
        at: deck_api::Timestamp,
        events: Vec<deck_api::DeckEvent>,
        write: crate::EmergencyWrite,
    ) -> Result<deck_api::Rev, StoreError> {
        let tx = self.write_transaction()?;
        // 判断・証跡・監査は1つの取引。どれかが失敗すれば全部捨てる。
        let rev = super::apply_events(&tx, at, &events)?;
        write_emergency(&tx, &write)?;
        tx.commit()?;
        Ok(rev)
    }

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
        for audit in &commit.audit {
            insert_audit(&tx, audit)?;
        }
        tx.commit()?;
        Ok(())
    }

    fn reserve_admission(
        &mut self,
        new: Reservation,
        max_active: u64,
        _now: Timestamp,
    ) -> Result<ReserveOutcome, StoreError> {
        let tx = self.write_transaction()?;
        let existing: Option<String> = tx
            .query_row(
                "SELECT state FROM attention_generation_admission
                 WHERE project = ?1 AND request_id = ?2",
                params![new.project.0, new.request_id],
                |row| row.get(0),
            )
            .optional()?;
        // 同じ要求の行は、状態や期限にかかわらず上書きしない。期限は照合を始める契機にとどめ、解放が
        // 確定するまで同じ要求を再発行しない（結び付けの上書きも防ぐ）。
        match existing.as_deref() {
            Some("reserved") => return Ok(ReserveOutcome::Existing),
            Some("quarantined") => return Ok(ReserveOutcome::Quarantined),
            Some(_) => return Ok(ReserveOutcome::AlreadyReleased),
            None => {}
        }
        if let Some(binding) = &new.binding {
            let taken: i64 = tx.query_row(
                "SELECT COUNT(*) FROM attention_generation_admission
                 WHERE project = ?1 AND binding = ?2",
                params![new.project.0, binding],
                |row| row.get(0),
            )?;
            if taken > 0 {
                return Err(StoreError::Conflict(
                    "結び付けは別の要求の予約が既に持っている（結び付けは企画内で一意）".into(),
                ));
            }
        }
        let active: i64 = tx.query_row(
            "SELECT COUNT(*) FROM attention_generation_admission
             WHERE project = ?1 AND state IN ('reserved', 'quarantined')",
            params![new.project.0],
            |row| row.get(0),
        )?;
        if u64::try_from(active.max(0)).unwrap_or(0) >= max_active {
            return Ok(ReserveOutcome::Full);
        }
        tx.execute(
            "INSERT INTO attention_generation_admission(project, request_id, producer, kind, binding,
                 state, release_reason, reserved_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?7, 'reserved', NULL, ?5, ?6)",
            params![
                new.project.0,
                new.request_id,
                new.producer,
                new.kind,
                new.reserved_at.unix_secs(),
                new.expires_at.unix_secs(),
                new.binding,
            ],
        )?;
        tx.commit()?;
        Ok(ReserveOutcome::Reserved)
    }

    fn active_reservations(
        &self,
        project: &ProjectId,
        _now: Timestamp,
    ) -> Result<Vec<Reservation>, StoreError> {
        let sql = format!(
            "SELECT {RESERVATION_COLUMNS} FROM attention_generation_admission
             WHERE project = ?1 AND state IN ('reserved', 'quarantined')
             ORDER BY reserved_at, request_id"
        );
        many(&self.connection, &sql, params![project.0], reservation)
    }

    fn release_reservations(
        &mut self,
        project: &ProjectId,
        evidence: &[ReleaseEvidence],
        at: Timestamp,
    ) -> Result<usize, StoreError> {
        let tx = self.write_transaction()?;
        let mut released = 0;
        for proof in evidence {
            released += release_one(&tx, project, proof, at, true)?;
        }
        tx.commit()?;
        Ok(released)
    }

    fn quarantine_unbound_reservations(
        &mut self,
        project: &ProjectId,
    ) -> Result<Vec<String>, StoreError> {
        let tx = self.write_transaction()?;
        let ids = many(
            &tx,
            "SELECT request_id FROM attention_generation_admission
             WHERE project = ?1 AND binding IS NULL AND state = 'reserved' ORDER BY request_id",
            params![project.0],
            |row| Ok(row.get::<_, String>(0)?),
        )?;
        tx.execute(
            "UPDATE attention_generation_admission
             SET state = 'quarantined', release_reason = 'unbound_producer'
             WHERE project = ?1 AND binding IS NULL AND state = 'reserved'",
            params![project.0],
        )?;
        tx.commit()?;
        Ok(ids)
    }

    fn expire_reservations(
        &mut self,
        project: &ProjectId,
        now: Timestamp,
    ) -> Result<Vec<String>, StoreError> {
        let tx = self.write_transaction()?;
        let ids = many(
            &tx,
            "SELECT request_id FROM attention_generation_admission
             WHERE project = ?1 AND state = 'reserved' AND expires_at <= ?2 ORDER BY request_id",
            params![project.0, now.unix_secs()],
            |row| Ok(row.get::<_, String>(0)?),
        )?;
        tx.execute(
            "UPDATE attention_generation_admission
             SET state = 'quarantined', release_reason = 'expired_unconfirmed'
             WHERE project = ?1 AND state = 'reserved' AND expires_at <= ?2",
            params![project.0, now.unix_secs()],
        )?;
        tx.commit()?;
        Ok(ids)
    }

    fn emergency_evidence(
        &self,
        project: &ProjectId,
    ) -> Result<Vec<EmergencyEvidence>, StoreError> {
        let sql = format!(
            "SELECT {EVIDENCE_COLUMNS} FROM attention_emergency_evidence
             WHERE project = ?1 ORDER BY verified_at, attention"
        );
        many(&self.connection, &sql, params![project.0], evidence)
    }

    fn append_pressure_audit(&mut self, audit: Vec<PressureAudit>) -> Result<(), StoreError> {
        let tx = self.write_transaction()?;
        for line in &audit {
            insert_audit(&tx, line)?;
        }
        tx.commit()?;
        Ok(())
    }

    fn close_emergency(&mut self, attention: &AttentionId) -> Result<(), StoreError> {
        let tx = self.write_transaction()?;
        tx.execute(
            "UPDATE attention_emergency_evidence SET state = 'closed' WHERE attention = ?1",
            params![attention.0],
        )?;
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

    fn reservation_of(project: &ProjectId, id: &str, secs: i64, expires: i64) -> Reservation {
        Reservation {
            project: project.clone(),
            request_id: id.into(),
            producer: "todo_notice".into(),
            kind: "low_priority".into(),
            binding: Some(format!("launch:run-{id}")),
            state: ReservationState::Reserved,
            reserved_at: at(secs),
            expires_at: at(expires),
        }
    }

    #[test]
    fn unbound_reservations_are_quarantined_regardless_of_expiry_and_only_evidence_releases_them() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectId("p".into());
        let mut store = open(dir.path());
        let now = at(100);
        for id in ["a", "b"] {
            let mut unbound = reservation_of(&project, id, 100, 10_000);
            unbound.binding = None;
            store.reserve_admission(unbound, 5, now).unwrap();
        }
        // 期限内でも、結び付けのない予約は producer を問わず隔離する。結び付けのある予約は触らない。
        let mut other = reservation_of(&project, "x", 100, 10_000);
        other.producer = "bound".into();
        store.reserve_admission(other, 5, now).unwrap();
        let mut ids = store.quarantine_unbound_reservations(&project).unwrap();
        ids.sort();
        assert_eq!(ids, vec!["a".to_owned(), "b".to_owned()]);
        let live = store.active_reservations(&project, now).unwrap();
        assert_eq!(live.len(), 3);
        assert_eq!(
            live.iter()
                .filter(|r| r.state == ReservationState::Quarantined)
                .count(),
            2
        );
        // 期限は照合の契機にとどまり、未解放の予約は期限が過ぎても枠を消費し続ける
        // （隔離する前の期限切れの `Reserved` も同じ）。証跡のある解放だけが枠を空ける。
        assert_eq!(
            store
                .active_reservations(&project, at(20_000))
                .unwrap()
                .len(),
            3
        );
        // 結び付け（binding）のない予約は、どの証跡でも解放できない。
        let cancel = ReleaseEvidence::ConfirmedCancel {
            request_id: "a".into(),
            binding: "launch:run-a".into(),
            cancel_id: "cancel-1".into(),
        };
        assert!(
            store
                .release_reservations(&project, &[cancel], at(20_000))
                .is_err(),
            "結べない予約（binding なし）は証跡があっても解放しない"
        );
        assert_eq!(
            store
                .active_reservations(&project, at(20_000))
                .unwrap()
                .len(),
            3
        );
        // 結べる予約（binding あり）は、一致する取消の証跡で解放できる。
        assert_eq!(
            store
                .reserve_admission(reservation_of(&project, "bound", 100, 30_000), 9, now)
                .unwrap(),
            ReserveOutcome::Reserved
        );
        let cancel = ReleaseEvidence::ConfirmedCancel {
            request_id: "bound".into(),
            binding: "launch:run-bound".into(),
            cancel_id: "cancel-1".into(),
        };
        assert_eq!(
            store
                .active_reservations(&project, at(20_000))
                .unwrap()
                .len(),
            4,
            "解放するまで計上される"
        );
        assert_eq!(
            store
                .release_reservations(&project, &[cancel], at(20_000))
                .unwrap(),
            1
        );
        assert_eq!(
            store
                .active_reservations(&project, at(20_000))
                .unwrap()
                .len(),
            3,
            "解放した1件だけが外れる"
        );
    }

    #[test]
    fn reservations_stack_up_to_the_cap_are_idempotent_and_free_their_slot_when_released_or_expired()
     {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectId("p".into());
        let other = ProjectId("q".into());
        let mut store = open(dir.path());
        let now = at(100);
        let reserve = |store: &mut SqliteStore, id: &str, cap: u64| {
            store
                .reserve_admission(reservation_of(&project, id, 100, 200), cap, now)
                .unwrap()
        };
        assert_eq!(reserve(&mut store, "a", 2), ReserveOutcome::Reserved);
        assert_eq!(reserve(&mut store, "b", 2), ReserveOutcome::Reserved);
        assert_eq!(
            reserve(&mut store, "c", 2),
            ReserveOutcome::Full,
            "上限で止まる"
        );
        assert_eq!(
            reserve(&mut store, "a", 2),
            ReserveOutcome::Existing,
            "同じ要求は枠を二重に消費しない"
        );
        assert_eq!(store.active_reservations(&project, now).unwrap().len(), 2);
        // 別の企画には波及しない。
        assert_eq!(
            store
                .reserve_admission(reservation_of(&other, "a", 100, 200), 2, now)
                .unwrap(),
            ReserveOutcome::Reserved
        );
        // 解放すると枠が空く。再予約もできる。
        assert_eq!(
            store
                .release_reservations(
                    &project,
                    &[ReleaseEvidence::Launch {
                        request_id: "a".into(),
                        launch_id: "run-a".into()
                    }],
                    now
                )
                .unwrap(),
            1
        );
        assert_eq!(reserve(&mut store, "c", 2), ReserveOutcome::Reserved);
        // 期限が過ぎた予約は、期限だけでは解放も再発行もしない。期限は照合を始める契機にとどまり、
        // 隔離する前でも枠を消費し続け、同じ要求の結び付けを上書きして取り直すこともできない。
        let later = at(250);
        assert_eq!(
            store.active_reservations(&project, later).unwrap().len(),
            2,
            "期限切れの Reserved も解放が確定するまで計上する"
        );
        assert_eq!(
            reserve(&mut store, "d", 2),
            ReserveOutcome::Full,
            "期限切れの未確定の予約が枠を塞ぐ"
        );
        let mut rebinding = reservation_of(&project, "b", 250, 400);
        rebinding.binding = Some("launch:other".into());
        assert_eq!(
            store.reserve_admission(rebinding, 5, later).unwrap(),
            ReserveOutcome::Existing,
            "期限切れでも同じ要求の予約は上書きしない"
        );
        // 結び付けは企画内で一意。別の要求が同じ結び付けを持てない。
        let mut dup = reservation_of(&project, "e", 250, 400);
        dup.binding = Some("launch:run-b".into());
        assert!(store.reserve_admission(dup, 5, later).is_err());
        let mut expired = store.expire_reservations(&project, later).unwrap();
        expired.sort();
        assert_eq!(expired, vec!["b".to_owned(), "c".to_owned()]);
        assert_eq!(
            store.active_reservations(&project, later).unwrap().len(),
            2,
            "隔離は枠を消費し続ける"
        );
        assert_eq!(
            store
                .reserve_admission(reservation_of(&project, "b", 250, 400), 5, later)
                .unwrap(),
            ReserveOutcome::Quarantined,
            "隔離した要求は期限だけでは取り直せない"
        );
        // 証跡の参照が空なら解放しない。起動・判断の ID か確定した取消の証跡があるときだけ解放する。
        assert!(
            store
                .release_reservations(
                    &project,
                    &[ReleaseEvidence::Launch {
                        request_id: "b".into(),
                        launch_id: "  ".into()
                    }],
                    later
                )
                .is_err()
        );
        // 別の予約の証跡（要求 ID が違う・結び付けが違う）では解放しない。何も解放しない（全体を戻す）。
        for wrong in [
            ReleaseEvidence::Launch {
                request_id: "b".into(),
                launch_id: "run-c".into(),
            },
            ReleaseEvidence::Decision {
                request_id: "b".into(),
                decision: AttentionId("run-b".into()),
            },
            ReleaseEvidence::Launch {
                request_id: "zzz".into(),
                launch_id: "run-b".into(),
            },
        ] {
            assert!(
                store
                    .release_reservations(&project, &[wrong], later)
                    .is_err()
            );
        }
        // 正しい証跡と誤った証跡を同じ呼びで渡すと、正しい側も解放しない。
        assert!(
            store
                .release_reservations(
                    &project,
                    &[
                        ReleaseEvidence::Launch {
                            request_id: "b".into(),
                            launch_id: "run-b".into()
                        },
                        ReleaseEvidence::Launch {
                            request_id: "c".into(),
                            launch_id: "run-b".into()
                        },
                    ],
                    later
                )
                .is_err()
        );
        assert_eq!(store.active_reservations(&project, later).unwrap().len(), 2);
        assert_eq!(
            store
                .release_reservations(
                    &project,
                    &[ReleaseEvidence::Launch {
                        request_id: "b".into(),
                        launch_id: "run-b".into()
                    }],
                    later
                )
                .unwrap(),
            1
        );
        assert_eq!(
            store
                .reserve_admission(reservation_of(&project, "b", 250, 400), 5, later)
                .unwrap(),
            ReserveOutcome::AlreadyReleased,
            "解放済みの要求も結び付けを上書きして再発行しない"
        );
        drop(store);
        let store = open(dir.path());
        assert_eq!(store.active_reservations(&project, later).unwrap().len(), 1);
    }

    fn opened(id: &str) -> deck_api::DeckEvent {
        deck_api::DeckEvent::AttentionOpened(deck_api::AttentionItem {
            id: AttentionId(id.into()),
            kind: deck_api::AttentionKind::Decision,
            status: deck_api::AttentionStatus::Open,
            ask: "q".into(),
            options: Vec::new(),
            multi_select: false,
            recommended: None,
            work: None,
            session: None,
            permission: None,
            answer: None,
            created_at: at(10),
            resolved_at: None,
            deadline: Some(at(5000)),
            on_timeout: deck_api::TimeoutDefault::Hold,
            premise: None,
            replaces: None,
            resolution: None,
            risk: Some(deck_api::RiskTier::Irreversible),
            by_policy: None,
            reversal: None,
            display: None,
        })
    }

    fn decision_bound(project: &ProjectId, request: &str, decision: &str) -> Reservation {
        let mut r = reservation_of(project, request, 100, 200);
        r.binding = Some(format!("decision:{decision}"));
        r
    }

    fn state_of(
        store: &SqliteStore,
        project: &ProjectId,
        request: &str,
    ) -> Option<ReservationState> {
        let active = store.active_reservations(project, at(100)).unwrap();
        active
            .into_iter()
            .find(|r| r.request_id == request)
            .map(|r| r.state)
    }

    /// 判断（`decision`）を作り、企画・要求 ID を渡して、その予約の解放を同じ書き込みに載せる。
    fn open_releasing(
        project: &ProjectId,
        request: &str,
        decision: &str,
    ) -> (Vec<deck_api::DeckEvent>, Vec<crate::ReservationRelease>) {
        (
            vec![opened(decision)],
            vec![crate::ReservationRelease {
                project: project.clone(),
                request_id: request.into(),
                decision: AttentionId(decision.into()),
            }],
        )
    }

    fn write_releasing(
        store: &mut SqliteStore,
        now: i64,
        events: Vec<deck_api::DeckEvent>,
        releases: Vec<crate::ReservationRelease>,
    ) -> Result<deck_api::Rev, StoreError> {
        store.write(
            at(now),
            crate::StoreWrite {
                events,
                releases,
                ..crate::StoreWrite::default()
            },
        )
    }

    #[test]
    fn the_generator_names_project_and_request_and_only_that_reservation_is_released() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectId("p".into());
        let mut store = open(dir.path());
        for (request, decision) in [("r1", "d1"), ("r2", "d2")] {
            assert_eq!(
                store
                    .reserve_admission(decision_bound(&project, request, decision), 5, at(100))
                    .unwrap(),
                ReserveOutcome::Reserved
            );
        }
        // 解放を渡さない書き込みは、結び付いた判断を作っても何も解放しない（判断の作成だけでは解放しない）。
        store.commit(at(110), vec![opened("d1")]).unwrap();
        assert_eq!(
            store.active_reservations(&project, at(110)).unwrap().len(),
            2
        );
        // 生成側が企画・要求 ID を渡すと、その1件だけが同じ取引で解放される。
        let (events, releases) = open_releasing(&project, "r2", "d2");
        write_releasing(&mut store, 120, events, releases).unwrap();
        assert_eq!(state_of(&store, &project, "r2"), None);
        assert_eq!(
            state_of(&store, &project, "r1"),
            Some(ReservationState::Reserved)
        );
        // 解放済みの再送は冪等で、ほかの予約を巻き込まない。解放済みの要求は再発行できない。
        let (events, releases) = open_releasing(&project, "r2", "d2");
        let _ = write_releasing(&mut store, 130, events, releases);
        assert_eq!(
            state_of(&store, &project, "r1"),
            Some(ReservationState::Reserved)
        );
        assert_eq!(
            store
                .reserve_admission(decision_bound(&project, "r2", "d9"), 5, at(140))
                .unwrap(),
            ReserveOutcome::AlreadyReleased
        );
        // 再起動しても、判断も解放も残る。
        drop(store);
        let store = open(dir.path());
        assert!(store.attention(&AttentionId("d2".into())).is_ok());
        assert_eq!(state_of(&store, &project, "r2"), None);
        assert_eq!(
            state_of(&store, &project, "r1"),
            Some(ReservationState::Reserved)
        );
    }

    #[test]
    fn the_same_binding_in_two_projects_is_never_released_by_the_other_project() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (ProjectId("a".into()), ProjectId("b".into()));
        let mut store = open(dir.path());
        // 一意制約は（企画, binding）なので、同じ binding を2企画が持てる。要求 ID も同じにしてよい。
        for project in [&a, &b] {
            assert_eq!(
                store
                    .reserve_admission(decision_bound(project, "r1", "d1"), 5, at(100))
                    .unwrap(),
                ReserveOutcome::Reserved
            );
        }
        // 企画 a を名指すと、b の予約は解放されない。
        let (events, releases) = open_releasing(&a, "r1", "d1");
        write_releasing(&mut store, 120, events, releases).unwrap();
        assert_eq!(state_of(&store, &a, "r1"), None);
        assert_eq!(
            state_of(&store, &b, "r1"),
            Some(ReservationState::Reserved),
            "別企画の同じ結び付けは解放しない"
        );
        // 要求 ID が違えば（同じ企画でも）解放しない。所属が不明な渡し方は何も書かない。
        let (events, mut releases) = open_releasing(&b, "other", "d1");
        releases[0].request_id = "other".into();
        let rev = store.state().unwrap().rev;
        assert!(write_releasing(&mut store, 130, events, releases).is_err());
        assert_eq!(store.state().unwrap().rev, rev);
        assert_eq!(state_of(&store, &b, "r1"), Some(ReservationState::Reserved));
    }

    #[test]
    fn an_unowned_or_foreign_release_is_refused_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectId("p".into());
        let mut store = open(dir.path());
        store
            .reserve_admission(decision_bound(&project, "r1", "d1"), 5, at(100))
            .unwrap();
        let rev = store.state().unwrap().rev;
        // この書き込みが作らない判断を指す（所属を確かめられない）。
        let (_, releases) = open_releasing(&project, "r1", "d1");
        assert!(write_releasing(&mut store, 110, vec![opened("other")], releases).is_err());
        // 結び付けが違う判断。
        let (events, releases) = open_releasing(&project, "r1", "d2");
        assert!(write_releasing(&mut store, 111, events, releases).is_err());
        assert_eq!(store.state().unwrap().rev, rev, "判断も記録されない");
        assert!(store.attention(&AttentionId("d2".into())).is_err());
        assert_eq!(
            state_of(&store, &project, "r1"),
            Some(ReservationState::Reserved)
        );
    }

    #[test]
    fn a_failed_release_loses_the_decision_and_a_failed_write_keeps_the_reservation() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectId("p".into());
        let mut store = open(dir.path());
        store
            .reserve_admission(decision_bound(&project, "r1", "d1"), 5, at(100))
            .unwrap();
        // 予約の更新が書込み失敗する状況（同じ取引の後ろの処理が落ちる）。判断も記録されない。
        store
            .connection
            .execute_batch(
                "CREATE TRIGGER fail_release BEFORE UPDATE ON attention_generation_admission
                 BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
            )
            .unwrap();
        let rev = store.state().unwrap().rev;
        let (events, releases) = open_releasing(&project, "r1", "d1");
        assert!(write_releasing(&mut store, 120, events, releases).is_err());
        assert!(
            store.attention(&AttentionId("d1".into())).is_err(),
            "判断だけ進まない"
        );
        assert_eq!(store.state().unwrap().rev, rev);
        assert_eq!(
            state_of(&store, &project, "r1"),
            Some(ReservationState::Reserved)
        );
        // 逆向き：判断の書込みが同じ取引の途中で失敗すれば、解放も残らない。
        store
            .connection
            .execute_batch("DROP TRIGGER fail_release;")
            .unwrap();
        let broken = deck_api::DeckEvent::Gap(deck_api::Gap {
            since: deck_api::Rev(0),
            reason: "x".into(),
        });
        let (mut events, releases) = open_releasing(&project, "r1", "d1");
        events.push(broken);
        assert!(write_releasing(&mut store, 130, events, releases).is_err());
        assert_eq!(
            state_of(&store, &project, "r1"),
            Some(ReservationState::Reserved)
        );
        assert!(store.attention(&AttentionId("d1".into())).is_err());
        // 障害が直れば、同じ書込みの再送で両方が進む。
        let (events, releases) = open_releasing(&project, "r1", "d1");
        write_releasing(&mut store, 140, events, releases).unwrap();
        assert_eq!(state_of(&store, &project, "r1"), None);
    }

    #[test]
    fn creating_the_decision_does_not_lift_a_quarantine() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectId("p".into());
        let mut store = open(dir.path());
        store
            .reserve_admission(decision_bound(&project, "r1", "d1"), 5, at(100))
            .unwrap();
        store.expire_reservations(&project, at(300)).unwrap();
        let (events, releases) = open_releasing(&project, "r1", "d1");
        write_releasing(&mut store, 310, events, releases).unwrap();
        assert_eq!(
            state_of(&store, &project, "r1"),
            Some(ReservationState::Quarantined),
            "隔離の解除は権限者の監査付きの経路に限る"
        );
    }

    #[test]
    fn an_emergency_fixes_the_decision_the_evidence_and_the_audit_in_one_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectId("p".into());
        let mut store = open(dir.path());
        let write = |attention: &str, deadline: i64, audit_on: bool| crate::EmergencyWrite {
            evidence: EmergencyEvidence {
                project: project.clone(),
                target: "o/r#1".into(),
                decision_kind: "decision".into(),
                premise: "sha1".into(),
                attention: AttentionId(attention.into()),
                source: "human".into(),
                deadline: at(deadline),
                verified_at: at(10),
                state: EmergencyState::Presented,
            },
            audit: if audit_on {
                vec![PressureAudit {
                    at: at(10),
                    project: project.clone(),
                    operation: "emergency_accepted".into(),
                    principal: "u".into(),
                    generation: 0,
                    detail: String::new(),
                }]
            } else {
                Vec::new()
            },
        };
        store
            .commit_emergency(at(10), vec![opened("a1")], write("a1", 5000, true))
            .unwrap();
        assert!(store.attention(&AttentionId("a1".into())).is_ok());
        assert_eq!(store.emergency_evidence(&project).unwrap().len(), 1);
        assert_eq!(store.pressure_audit(&project).unwrap().len(), 1);
        // 同じ重複キーの提示済みがあれば、判断も証跡も監査も何も書かない。
        let rev = store.state().unwrap().rev;
        assert!(matches!(
            store.commit_emergency(at(11), vec![opened("a2")], write("a2", 6000, true)),
            Err(StoreError::Conflict(_))
        ));
        assert!(store.attention(&AttentionId("a2".into())).is_err());
        assert_eq!(store.state().unwrap().rev, rev);
        let kept = store.emergency_evidence(&project).unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].deadline, at(5000), "期限は証跡だけでは変わらない");
        assert_eq!(store.pressure_audit(&project).unwrap().len(), 1);
        // 閉じたあとの同じ前提の再発は、新しい証跡になる。
        store.close_emergency(&AttentionId("a1".into())).unwrap();
        store
            .commit_emergency(at(12), vec![opened("a4")], write("a4", 7000, true))
            .unwrap();
        assert_eq!(
            store.emergency_evidence(&project).unwrap()[0].attention.0,
            "a4"
        );
    }
}
