//! 判断の説明パック（#246、設計書 v2.9）の SQLite 実装。
//!
//! 書込みは [`plan`]（`BEGIN IMMEDIATE` の後・イベント適用の前）→ イベント適用 → [`finish`]（適用の後・
//! コミットの前）の順で、閉鎖イベント・パック・応答キー・原因・登録を同じトランザクションに入れる。
//! どこかで `Err` を返せば、呼ぶ側がトランザクションを捨てる（何も確定しない）。

use std::collections::HashSet;

use deck_api::{
    AttentionAnswer, AttentionId, AttentionKind, AttentionStatus, CANONICAL_VERSION,
    DecisionExplanationPack, DecisionPresentation, DecisionScope, DeckEvent, HASH_ALGORITHM,
    PACK_RECORD_KIND, PACK_SCHEMA_VERSION, PackIntegrity, PackResolution, ProjectId, Rev,
    Timestamp,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use super::SqliteStore;
use super::value::{text, time};
use crate::decision_explanation::*;
use crate::{StoreError, StoreWrite};

fn conflict<T>(message: impl Into<String>) -> Result<T, StoreError> {
    Err(StoreError::Conflict(message.into()))
}

// ---- 設定 ----

fn scope_row(
    c: &Connection,
    project: &str,
    scope: &str,
) -> Result<Option<DecisionScopeRow>, StoreError> {
    let row = c
        .query_row(
            "SELECT enabled, revision, generation, updated_at FROM decision_explanation_scopes
             WHERE project = ?1 AND scope = ?2",
            params![project, scope],
            |row| {
                Ok((
                    row.get::<_, bool>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((enabled, revision, generation, updated_at)) = row else {
        return Ok(None);
    };
    let Some(scope) = DecisionScope::parse(scope) else {
        // 許可リストにない区分が手で入っていても、有効扱いしない（読み飛ばす）。
        return Ok(None);
    };
    Ok(Some(DecisionScopeRow {
        project: ProjectId(project.to_string()),
        scope,
        enabled,
        revision,
        generation,
        updated_at: time(updated_at)?,
    }))
}

fn status_is_open(c: &Connection, id: &str) -> Result<Option<bool>, StoreError> {
    let status: Option<String> = c
        .query_row(
            "SELECT coalesce(r.status, a.status) FROM attention a
             LEFT JOIN attention_resolutions r ON r.rev = a.resolution_rev
             WHERE a.id = ?1",
            [id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(status.map(|s| s == "open"))
}

struct Enrolled {
    project: String,
    scope: String,
    generation: i64,
    strict: bool,
}

fn enrolled(c: &Connection, id: &str) -> Result<Option<Enrolled>, StoreError> {
    let row = c
        .query_row(
            "SELECT e.project, e.scope, e.generation, s.enabled, s.generation
             FROM decision_scope_enrollments e
             LEFT JOIN decision_explanation_scopes s ON s.project = e.project AND s.scope = e.scope
             WHERE e.judgment_id = ?1",
            [id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<bool>>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                ))
            },
        )
        .optional()?;
    Ok(
        row.map(|(project, scope, generation, enabled, current)| Enrolled {
            strict: ENROLLMENT_BUILD
                && DecisionScope::parse(&scope).is_some()
                && enabled == Some(true)
                && current == Some(generation),
            project,
            scope,
            generation,
        }),
    )
}

/// 厳格に強制する範囲で、今 Open の判断。
fn strict_open(c: &Connection, id: &str) -> Result<bool, StoreError> {
    Ok(match enrolled(c, id)? {
        Some(e) if e.strict => status_is_open(c, id)? == Some(true),
        _ => false,
    })
}

/// 厳格に強制する範囲で、今 Open の判断の ID を1回の問い合わせで集める（閉じた登録は読まない）。
/// 未解決の見方は [`status_is_open`] と同じ。
fn open_strict_ids(c: &Connection) -> Result<HashSet<String>, StoreError> {
    let mut statement = c.prepare(
        "SELECT e.judgment_id, e.scope FROM decision_scope_enrollments e
         JOIN decision_explanation_scopes s ON s.project = e.project AND s.scope = e.scope
         JOIN attention a ON a.id = e.judgment_id
         LEFT JOIN attention_resolutions r ON r.rev = a.resolution_rev
         WHERE s.enabled = 1 AND s.generation = e.generation
           AND coalesce(r.status, a.status) = 'open'",
    )?;
    let rows: Vec<(String, String)> = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(rows
        .into_iter()
        .filter(|(_, scope)| DecisionScope::parse(scope).is_some())
        .map(|(id, _)| id)
        .collect())
}

// ---- 書込みの計画と確定 ----

pub(super) struct PackPlan {
    commit: DecisionPackCommit,
    closure_index: usize,
    presentation: DecisionPresentation,
    chosen_keys: Vec<String>,
}

pub(super) struct Plan {
    /// 計画の時点で厳格範囲の Open だった判断。適用の後に、検査していない閉鎖がないかを見る。
    strict_open_before: HashSet<String>,
    /// 検査済みの閉鎖（添字、判断 ID、原因）。
    checked: Vec<(usize, AttentionId, ClosureCause)>,
    pack: Option<PackPlan>,
}

/// 説明パックの移行を済ませた保存先か。`create_up_to_version` で作る旧い版の保存先（旧版の挙動を確かめる
/// 試験）には説明パックの表がないので、その書込みでは何も検査・保存しない。
///
/// 表の有無では決めない。移行済みなのに表が欠けた保存先を「対象外」と見なすと、正式対象の判断待ちが
/// 普通の質問として出るので、続く問い合わせを失敗させてエラーにする。
fn schema_ready(c: &Connection) -> Result<bool, StoreError> {
    let version: u32 = c.pragma_query_value(None, "user_version", |row| row.get(0))?;
    Ok(version >= super::schema::DECISION_EXPLANATION_VERSION)
}

pub(super) fn plan(
    tx: &Transaction<'_>,
    write: &StoreWrite,
    pack: Option<&DecisionPackCommit>,
) -> Result<Plan, StoreError> {
    if !schema_ready(tx)? {
        return Ok(Plan {
            strict_open_before: HashSet::new(),
            checked: Vec::new(),
            pack: None,
        });
    }
    let any_enrollment: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM decision_scope_enrollments)",
        [],
        |row| row.get(0),
    )?;
    let mut plan = Plan {
        strict_open_before: HashSet::new(),
        checked: Vec::new(),
        pack: None,
    };
    validate_enrollments(tx, write)?;
    if any_enrollment && ENROLLMENT_BUILD {
        plan.strict_open_before = open_strict_ids(tx)?;
    }

    // タグ：厳格範囲の Open を閉じる出来事に付けたものだけ採る。区分外に来た補助タグは、除外して計測・
    // ログだけ残す（保存はしない。閉鎖は続ける）。添字や ID が合わないタグは、厳格範囲なら拒否する。
    let mut tags: Vec<&AttentionClosureTag> = Vec::new();
    for tag in &write.attention_closures {
        let target = match write.events.get(tag.event_index) {
            Some(DeckEvent::AttentionResolved(r)) if r.id == tag.judgment_id => Some(r),
            _ => None,
        };
        let strict = strict_open(tx, &tag.judgment_id.0)?;
        match (target, strict) {
            (Some(_), true) => {
                if tags.iter().any(|t| t.event_index == tag.event_index) {
                    return conflict(format!(
                        "閉鎖のタグが重複している: 添字 {}",
                        tag.event_index
                    ));
                }
                tags.push(tag);
            }
            (None, true) => {
                return conflict(format!(
                    "閉鎖のタグが出来事と合わない: {} 添字 {}",
                    tag.judgment_id, tag.event_index
                ));
            }
            (_, false) => eprintln!(
                "deck-store: 区分外の判断 {} に補助タグが来たので除外した（閉鎖は続ける）",
                tag.judgment_id
            ),
        }
    }
    for (index, event) in write.events.iter().enumerate() {
        let DeckEvent::AttentionResolved(resolved) = event else {
            continue;
        };
        if !strict_open(tx, &resolved.id.0)? {
            continue;
        }
        let Some(tag) = tags.iter().find(|t| t.event_index == index) else {
            return conflict(format!(
                "{} は登録済みの通常の判断待ちなので、閉鎖にはタグが要る",
                resolved.id
            ));
        };
        if tag.judgment_id != resolved.id || !tag.cause.fits(resolved) {
            return conflict(format!(
                "{} の閉鎖の原因 {} が出来事の形と合わない",
                resolved.id,
                tag.cause.as_str()
            ));
        }
        plan.checked.push((index, resolved.id.clone(), tag.cause));
    }

    // パック：人の回答・見送りの閉鎖にだけ付く。
    let human: Vec<&(usize, AttentionId, ClosureCause)> =
        plan.checked.iter().filter(|c| c.2.needs_pack()).collect();
    match (pack, human.as_slice()) {
        (None, []) => {}
        (None, _) => {
            return conflict("人の回答・見送りには正式パック（DecisionPackCommit）が要る");
        }
        (Some(_), []) => {
            return conflict(
                "正式パックは、厳格範囲の人の回答・見送りにだけ付けられる（範囲外・システム閉鎖には付けない）",
            );
        }
        (Some(commit), [(index, id, _)]) => {
            if &commit.judgment_id != id {
                return conflict("パックの判断 ID が閉じる判断と違う");
            }
            let key = write.response.as_ref().map(|r| &r.key);
            if key != Some(&commit.response_key) {
                return conflict("パックの応答キーと StoreWrite.response のキーが一致しない");
            }
            plan.pack = Some(plan_pack(tx, write, commit, *index)?);
        }
        (Some(_), _) => return conflict("1つのバッチでパックを要求する閉鎖は1件まで"),
    }
    Ok(plan)
}

fn validate_enrollments(tx: &Transaction<'_>, write: &StoreWrite) -> Result<(), StoreError> {
    let mut indexes = HashSet::new();
    let mut ids = HashSet::new();
    for enrollment in &write.attention_enrollments {
        if !ENROLLMENT_BUILD {
            return conflict("このビルドは判断の説明パックの登録に対応していない");
        }
        let Some(DeckEvent::AttentionOpened(item)) = write.events.get(enrollment.event_index)
        else {
            return conflict("登録の添字が AttentionOpened を指していない");
        };
        if item.id != enrollment.judgment_id
            || !indexes.insert(enrollment.event_index)
            || !ids.insert(enrollment.judgment_id.clone())
        {
            return conflict("登録とOpenが1対1に対応していない");
        }
        match enrollment.issuer {
            EnrollmentIssuer::DotAsk => {}
        }
        if !matches!(item.kind, AttentionKind::Decision | AttentionKind::Question)
            || item.permission.is_some()
            || item.is_by_policy()
        {
            return conflict("登録できない種類・属性の判断待ち");
        }
        // 登録と閉鎖を同じ書き込みに入れると、適用前の登録だけを見る閉鎖の検査（タグ・パック）を通らない。
        if item.status != AttentionStatus::Open
            || write.events.iter().any(
                |event| matches!(event, DeckEvent::AttentionResolved(r) if r.id == enrollment.judgment_id),
            )
        {
            return conflict("登録する判断待ちは、同じ書き込みの中で閉じられない");
        }
        let project_known: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1)",
            [&enrollment.project.0],
            |row| row.get(0),
        )?;
        if !project_known {
            return conflict("登録の企画が見つからない");
        }
        match scope_row(tx, &enrollment.project.0, enrollment.scope.as_str())? {
            Some(row) if row.enabled && row.generation == enrollment.generation => {}
            _ => return conflict("区分が ON でない（または世代が違う）ので登録できない"),
        }
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM decision_scope_enrollments WHERE judgment_id = ?1)",
            [&enrollment.judgment_id.0],
            |row| row.get(0),
        )?;
        if exists {
            return conflict("この判断待ちはもう登録してある（既存の Open は登録し直さない）");
        }
    }
    Ok(())
}

