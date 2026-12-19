//! 注意予算と生成側の背圧（#272）の、生成経路への接続。設計 v2.7 §2.1・§2.3・§3・§5.1。
//!
//! - **新規自動 Track の入場**（[`Service::admit_new_work_locked`]）：接続した producer は、Dot への Todo の
//!   Track の知らせ（`todo_notice`）。企画が enforce のときだけ、通す1件ごとに生成予約（要求 ID = Track の ID）を
//!   原子的に積む。`admission_count = open_count + reserved_count` が段の発火値に届けば、残りは保留する。
//!   observe では予約も保留も作らず、警告（`decide` の `Warn`）だけ。予約は、着手（Todo で待つ Track でなく
//!   なった）・期限を過ぎても着手が確かめられない予約は
//!   結果不明として隔離し（枠は消費し続け、期限だけでは再発行しない）、着手の確認で解放する。
//! - **緊急割込み**（[`Service::present_emergency`]）：不可逆、かつ検証済みの将来の期限まで2時間以内、かつ具体的な
//!   作業に結びつく判断だけを、背圧の入場を通さずに提示する。重複は証跡の一意キー（企画・対象・判断種・前提版）
//!   で抑える。自己申告（エージェントの提案）だけでは確定しない。
//!
//! 未接続の生成経路（調査・探索、Track の自動開始、同時稼働数の上限）は `not_supported` のまま。

use std::collections::HashSet;

use deck_api::{
    AttentionId, AttentionItem, AttentionKind, AttentionStatus, GeneratorKind, Mode,
    PressureErrorCode, PressureFailure, PressureReason, ProjectId, ReasonCode, ReasonEffect,
    ReasonScope, ReleaseAction, ReleaseCondition, ReleaseKind, RiskTier, Stage, TimeoutDefault,
    Timestamp, WorkRef,
};
use deck_store::{
    DeckStore, EmergencyEvidence, EmergencyState, EmergencyWrite, PressureAudit, Reservation,
    ReservationState, ReserveOutcome, StoredState,
};
use sha2::{Digest, Sha256};

use super::pressure_access::Principal;
use super::pressure_policy::{
    Admission, AdmissionBasis, AdmissionEffect, PriorityState, decide, highest, next_since,
};
use super::{Service, lock};

/// 生成予約の producer 名（Dot への Todo の Track の知らせ）。
pub(super) const TODO_PRODUCER: &str = "todo_notice";
/// 緊急割込みの窓（期限までの残り）。判定の規約であり、注意の自動制御閾値ではない（設計 §3）。
pub const EMERGENCY_WINDOW_SECS: i64 = 2 * 60 * 60;

/// 新規自動 Track の入場の要求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NewWorkRequest {
    /// 要求 ID（Track の ID）。同じ要求は枠を二重に消費しない。
    pub request_id: String,
    /// サービスが確定した優先度（欠損は `Unknown`。P3／P4 に変換しない）。
    pub priority: PriorityState,
    /// 予約の期限（知らせの再送間隔まで）。
    pub ttl_secs: i64,
}