fn plan_pack(
    tx: &Transaction<'_>,
    write: &StoreWrite,
    commit: &DecisionPackCommit,
    closure_index: usize,
) -> Result<PackPlan, StoreError> {
    if !ENROLLMENT_BUILD {
        return conflict("このビルドは正式パックに対応していない");
    }
    let Some(DeckEvent::AttentionResolved(resolved)) = write.events.get(closure_index) else {
        return conflict("パックの閉鎖の添字が合わない");
    };
    let Some(row) = enrolled(tx, &commit.judgment_id.0)? else {
        return conflict("この判断待ちは登録されていない");
    };
    if !row.strict || row.project != commit.project.0 || row.scope != commit.scope.as_str() {
        return conflict("パックの企画・区分が登録と合わない");
    }
    // 設定の revision は、読んだ値と同じであること（処理中に設定が変わったら、保存条件の競合）。
    match scope_row(tx, &row.project, &row.scope)? {
        Some(setting)
            if setting.enabled
                && setting.generation == row.generation
                && setting.revision == commit.expected_scope_revision => {}
        _ => return conflict("設定が変わったので保存条件が合わない（再表示して出し直す）"),
    }
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM decision_explanation_packs WHERE judgment_id = ?1)",
        [&commit.judgment_id.0],
        |row| row.get(0),
    )?;
    if exists {
        return conflict("この判断のパックはもうある");
    }
    if commit.pack_id.trim().is_empty() {
        return conflict("pack_id が空");
    }
    // 現行の提示版で、ハッシュを再検証できること。
    let current: Option<String> = tx
        .query_row(
            "SELECT presentation_id FROM decision_presentations
             WHERE judgment_id = ?1 AND is_current = 1",
            [&commit.judgment_id.0],
            |row| row.get(0),
        )
        .optional()?;
    if current.as_deref() != Some(commit.presentation_id.as_str()) {
        return conflict(format!(
            "{}: 見せた提示版が現行ではない（再表示が要る）",
            deck_api::DECISION_PRESENTATION_STALE
        ));
    }
    let Some(presentation) = read_presentation(tx, &commit.presentation_id)? else {
        return conflict(format!(
            "{}: 提示版が見つからない（再表示が要る）",
            deck_api::DECISION_PRESENTATION_STALE
        ));
    };
    if presentation.judgment_id != commit.judgment_id
        || presentation.project_id != commit.project
        || presentation.scope != commit.scope
    {
        return conflict("提示版の判断・企画・区分が合わない");
    }
    // 選択肢・理由と出来事の整合。選んだ案のキーは、出来事の添字と提示版から store が決める。
    let (operation, chosen_keys) = match &resolved.answer {
        Some(AttentionAnswer::Choice(choice)) => {
            let mut keys = Vec::new();
            for index in &choice.indexes {
                let Some(option) = presentation.snapshot.options.get(*index as usize) else {
                    return conflict("選んだ案が提示版にない");
                };
                keys.push(option.key.clone());
            }
            // 本文は伏字・正規化済みの版（trim）がイベントとパックで完全に一致すること。
            let event_edits = choice
                .edits
                .as_deref()
                .map(str::trim)
                .filter(|e| !e.is_empty());
            let edited = event_edits.is_some();
            if event_edits != commit.edits.as_deref().map(str::trim) {
                return conflict("修正指示の本文がイベントの答えと合わない");
            }
            if commit.answer_text.is_some() {
                return conflict("選択の答えに自由記述は付けられない");
            }
            (
                if edited {
                    "approve_with_edits"
                } else {
                    "approve"
                },
                keys,
            )
        }
        Some(AttentionAnswer::Text(answer)) => {
            let event_text = Some(answer.text.trim()).filter(|t| !t.is_empty());
            if commit.edits.is_some() || event_text != commit.answer_text.as_deref().map(str::trim)
            {
                return conflict("自由記述の本文がイベントの答えと合わない");
            }
            ("text", Vec::new())
        }
        Some(AttentionAnswer::Dismiss(dismiss)) => {
            let Some(reason) = commit.reason.as_ref().filter(|r| r.is_meaningful()) else {
                return conflict("却下・見送りには意味のある理由が要る");
            };
            if dismiss.reason.as_deref() != Some(reason.summary().as_str()) {
                return conflict("理由が閉じる出来事の理由と合わない");
            }
            ("dismiss", Vec::new())
        }
        _ => return conflict("正式パックにできない答え"),
    };
    if commit.operation != operation {
        return conflict("操作がイベントと合わない");
    }
    Ok(PackPlan {
        commit: commit.clone(),
        closure_index,
        presentation,
        chosen_keys,
    })
}