impl Service {
    /// 新規自動 Track の入場。`runtime` のロックを持ったまま呼ぶ。`closed` は [`Service::pressure_closed`]。
    ///
    /// 保存に失敗したら（予約を確定できないので）`Err`。呼ぶ側は新しい任意生成を確定しない。
    pub(super) fn admit_new_work_locked(
        &self,
        state: &StoredState,
        closed: &[AttentionItem],
        project: &ProjectId,
        request: &NewWorkRequest,
        now: Timestamp,
    ) -> Result<Admission, PressureFailure> {
        let (record, active) = {
            let inner = lock(&self.inner);
            let record = inner
                .store
                .pressure_record(project)
                .map_err(super::pressure::store)?
                .unwrap_or_default();
            let active = inner
                .store
                .active_reservations(project, now)
                .map_err(super::pressure::store)?;
            (record, active)
        };
        let enforce = record.mode == Mode::Enforce;
        // 既に予約がある要求（再通知など）は、自分の枠が段を押し上げても保留しない。
        if enforce
            && let Some(mine) = active
                .iter()
                .find(|r| r.request_id == request.request_id && r.producer == TODO_PRODUCER)
        {
            // 結果不明の予約（期限を過ぎても着手を確かめられない）は、期限だけでは再発行しない。
            return Ok(if mine.state == ReservationState::Quarantined {
                Admission {
                    effect: AdmissionEffect::Held,
                    bases: vec![AdmissionBasis::Stage(Stage::L3)],
                }
            } else {
                Admission {
                    effect: AdmissionEffect::Allow,
                    bases: Vec::new(),
                }
            });
        }
        let reserved = u64::try_from(active.len()).unwrap_or(u64::MAX);
        let measured = self.measure_pressure(state, closed, project, now, reserved);
        let hold_limit = super::pressure::effective_hold_limit(state, project);
        let since = next_since(&record, hold_limit, measured.admission, now);
        let latched = highest(&since);
        let would = measured.admission.map(|_| latched);
        let admission = decide(
            record.mode,
            if enforce { latched } else { Stage::L0 },
            would,
            would.is_none(),
            GeneratorKind::LowPriority,
            request.priority,
        );
        // 保留でなければ、enforce のときだけ枠を積む。observe は予約も保留も作らない（設計 §2.1）。
        if !enforce || admission.effect != AdmissionEffect::Allow {
            return Ok(admission);
        }
        // 予約の上限：L3 の発火値（実効旧上限）から、今の未解決を引いた残り。
        let max_active = u64::from(hold_limit).saturating_sub(measured.open.unwrap_or(0));
        let reservation = Reservation {
            project: project.clone(),
            request_id: request.request_id.clone(),
            producer: TODO_PRODUCER.into(),
            kind: "low_priority".into(),
            state: ReservationState::Reserved,
            reserved_at: now,
            expires_at: Timestamp::from_unix_secs(now.unix_secs() + request.ttl_secs)
                .unwrap_or(now),
        };
        let outcome = lock(&self.inner)
            .store
            .reserve_admission(reservation, max_active, now)
            .map_err(super::pressure::store)?;
        Ok(match outcome {
            ReserveOutcome::Reserved | ReserveOutcome::Existing => admission,
            // 同じ瞬間に枠が埋まった、または結果不明の隔離中。保留する。
            ReserveOutcome::Full | ReserveOutcome::Quarantined => Admission {
                effect: AdmissionEffect::Held,
                bases: vec![AdmissionBasis::Stage(Stage::L3)],
            },
        })
    }

    /// 企画が enforce か（読めなければ false。入場の判定そのものは別に失敗として扱う）。
    pub(super) fn pressure_enforced(&self, project: &ProjectId) -> bool {
        lock(&self.inner)
            .store
            .pressure_record(project)
            .ok()
            .flatten()
            .is_some_and(|record| record.mode == Mode::Enforce)
    }

    /// 入場の判定に使う、閉じた判断待ち（日次の解決数の入力）。
    pub(super) fn pressure_closed(&self) -> Result<Vec<AttentionItem>, PressureFailure> {
        lock(&self.inner)
            .store
            .closed_attention_by_policy(false, super::attention_stats::STATS_CLOSED_LIMIT)
            .map_err(super::pressure::store)
    }

    /// 期限切れと、着手済み（`waiting` にない Track）の生成予約を解放し、終わった緊急の証跡を閉じる。
    pub(super) fn release_stale_admissions(
        &self,
        state: &StoredState,
        project: &ProjectId,
        now: Timestamp,
        waiting: &HashSet<String>,
    ) -> Result<(), PressureFailure> {
        let mut inner = lock(&self.inner);
        let store = super::pressure::store;
        let started: Vec<String> = inner
            .store
            .active_reservations(project, now)
            .map_err(store)?
            .into_iter()
            .filter(|r| r.producer == TODO_PRODUCER && !waiting.contains(&r.request_id))
            .map(|r| r.request_id)
            .collect();
        if !started.is_empty() {
            inner
                .store
                .release_reservations(project, &started, "no_longer_waiting", now)
                .map_err(store)?;
        }
        // 期限を過ぎても着手を確かめられない予約は、結果不明として隔離する（解放も再発行もしない）。
        inner
            .store
            .expire_reservations(project, now)
            .map_err(store)?;
        for evidence in inner.store.emergency_evidence(project).map_err(store)? {
            let open = state
                .open_attention
                .iter()
                .any(|a| a.id == evidence.attention && a.status == AttentionStatus::Open);
            if evidence.state == EmergencyState::Presented && (!open || evidence.deadline <= now) {
                inner
                    .store
                    .close_emergency(&evidence.attention)
                    .map_err(store)?;
            }
        }
        Ok(())
    }
}

/// 緊急の申告の出所。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmergencySource {
    /// 認可された企画の人（期限と帰結を提出できる）。
    AuthorizedHuman,
    /// 登録済みの上流（検証された出所・期限を付けて提出できる）。
    RegisteredUpstream,
    /// エージェントの候補の提案。自己申告だけでは確定しない。
    AgentProposal,
}

impl EmergencySource {
    fn verified(self) -> bool {
        !matches!(self, EmergencySource::AgentProposal)
    }

    fn text(self) -> &'static str {
        match self {
            EmergencySource::AuthorizedHuman => "human",
            EmergencySource::RegisteredUpstream => "upstream",
            EmergencySource::AgentProposal => "agent",
        }
    }
}

/// 緊急割込みの候補（生成前に、提示したい判断）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmergencyCandidate {
    /// 結びつく具体的な作業。
    pub work: WorkRef,
    /// 判断の種別（重複抑止の鍵）。
    pub decision_kind: String,
    /// 前提版（重複抑止の鍵）。
    pub premise: Option<String>,
    pub ask: String,
    pub options: Vec<String>,
    /// 不可逆かどうか（既存のリスクの段階）。`Irreversible` だけが対象。
    pub risk: RiskTier,
    /// 検証済みの期限。
    pub deadline: Option<Timestamp>,
    pub source: EmergencySource,
}

/// 緊急ではない理由（割り込まない。通常の入場に任せる）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotEmergency {
    /// 不可逆ではない。
    Reversible,
    /// 期限がない（時刻不明・応答既定の24時間などは期限として数えない）。
    NoDeadline,
    /// 期限を過ぎている（既存の期限処理に任せる）。
    DeadlinePassed,
    /// 期限まで2時間より先。
    DeadlineTooFar,
}

/// 緊急割込みの結果。
#[derive(Debug, Clone, PartialEq)]
pub enum EmergencyOutcome {
    /// 判断を提示した（背圧の入場は通していない）。
    Presented {
        attention: AttentionId,
        reason: PressureReason,
    },
    /// 同じ（企画・対象・判断種・前提版）が提示済み。既存の判断を優先する。
    Duplicate {
        attention: AttentionId,
    },
    /// 同じ件が提示済みで、期限だけが違う。期限を判断の表示・優先順・失効・証跡へ一様に反映する更新経路は
    /// まだないので、何も変えない（成功ではない）。記録済みの期限のまま、既存の判断が続く。
    DeadlineChangeUnsupported {
        attention: AttentionId,
        recorded_deadline: Timestamp,
    },
    /// 条件は満たすが、出所が検証できない（エージェントの自己申告）。割り込まない。
    NotVerified {
        reason: PressureReason,
    },
    NotEmergency(NotEmergency),
}

fn unverified_reason() -> PressureReason {
    PressureReason {
        reason_code: ReasonCode::EmergencyNotVerified,
        scope: ReasonScope::NewPolicy,
        effect: ReasonEffect::Warn,
        stage: None,
        metric: None,
        observed: None,
        threshold: None,
        since: None,
        release: ReleaseCondition {
            kind: ReleaseKind::Recovery,
            metric: None,
            threshold: None,
            action: Some(ReleaseAction::EmergencyReverify),
            expires_at: None,
            text: "認可された人か登録済みの上流が期限と帰結を提出すれば再検証する".into(),
        },
    }
}

fn bypass_reason(since: Timestamp, deadline: Timestamp) -> PressureReason {
    PressureReason {
        reason_code: ReasonCode::EmergencyBypass,
        scope: ReasonScope::NewPolicy,
        effect: ReasonEffect::Bypass,
        stage: None,
        metric: None,
        observed: None,
        threshold: None,
        since: Some(since),
        release: ReleaseCondition {
            kind: ReleaseKind::Expiry,
            metric: None,
            threshold: None,
            action: Some(ReleaseAction::EmergencyEnd),
            expires_at: Some(deadline),
            text: "判断が解決・失効するか、検証済みの期限に達すると終わる".into(),
        },
    }
}