/// 適用の後、コミットの前。検査済みの閉鎖の投影を照合し、検査していない閉鎖を拒み、パック・応答の対応・
/// 原因・登録を同じトランザクションに書く。
pub(super) fn finish(
    tx: &Transaction<'_>,
    at: Timestamp,
    write: &StoreWrite,
    plan: &Plan,
    revs: &[Rev],
) -> Result<(), StoreError> {
    if !schema_ready(tx)? {
        return Ok(());
    }
    // 検査済みの閉鎖：確定した投影とイベント固有の rev・判断 ID・結果・時刻の照合。
    for (index, id, _) in &plan.checked {
        let (Some(rev), Some(DeckEvent::AttentionResolved(resolved))) =
            (revs.get(*index), write.events.get(*index))
        else {
            return conflict("閉鎖の添字が合わない");
        };
        let stored: Option<(String, String, i64)> = tx
            .query_row(
                "SELECT id, status, resolved_at FROM attention_resolutions WHERE rev = ?1",
                [rev.0],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let expected = (
            id.0.clone(),
            text(&resolved.status)?,
            resolved.resolved_at.unix_secs(),
        );
        if stored.as_ref() != Some(&expected) {
            return conflict(format!("{id} の確定した投影が閉じる出来事と合わない"));
        }
    }
    // 派生した閉鎖を含め、検査済みでない厳格な Open の閉鎖は、ロールバックして異常を知らせる。
    for id in &plan.strict_open_before {
        let checked = plan.checked.iter().any(|(_, c, _)| c.0 == *id);
        if !checked && status_is_open(tx, id)? != Some(true) {
            return conflict(format!(
                "{id} が、検査していない閉鎖で閉じた（派生した閉鎖は受け付けない）"
            ));
        }
    }
    // 原因：厳格範囲の検査済みの閉鎖だけ、イベント固有の rev をキーに保存する。
    for (index, id, cause) in &plan.checked {
        tx.execute(
            "INSERT INTO decision_closure_causes(closure_rev, judgment_id, route_class, cause)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                revs[*index].0,
                id.0,
                deck_api::SCOPE_ORDINARY_ANSWER,
                cause.as_str()
            ],
        )?;
    }
    if let Some(pack) = &plan.pack {
        insert_pack(tx, at, write, pack, revs)?;
    }
    // 登録：同じトランザクションで Open と1対1に固定する（唯一の挿入箇所）。
    for enrollment in &write.attention_enrollments {
        let rev = revs
            .get(enrollment.event_index)
            .ok_or_else(|| StoreError::Conflict("登録の添字が合わない".into()))?;
        if status_is_open(tx, &enrollment.judgment_id.0)? != Some(true) {
            return conflict(format!(
                "{} は適用のあとで未解決ではないので登録できない",
                enrollment.judgment_id
            ));
        }
        tx.execute(
            "INSERT INTO decision_scope_enrollments
                 (judgment_id, project, scope, generation, issuer, open_rev, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                enrollment.judgment_id.0,
                enrollment.project.0,
                enrollment.scope.as_str(),
                enrollment.generation,
                enrollment.issuer.as_str(),
                rev.0,
                at.unix_secs()
            ],
        )?;
    }
    Ok(())
}

fn insert_pack(
    tx: &Transaction<'_>,
    at: Timestamp,
    write: &StoreWrite,
    plan: &PackPlan,
    revs: &[Rev],
) -> Result<(), StoreError> {
    let Some(DeckEvent::AttentionResolved(resolved)) = write.events.get(plan.closure_index) else {
        return conflict("パックの閉鎖の添字が合わない");
    };
    let rev = revs[plan.closure_index];
    let commit = &plan.commit;
    let presentation = &plan.presentation;
    let mut pack = DecisionExplanationPack {
        schema_version: PACK_SCHEMA_VERSION,
        record_kind: PACK_RECORD_KIND.to_string(),
        pack_id: commit.pack_id.clone(),
        judgment_id: commit.judgment_id.clone(),
        project_id: commit.project.clone(),
        scope: commit.scope,
        presentation_id: presentation.presentation_id.clone(),
        presentation_hash: presentation.presentation_hash.clone(),
        snapshot: presentation.snapshot.clone(),
        resolution: PackResolution {
            resolved_at: resolved.resolved_at,
            event_rev: rev.0,
            actor_kind: "user".into(),
            principal_ref: commit.principal_ref.clone(),
            chosen_keys: plan.chosen_keys.clone(),
            operation: commit.operation.clone(),
            edits: commit.edits.clone(),
            answer_text: commit.answer_text.clone(),
            reason: commit.reason.clone(),
        },
        materials: presentation.materials.clone(),
        session_refs: presentation.session_refs.clone(),
        redaction: presentation.redaction.clone(),
        integrity: PackIntegrity {
            canonical_version: CANONICAL_VERSION,
            hash_algorithm: HASH_ALGORITHM.to_string(),
            content_hash: String::new(),
            projection_hash: None,
        },
    };
    // 閉鎖 rev を含めて計算する（バッチ末尾の rev・クライアント指定・読み戻しでは代用しない）。
    let hash = pack_content_hash(&pack)?;
    pack.integrity.content_hash = hash.clone();
    let body = serde_json::to_string(&pack).map_err(|e| StoreError::Io(e.to_string()))?;
    tx.execute(
        "INSERT INTO decision_explanation_packs
             (pack_id, judgment_id, closure_rev, project, scope, presentation_id, schema_version,
              canonical_version, content_hash, body, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            pack.pack_id,
            pack.judgment_id.0,
            rev.0,
            pack.project_id.0,
            pack.scope.as_str(),
            pack.presentation_id,
            pack.schema_version,
            CANONICAL_VERSION,
            hash,
            body,
            at.unix_secs()
        ],
    )?;
    tx.execute(
        "INSERT INTO decision_explanation_receipts
             (response_key, principal_ref, judgment_id, pack_id, closure_rev)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            commit.response_key.0,
            commit.principal_ref,
            commit.judgment_id.0,
            pack.pack_id,
            rev.0
        ],
    )?;
    // 確定の後続配信（頼んだ dot への知らせ）は、確定と同じトランザクションで「未配信」と記録する。
    tx.execute(
        "INSERT INTO decision_answer_deliveries(judgment_id, closure_rev, created_at)
         VALUES (?1, ?2, ?3)",
        params![commit.judgment_id.0, rev.0, at.unix_secs()],
    )?;
    Ok(())
}