/// 緊急割込みの判断の ID。企画・対象・判断種・前提版から決める（同じ件は同じ ID）。
fn emergency_id(project: &ProjectId, candidate: &EmergencyCandidate) -> AttentionId {
    let key = format!(
        "{}\u{1f}{}/{}#{}\u{1f}{}\u{1f}{}",
        project.0,
        candidate.work.repo.owner,
        candidate.work.repo.name,
        candidate.work.issue.0,
        candidate.decision_kind,
        candidate.premise.as_deref().unwrap_or("")
    );
    let digest = Sha256::digest(key.as_bytes());
    let id: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    AttentionId(format!("emergency:{}:{id}", project.0))
}

fn target_of(work: &WorkRef) -> String {
    format!("{}/{}#{}", work.repo.owner, work.repo.name, work.issue.0)
}

/// 有効な緊急割込み（提示済みで、判断が開いていて、期限前）の理由。
pub(super) fn emergency_reasons(
    store: &dyn DeckStore,
    state: &StoredState,
    project: &ProjectId,
    now: Timestamp,
) -> Result<Vec<PressureReason>, PressureFailure> {
    let evidence = store
        .emergency_evidence(project)
        .map_err(super::pressure::store)?;
    Ok(evidence
        .into_iter()
        .filter(|e| e.state == EmergencyState::Presented && e.deadline > now)
        .filter(|e| {
            state
                .open_attention
                .iter()
                .any(|a| a.id == e.attention && a.status == AttentionStatus::Open)
        })
        .map(|e| bypass_reason(e.verified_at, e.deadline))
        .collect())
}