// ---- 提示版 ----

/// 提示版の中身（ID・時刻・ハッシュ・通し番号を除く）の指紋。同じ内容なら新しい版を作らない。
fn fingerprint(p: &DecisionPresentation) -> Result<String, StoreError> {
    let value = serde_json::json!({
        "judgment_id": p.judgment_id,
        "project_id": p.project_id,
        "scope": p.scope,
        "snapshot": p.snapshot,
        "materials": p.materials,
        "session_refs": p.session_refs,
        "redaction": p.redaction,
    });
    Ok(sha256_hex(canonical_json(&value).as_bytes()))
}

fn read_presentation(c: &Connection, id: &str) -> Result<Option<DecisionPresentation>, StoreError> {
    let row: Option<(String, String)> = c
        .query_row(
            "SELECT body, presentation_hash FROM decision_presentations WHERE presentation_id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((body, column_hash)) = row else {
        return Ok(None);
    };
    let presentation: DecisionPresentation = serde_json::from_str(&body)
        .map_err(|e| StoreError::Conflict(format!("提示版を読めない（未知の版）: {e}")))?;
    let recomputed = presentation_content_hash(&presentation)?;
    if recomputed != column_hash || recomputed != presentation.presentation_hash {
        return conflict("提示版のハッシュが一致しない");
    }
    Ok(Some(presentation))
}

// ---- パックの照合 ----

fn verify(
    body: &str,
    column_hash: &str,
    schema_version: i64,
    canonical_version: i64,
    judgment: &str,
    closure_rev: i64,
) -> PackLookup {
    if schema_version != i64::from(PACK_SCHEMA_VERSION)
        || canonical_version != i64::from(CANONICAL_VERSION)
    {
        return PackLookup::Unreproducible(format!(
            "未知の版（schema_version {schema_version}、正規化 {canonical_version}）"
        ));
    }
    let pack: DecisionExplanationPack = match serde_json::from_str(body) {
        Ok(pack) => pack,
        Err(error) => return PackLookup::Unreproducible(format!("本文を読めない: {error}")),
    };
    if pack.schema_version != PACK_SCHEMA_VERSION
        || pack.record_kind != PACK_RECORD_KIND
        || pack.integrity.canonical_version != CANONICAL_VERSION
        || pack.integrity.hash_algorithm != HASH_ALGORITHM
    {
        return PackLookup::Unreproducible("本文の版が未知".into());
    }
    match pack_content_hash(&pack) {
        Ok(hash) if hash == column_hash && hash == pack.integrity.content_hash => {}
        _ => return PackLookup::Unreproducible("ハッシュが一致しない".into()),
    }
    if pack.judgment_id.0 != judgment || pack.resolution.event_rev != closure_rev {
        return PackLookup::Unreproducible("判断 ID・閉鎖 rev が索引と一致しない".into());
    }
    PackLookup::Verified(Box::new(pack))
}

fn read_pack(c: &Connection, judgment: &str) -> Result<PackLookup, StoreError> {
    let row: Option<(String, String, i64, i64, i64)> = c
        .query_row(
            "SELECT body, content_hash, schema_version, canonical_version, closure_rev
             FROM decision_explanation_packs WHERE judgment_id = ?1",
            [judgment],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?;
    Ok(match row {
        None => PackLookup::Missing,
        Some((body, hash, schema, canonical, rev)) => {
            verify(&body, &hash, schema, canonical, judgment, rev)
        }
    })
}

impl DecisionExplanationStore for SqliteStore {
    fn decision_scopes(&self, project: &ProjectId) -> Result<Vec<DecisionScopeRow>, StoreError> {
        let scopes: Vec<String> = {
            let mut statement = self.connection.prepare(
                "SELECT scope FROM decision_explanation_scopes WHERE project = ?1 ORDER BY scope",
            )?;
            statement
                .query_map([&project.0], |row| row.get(0))?
                .collect::<Result<_, _>>()?
        };
        let mut rows = Vec::new();
        for scope in scopes {
            if let Some(row) = scope_row(&self.connection, &project.0, &scope)? {
                rows.push(row);
            }
        }
        Ok(rows)
    }

    fn set_decision_scopes(
        &mut self,
        project: &ProjectId,
        updates: &[DecisionScopeUpdate],
        at: Timestamp,
    ) -> Result<Option<Rev>, StoreError> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut seen = HashSet::new();
        let mut changed = Vec::new();
        for update in updates {
            if !seen.insert(update.scope) {
                return conflict("同じ区分を2回変えることはできない");
            }
            if update.enabled && !ENROLLMENT_BUILD {
                return conflict(
                    "このビルドは判断の説明パックの有効化に対応していないので、ON にできない",
                );
            }
            let known: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1)",
                [&project.0],
                |row| row.get(0),
            )?;
            if !known {
                return Err(StoreError::NotFound);
            }
            let current = scope_row(&tx, &project.0, update.scope.as_str())?;
            let (revision, generation, enabled) = current
                .as_ref()
                .map_or((0, 0, false), |r| (r.revision, r.generation, r.enabled));
            if revision != update.expected_revision {
                return conflict("設定の revision が食い違っている（読み直して出し直す）");
            }
            if update.enabled == enabled {
                continue;
            }
            changed.push(update.scope);
            // ON にするたびに世代を進める。OFF の間に開いた判断待ちと、前の世代の Open は対象にしない。
            let next_generation = if update.enabled {
                generation + 1
            } else {
                generation
            };
            tx.execute(
                "INSERT INTO decision_explanation_scopes
                     (project, scope, enabled, revision, generation, updated_at, changed_rev)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0)
                 ON CONFLICT(project, scope) DO UPDATE SET enabled = excluded.enabled,
                     revision = excluded.revision, generation = excluded.generation,
                     updated_at = excluded.updated_at",
                params![
                    project.0,
                    update.scope.as_str(),
                    update.enabled,
                    revision + 1,
                    next_generation,
                    at.unix_secs()
                ],
            )?;
            if update.enabled {
                // OFF → ON にした取引で、確定を片側だけ行う前の版の writer を締め出す。OFF にしても下げない。
                let raised = tx.execute(
                    "UPDATE deck_compat SET min_reader = max(min_reader, ?1) WHERE id = 1",
                    [super::schema::DECISION_EXPLANATION_VERSION],
                )?;
                if raised == 0 {
                    return conflict(
                        "保存先の min_reader を上げられなかったので、ON にしない（全体を戻す）",
                    );
                }
            }
        }
        // 印（`explained`）が変わるので、状態の版を進めて、条件つきの取得（ETag）の古い印を残さない。
        // 今ある出来事の記録の道で、その企画の今の値を1件記録する。失敗したら設定ごと戻る。
        let rev = if !changed.is_empty() {
            let current: i64 = tx.query_row(
                "SELECT rev FROM projects WHERE id = ?1",
                [&project.0],
                |row| row.get(0),
            )?;
            let summary = super::read::project(&tx, Rev(current))?;
            let (rev, _) =
                super::apply_events_revs(&tx, at, &[DeckEvent::ProjectUpdated(summary)])?;
            // 出来事の rev が決まってから、変わった区分の行に入れる（行を作るときの 0 は仮の値）。
            for scope in &changed {
                tx.execute(
                    "UPDATE decision_explanation_scopes SET changed_rev = ?3
                     WHERE project = ?1 AND scope = ?2",
                    params![project.0, scope.as_str(), rev.0],
                )?;
            }
            Some(rev)
        } else {
            None
        };
        tx.commit()?;
        Ok(rev)
    }

    fn decision_scopes_changed_rev(&self) -> Result<Option<Rev>, StoreError> {
        if !schema_ready(&self.connection)? {
            return Ok(None);
        }
        let rev: Option<i64> = self.connection.query_row(
            "SELECT max(changed_rev) FROM decision_explanation_scopes",
            [],
            |row| row.get(0),
        )?;
        Ok(rev.map(Rev))
    }

    fn decision_explained(&self, ids: &[AttentionId]) -> Result<HashSet<AttentionId>, StoreError> {
        if ids.is_empty() || !ENROLLMENT_BUILD || !schema_ready(&self.connection)? {
            return Ok(HashSet::new());
        }
        let wanted = serde_json::to_string(&ids.iter().map(|id| id.0.as_str()).collect::<Vec<_>>())
            .map_err(|error| StoreError::Io(error.to_string()))?;
        let mut statement = self.connection.prepare(
            "SELECT a.id FROM attention a
             LEFT JOIN attention_resolutions r ON r.rev = a.resolution_rev
             WHERE a.id IN (SELECT value FROM json_each(?1))
               AND CASE WHEN coalesce(r.status, a.status) = 'open'
                   THEN EXISTS (
                       SELECT 1 FROM decision_scope_enrollments e
                       JOIN decision_explanation_scopes s
                         ON s.project = e.project AND s.scope = e.scope
                       WHERE e.judgment_id = a.id AND e.scope = ?2
                         AND s.enabled = 1 AND s.generation = e.generation)
                   ELSE EXISTS (SELECT 1 FROM decision_explanation_packs p WHERE p.judgment_id = a.id)
                     OR EXISTS (SELECT 1 FROM decision_closure_causes c WHERE c.judgment_id = a.id)
                   END",
        )?;
        let found = statement
            .query_map(
                params![wanted, DecisionScope::OrdinaryAnswerAttention.as_str()],
                |row| row.get::<_, String>(0),
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(found.into_iter().map(AttentionId).collect())
    }

    fn decision_enrollment(
        &self,
        judgment: &AttentionId,
    ) -> Result<Option<DecisionEnrollment>, StoreError> {
        Ok(enrolled(&self.connection, &judgment.0)?.and_then(|e| {
            Some(DecisionEnrollment {
                judgment_id: judgment.clone(),
                project: ProjectId(e.project),
                scope: DecisionScope::parse(&e.scope)?,
                generation: e.generation,
                strict: e.strict,
            })
        }))
    }

    fn save_presentation(
        &mut self,
        mut presentation: DecisionPresentation,
        at: Timestamp,
    ) -> Result<DecisionPresentation, StoreError> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = presentation.judgment_id.0.clone();
        let Some(row) = enrolled(&tx, &id)? else {
            return conflict("登録されていない判断待ちには提示版を作らない");
        };
        if !row.strict
            || row.project != presentation.project_id.0
            || row.scope != presentation.scope.as_str()
        {
            return conflict("提示版の企画・区分が登録と合わない（または区分が ON でない）");
        }
        if status_is_open(&tx, &id)? != Some(true) {
            return conflict("閉じた判断待ちには提示版を作らない");
        }
        // 材料の抜粋ハッシュは store が算出する（渡された値は採用しない）。
        for material in &mut presentation.materials {
            material.excerpt_hash = excerpt_hash(&material.excerpt);
        }
        let current: Option<String> = tx
            .query_row(
                "SELECT presentation_id FROM decision_presentations
                 WHERE judgment_id = ?1 AND is_current = 1",
                [&id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(current) = current
            && let Some(existing) = read_presentation(&tx, &current)?
            && fingerprint(&existing)? == fingerprint(&presentation)?
        {
            return Ok(existing);
        }
        let seq: i64 = tx.query_row(
            "SELECT coalesce(max(seq), 0) + 1 FROM decision_presentations WHERE judgment_id = ?1",
            [&id],
            |row| row.get(0),
        )?;
        let hex = sha256_hex(format!("{id}#{seq}").as_bytes());
        presentation.presentation_id = format!("pres-{}", &hex[..16]);
        presentation.presented_at = at;
        presentation.presentation_hash = String::new();
        let hash = presentation_content_hash(&presentation)?;
        presentation.presentation_hash = hash.clone();
        let body =
            serde_json::to_string(&presentation).map_err(|e| StoreError::Io(e.to_string()))?;
        tx.execute(
            "UPDATE decision_presentations SET is_current = 0 WHERE judgment_id = ?1",
            [&id],
        )?;
        tx.execute(
            "INSERT INTO decision_presentations
                 (presentation_id, judgment_id, project, scope, seq, created_at, model_version,
                  canonical_version, presentation_hash, body, is_current)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 1)",
            params![
                presentation.presentation_id,
                id,
                presentation.project_id.0,
                presentation.scope.as_str(),
                seq,
                at.unix_secs(),
                presentation.snapshot.model_version,
                CANONICAL_VERSION,
                hash,
                body
            ],
        )?;
        tx.commit()?;
        Ok(presentation)
    }

    fn presentation(&self, id: &str) -> Result<Option<DecisionPresentation>, StoreError> {
        read_presentation(&self.connection, id)
    }

    fn decision_pack(&self, judgment: &AttentionId) -> Result<PackLookup, StoreError> {
        read_pack(&self.connection, &judgment.0)
    }

    fn decision_packs(
        &self,
        project: Option<&ProjectId>,
        limit: u32,
    ) -> Result<Vec<PackLookup>, StoreError> {
        let ids: Vec<String> = {
            let mut statement = self.connection.prepare(
                "SELECT judgment_id FROM decision_explanation_packs
                 WHERE (?1 IS NULL OR project = ?1) ORDER BY closure_rev DESC LIMIT ?2",
            )?;
            statement
                .query_map(params![project.map(|p| p.0.clone()), limit], |row| {
                    row.get(0)
                })?
                .collect::<Result<_, _>>()?
        };
        ids.iter()
            .map(|id| read_pack(&self.connection, id))
            .collect()
    }

    fn decision_closure_cause(
        &self,
        rev: i64,
    ) -> Result<Option<(AttentionId, ClosureCause)>, StoreError> {
        let row: Option<(String, String)> = self
            .connection
            .query_row(
                "SELECT judgment_id, cause FROM decision_closure_causes WHERE closure_rev = ?1",
                [rev],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        Ok(row.and_then(|(id, cause)| Some((AttentionId(id), ClosureCause::parse(&cause)?))))
    }

    fn decision_closure_cause_of(
        &self,
        judgment: &AttentionId,
    ) -> Result<Option<ClosureCause>, StoreError> {
        if !schema_ready(&self.connection)? {
            return Ok(None);
        }
        let cause: Option<String> = self
            .connection
            .query_row(
                "SELECT cause FROM decision_closure_causes WHERE judgment_id = ?1",
                [&judgment.0],
                |row| row.get(0),
            )
            .optional()?;
        Ok(cause.and_then(|c| ClosureCause::parse(&c)))
    }

    fn pending_answer_deliveries(&self) -> Result<Vec<AttentionId>, StoreError> {
        if !schema_ready(&self.connection)? {
            return Ok(Vec::new());
        }
        let mut statement = self.connection.prepare(
            "SELECT judgment_id FROM decision_answer_deliveries
             WHERE delivered_at IS NULL ORDER BY closure_rev",
        )?;
        let ids = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(ids.into_iter().map(AttentionId).collect())
    }

    fn accept_answer_delivery(
        &mut self,
        judgment: &AttentionId,
        coordinator: &deck_api::CoordinatorId,
        text: &str,
        at: Timestamp,
    ) -> Result<bool, StoreError> {
        if !schema_ready(&self.connection)? {
            return Ok(false);
        }
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let rev: Option<i64> = tx
            .query_row(
                "SELECT closure_rev FROM decision_answer_deliveries
                 WHERE judgment_id = ?1 AND delivered_at IS NULL",
                [&judgment.0],
                |row| row.get(0),
            )
            .optional()?;
        let Some(rev) = rev else {
            return Ok(false);
        };
        // 利用者の答えを運ぶので、利用者の発言として並べる（#773）。受付の ID は判断IDと閉鎖 rev で決まる。印と同じトランザクションなので、途中で落ちても
        // 「受付なしで印だけ」「印なしで受付だけ」にはならない。
        tx.execute(
            "INSERT INTO send_queue(id, target_kind, target, text, queued_at, origin)
             VALUES (?1, 'coordinator', ?2, ?3, ?4, 'user')
             ON CONFLICT(id) DO NOTHING",
            params![
                format!("dq-{}-{rev}", judgment.0),
                coordinator.0,
                text,
                at.unix_secs()
            ],
        )?;
        tx.execute(
            "UPDATE decision_answer_deliveries SET delivered_at = ?2
             WHERE judgment_id = ?1 AND delivered_at IS NULL",
            params![judgment.0, at.unix_secs()],
        )?;
        tx.commit()?;
        Ok(true)
    }

    fn mark_answer_delivered(
        &mut self,
        judgment: &AttentionId,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        if !schema_ready(&self.connection)? {
            return Ok(());
        }
        self.connection.execute(
            "UPDATE decision_answer_deliveries SET delivered_at = ?2
             WHERE judgment_id = ?1 AND delivered_at IS NULL",
            params![judgment.0, at.unix_secs()],
        )?;
        Ok(())
    }

    fn decision_pack_matches(&self, judgment: &AttentionId, rev: i64) -> Result<bool, StoreError> {
        Ok(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM decision_explanation_packs
                           WHERE judgment_id = ?1 AND closure_rev = ?2)",
            params![judgment.0, rev],
            |row| row.get(0),
        )?)
    }

    fn append_decision_correction(
        &mut self,
        correction: &DecisionCorrection,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let hash: Option<String> = tx
            .query_row(
                "SELECT content_hash FROM decision_explanation_packs WHERE pack_id = ?1",
                [&correction.pack_id],
                |row| row.get(0),
            )
            .optional()?;
        match hash {
            None => return Err(StoreError::NotFound),
            Some(hash) if hash != correction.original_hash => {
                return conflict("訂正の元ハッシュがパックと合わない");
            }
            Some(_) => {}
        }
        tx.execute(
            "INSERT INTO decision_explanation_corrections
                 (correction_id, pack_id, original_hash, corrected_at, corrected_by, reason, body)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                correction.correction_id,
                correction.pack_id,
                correction.original_hash,
                at.unix_secs(),
                correction.corrected_by,
                correction.reason,
                correction.content
            ],
        )?;
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bare_store() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE attention (id TEXT PRIMARY KEY, status TEXT NOT NULL, resolution_rev INTEGER);
             CREATE TABLE attention_resolutions (rev INTEGER PRIMARY KEY, status TEXT NOT NULL);
             CREATE TABLE decision_explanation_scopes (
                 project TEXT NOT NULL, scope TEXT NOT NULL, enabled INTEGER NOT NULL,
                 revision INTEGER NOT NULL, generation INTEGER NOT NULL, updated_at INTEGER NOT NULL,
                 PRIMARY KEY (project, scope));
             CREATE TABLE decision_scope_enrollments (
                 judgment_id TEXT PRIMARY KEY, project TEXT NOT NULL, scope TEXT NOT NULL,
                 generation INTEGER NOT NULL, issuer TEXT NOT NULL, open_rev INTEGER NOT NULL,
                 created_at INTEGER NOT NULL);
             INSERT INTO decision_explanation_scopes VALUES ('p', 'ordinary_answer_attention', 1, 1, 1, 0);",
        )
        .unwrap();
        c
    }

    fn enroll(c: &Connection, id: &str, open: bool, rev: i64) {
        c.execute(
            "INSERT INTO attention(id, status, resolution_rev) VALUES (?1, 'open', ?2)",
            params![id, (!open).then_some(rev)],
        )
        .unwrap();
        if !open {
            c.execute(
                "INSERT INTO attention_resolutions(rev, status) VALUES (?1, 'answered')",
                [rev],
            )
            .unwrap();
        }
        c.execute(
            "INSERT INTO decision_scope_enrollments VALUES (?1, 'p', 'ordinary_answer_attention', 1, 'dot_ask', ?2, 0)",
            params![id, rev],
        )
        .unwrap();
    }

    /// 閉じた登録がどれだけ多くても、書き込みの前に集めるのは未解決の分だけになる。
    #[test]
    fn only_the_unresolved_enrollments_are_collected_however_many_are_closed() {
        let c = bare_store();
        for n in 0..200 {
            enroll(&c, &format!("closed-{n}"), false, n + 1);
        }
        enroll(&c, "open-1", true, 1000);
        enroll(&c, "open-2", true, 1001);
        let ids = open_strict_ids(&c).unwrap();
        let mut ids: Vec<_> = ids.into_iter().collect();
        ids.sort();
        assert_eq!(ids, ["open-1", "open-2"]);
    }
}