impl Service {
    /// 緊急割込み：不可逆、検証済みの将来の期限まで2時間以内、具体的な作業に結びつく、の全部を満たす
    /// 判断だけを、背圧の入場を通さずに提示する。生成の前に呼ぶ。条件を満たさなければ割り込まず
    /// （[`EmergencyOutcome::NotEmergency`]・[`EmergencyOutcome::NotVerified`]）、呼ぶ側は通常の入場に進む。
    ///
    /// 同じ（企画・対象・判断種・前提版）は1件にまとめる。期限だけが変わった再申告は、更新経路がないので
    /// 何も変えず [`EmergencyOutcome::DeadlineChangeUnsupported`] を返す。
    /// 承認・実行・予算・レビューは省略しない（この関数は判断の提示だけ）。
    pub fn present_emergency(
        &self,
        principal: &Principal,
        project: &ProjectId,
        candidate: EmergencyCandidate,
    ) -> Result<EmergencyOutcome, PressureFailure> {
        if candidate.source.verified() {
            principal.require_manage(project)?;
        } else {
            principal.require_view(project)?;
        }
        let _writes = lock(&self.runtime);
        let state = lock(&self.inner)
            .store
            .state()
            .map_err(super::pressure::store)?;
        if !state.projects.iter().any(|p| &p.id == project) {
            return Err(PressureFailure::new(
                PressureErrorCode::ProjectNotFound,
                format!("企画 {} は見つからない", project.0),
            ));
        }
        if &candidate.work.project != project {
            return Err(PressureFailure::new(
                PressureErrorCode::InvalidRequest,
                "緊急の対象の作業が、この企画のものではない",
            ));
        }
        let now = self.clock.now();
        if candidate.risk != RiskTier::Irreversible {
            return Ok(EmergencyOutcome::NotEmergency(NotEmergency::Reversible));
        }
        let Some(deadline) = candidate.deadline else {
            return Ok(EmergencyOutcome::NotEmergency(NotEmergency::NoDeadline));
        };
        if deadline <= now {
            return Ok(EmergencyOutcome::NotEmergency(NotEmergency::DeadlinePassed));
        }
        if now.secs_until(deadline) > EMERGENCY_WINDOW_SECS {
            return Ok(EmergencyOutcome::NotEmergency(NotEmergency::DeadlineTooFar));
        }
        let generation = lock(&self.inner)
            .store
            .pressure_record(project)
            .map_err(super::pressure::store)?
            .unwrap_or_default()
            .generation;
        let audit = |operation: &str, detail: String| PressureAudit {
            at: now,
            project: project.clone(),
            operation: operation.into(),
            principal: principal.id().into(),
            generation,
            detail,
        };
        let id = emergency_id(project, &candidate);
        if !candidate.source.verified() {
            // 自己申告だけでは確定しない。証跡は作らず、否認だけを監査に残す。
            lock(&self.inner)
                .store
                .append_pressure_audit(vec![audit(
                    "emergency_not_verified",
                    format!("target={} source=agent", target_of(&candidate.work)),
                )])
                .map_err(super::pressure::store)?;
            return Ok(EmergencyOutcome::NotVerified {
                reason: unverified_reason(),
            });
        }

        let evidence = EmergencyEvidence {
            project: project.clone(),
            target: target_of(&candidate.work),
            decision_kind: candidate.decision_kind.clone(),
            premise: candidate.premise.clone().unwrap_or_default(),
            attention: id.clone(),
            source: candidate.source.text().into(),
            deadline,
            verified_at: now,
            state: EmergencyState::Presented,
        };
        // 重複の抑止：同じ件が提示済みなら、判断は作らない。期限を更新する経路（判断の表示・優先順・失効・
        // 証跡を一様に変える書き込み）は、まだない。だから期限が違っても証跡だけを更新せず、成功とも扱わない。
        let existing = lock(&self.inner)
            .store
            .emergency_evidence(project)
            .map_err(super::pressure::store)?
            .into_iter()
            .find(|e| {
                e.state == EmergencyState::Presented
                    && e.target == evidence.target
                    && e.decision_kind == evidence.decision_kind
                    && e.premise == evidence.premise
            });
        let detail = format!(
            "target={} kind={} source={} deadline={}",
            evidence.target,
            evidence.decision_kind,
            evidence.source,
            deadline.unix_secs()
        );
        if let Some(old) = existing {
            let changed = old.deadline != deadline;
            lock(&self.inner)
                .store
                .append_pressure_audit(vec![audit(
                    if changed {
                        "emergency_deadline_change_unsupported"
                    } else {
                        "emergency_duplicate"
                    },
                    detail,
                )])
                .map_err(super::pressure::store)?;
            return Ok(if changed {
                EmergencyOutcome::DeadlineChangeUnsupported {
                    attention: old.attention,
                    recorded_deadline: old.deadline,
                }
            } else {
                EmergencyOutcome::Duplicate {
                    attention: old.attention,
                }
            });
        }
        // 判断・根拠（証跡）・重複キー・監査を、1つの取引で固定する。どれかが失敗すれば何も残らない。
        let item = emergency_item(&candidate, &id, deadline, now);
        let write = EmergencyWrite {
            evidence,
            audit: vec![audit("emergency_accepted", detail)],
        };
        let mut inner = lock(&self.inner);
        let events = vec![deck_api::DeckEvent::AttentionOpened(item)];
        match self.record_emergency(&mut inner, now, events, write) {
            Ok(()) => Ok(EmergencyOutcome::Presented {
                attention: id,
                reason: bypass_reason(now, deadline),
            }),
            // 同時に同じ件が先に提示された。既存を優先する。
            Err(deck_store::StoreError::Conflict(_)) => {
                Ok(EmergencyOutcome::Duplicate { attention: id })
            }
            Err(error) => Err(super::pressure::store(error)),
        }
    }
}

fn emergency_item(
    candidate: &EmergencyCandidate,
    id: &AttentionId,
    deadline: Timestamp,
    now: Timestamp,
) -> AttentionItem {
    AttentionItem {
        id: id.clone(),
        kind: AttentionKind::Decision,
        status: AttentionStatus::Open,
        ask: candidate.ask.clone(),
        options: candidate.options.clone(),
        multi_select: false,
        recommended: None,
        work: Some(candidate.work.clone()),
        session: None,
        permission: None,
        answer: None,
        created_at: now,
        resolved_at: None,
        deadline: Some(deadline),
        // 期限を過ぎたら既存の期限処理に渡す。勝手に進めない。
        on_timeout: TimeoutDefault::Hold,
        premise: candidate.premise.clone(),
        replaces: None,
        resolution: None,
        risk: Some(RiskTier::Irreversible),
        by_policy: None,
        reversal: None,
        display: None,
    }
}
