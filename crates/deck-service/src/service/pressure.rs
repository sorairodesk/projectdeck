//! 注意予算と生成側の背圧（#272、設計 v2.7）の service。
//!
//! - 実測の未解決（`open_count`）・予約・日次から段階を決める。合成の点数は持たず、保存もしない。
//! - 新規制御の既定は observe。`enforce` は企画ごとに利用者が選び、現在の実効旧上限を確認したときだけ。
//! - 設定の変更は `PUT`（`set_pressure_policy`）。旧 `POST /v2/attention-limits`（`set_attention_limit`）は旧欄だけを
//!   書き、実効旧上限が変わったときだけ新ポリシーに互換処理（observe へ戻す・L3 再確認待ち・無効印）を掛ける。
//!   どちらも同じストアの1つのトランザクションで、設定・世代・応答の控え・監査を確定する。
//! - 主体：このサービスの認証は API トークン1つで、企画・利用者ごとの権限は持たない。冪等の検索キーには主体を
//!   入れるが、主体は [`PRINCIPAL`] の1つだけ。権限失効による 403 は、権限の仕組みが入るまで起きない。
//! - 生成の予約（`reserved_count`）と緊急割込みは、原子的に接続できる producer が確認できていない（設計 §5.1・
//!   §5.2 の未確認）ので、この版では接続しない。予約は常に0枠（予約の仕組み自体がない）、初回生成の件数と同時
//!   稼働数は欠測として返す。入場の判定は [`Service::pressure_admission`] で試せる。

use std::collections::BTreeMap;

use deck_api::{
    AttentionItem, AttentionLimits, AttentionPressurePolicySnapshot, AttentionPressureResponse,
    CompareOp, DEFAULT_ATTENTION_HOLD_LIMIT, GeneratorEffect, GeneratorKind, GeneratorStatus,
    LegacyHoldStatus, MetricDataIssue, MetricName, MetricQuality, MetricReading, MetricThreshold,
    MetricUnit, Mode, PressureErrorCode, PressureFailure, PressureMetrics, PressurePolicy,
    PressureReason, PressureRecord, ProjectAttentionLimit, ProjectId, ReasonCode, ReasonEffect,
    ReasonScope, ReleaseAction, ReleaseCondition, ReleaseKind, ResearchEffect, ResearchStatus,
    SetAttentionLimitRequest, SetPressurePolicyRequest, SettingsRoute, Stage, StagePolicy,
    Timestamp,
};
use deck_store::{
    PressureAudit, PressureCommit, SettingsIdempotency, StoreError, StoredSettingsResponse,
    StoredState,
};
use sha2::{Digest, Sha256};

use super::attention_stats::{STATS_CLOSED_LIMIT, budget, day_start};
use super::pressure_policy::{
    Admission, PriorityState, apply_legacy_change, apply_put, decide, highest, next_since,
    valid_stages,
};
use super::todo_notice::{self, open_attention_items_by_project};
use super::{Service, lock};
use crate::activity::attention_of_project;
use crate::coordinator::coordinator_id;

/// 認証済みの主体。API トークン1つで、利用者・企画ごとの権限は持たない。
pub(crate) const PRINCIPAL: &str = "deck-api";
/// 新 PUT の route（冪等の検索キーと監査に使う）。
pub(crate) const POLICY_ROUTE: &str = "PUT /v2/attention-pressure/{project}/policy";
/// 旧 POST の route。
pub(crate) const LEGACY_ROUTE: &str = "POST /v2/attention-limits";

/// 設定 API の成功した応答（再送ではそのまま返す）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PressureReply {
    pub status: u16,
    /// 再送でも返すヘッダー（`etag`）。
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

impl PressureReply {
    fn from_stored(saved: StoredSettingsResponse) -> Self {
        Self {
            status: saved.status,
            headers: serde_json::from_str(&saved.headers).unwrap_or_default(),
            body: saved.body,
        }
    }
}

fn fail(code: PressureErrorCode, message: impl Into<String>) -> PressureFailure {
    PressureFailure::new(code, message)
}

fn unavailable(error: impl std::fmt::Display) -> PressureFailure {
    fail(
        PressureErrorCode::PressureStoreUnavailable,
        format!("注意予算の保存先を読み書きできない: {error}"),
    )
}

fn store(error: StoreError) -> PressureFailure {
    unavailable(error)
}

/// 強い `ETag`。企画の識別と設定世代に束縛する（計測 GET には流用しない）。
pub(crate) fn etag(project: &ProjectId, generation: u64) -> String {
    let digest = Sha256::digest(project.0.as_bytes());
    let id: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("\"pp-{id}-g{generation}\"")
}

/// `If-Match` が今の `ETag` と一致するか（強い比較。`*` は存在する企画なら一致）。
fn if_match_holds(header: &str, current: &str) -> bool {
    header
        .split(',')
        .map(str::trim)
        .any(|tag| tag == "*" || tag == current)
}

/// 企画の実効旧上限（旧設定の行があれば `max(1, hold_limit)`、なければ既定 10）。既存ゲートと同じ正規化。
fn effective_hold_limit(state: &StoredState, project: &ProjectId) -> u32 {
    u32::try_from(todo_notice::hold_limit(state, project)).unwrap_or(u32::MAX)
}

fn legacy_row(state: &StoredState, project: &ProjectId) -> Option<(u32, Option<u32>)> {
    state
        .attention_limits
        .iter()
        .find(|limit| &limit.project == project)
        .map(|limit| (limit.hold_limit, limit.daily_target))
}

fn daily_target_of(state: &StoredState, project: &ProjectId) -> Option<u32> {
    legacy_row(state, project).and_then(|(_, daily)| daily)
}

fn threshold(op: CompareOp, value: u32) -> MetricThreshold {
    MetricThreshold {
        op,
        value: u64::from(value),
    }
}

fn release(
    kind: ReleaseKind,
    action: Option<ReleaseAction>,
    text: impl Into<String>,
) -> ReleaseCondition {
    ReleaseCondition {
        kind,
        metric: None,
        threshold: None,
        action,
        expires_at: None,
        text: text.into(),
    }
}

/// 照会時点の実測。
struct Measured {
    metrics: PressureMetrics,
    open: Option<u64>,
    resolved: Option<u64>,
    admission: Option<u64>,
}

impl Service {
    /// 企画の実測。既存の開始ゲートと同じ企画帰属・除外規則で未解決を数え、日次は #764 のサービスの PC の
    /// 固定オフセットの日で数える。旧日分の埋め戻しも、欠測の0扱いもしない。
    fn measure_pressure(
        &self,
        state: &StoredState,
        closed: &[AttentionItem],
        project: &ProjectId,
        now: Timestamp,
    ) -> Measured {
        let offset = lock(&self.attention_digest).offset(now);
        let today = day_start(now, offset);
        let end = Timestamp::from_unix_secs(today.unix_secs() + 86_400).unwrap_or(now);
        let complete = |value: u64, unit| MetricReading::complete(value, unit, now);

        let open_items = open_attention_items_by_project(state)
            .remove(project)
            .unwrap_or_default();
        let open = u64::try_from(open_items.len()).unwrap_or(u64::MAX);
        let open_count = complete(open, MetricUnit::Count);
        // 予約の仕組み自体がまだないので、予約された枠は常にない。
        let reserved_count = complete(0, MetricUnit::Count);
        let admission = open;
        let oldest = open_items.iter().map(|item| item.created_at).min();
        let oldest_open_age_s = match oldest {
            None => MetricReading {
                value: None,
                ..complete(0, MetricUnit::Seconds)
            },
            Some(_) if open_items.iter().any(|item| item.created_at > now) => MetricReading {
                data_issue: Some(MetricDataIssue::FutureCreatedAt),
                ..MetricReading::unavailable(MetricUnit::Seconds)
            },
            Some(at) => complete(
                u64::try_from(at.secs_until(now).max(0)).unwrap_or(0),
                MetricUnit::Seconds,
            ),
        };

        let of_project = |item: &AttentionItem| {
            attention_of_project(item, &state.bindings, &state.tracks, project)
                || super::dot_questions::asker(&item.id).as_ref() == Some(&coordinator_id(project))
        };
        // 将来時刻・窓外（日の終わり以降）の解決は数えない。
        let items: Vec<AttentionItem> = state
            .open_attention
            .iter()
            .chain(closed.iter())
            .filter(|item| of_project(item))
            .filter(|item| item.resolved_at.is_none_or(|at| at < end))
            .cloned()
            .collect();
        let answered = u64::from(budget(&items, now, today).answered_today);
        let partial = u32::try_from(closed.len()).unwrap_or(u32::MAX) >= STATS_CLOSED_LIMIT;
        let resolved_by_user_today = MetricReading {
            quality: if partial {
                MetricQuality::Partial
            } else {
                MetricQuality::Complete
            },
            coverage_start: Some(today),
            coverage_end: Some(end),
            ..complete(answered, MetricUnit::Count)
        };

        Measured {
            metrics: PressureMetrics {
                open_count,
                reserved_count,
                admission_count: complete(admission, MetricUnit::Count),
                oldest_open_age_s,
                // 全 producer の初回生成事実を取る接続点が未確認なので、推定せず欠測にする。
                generated_today: MetricReading::unavailable(MetricUnit::Count),
                resolved_by_user_today,
                active_auto_generations: MetricReading::unavailable(MetricUnit::Count),
                day_start: today,
                day_end: end,
                offset_secs: offset,
            },
            open: Some(open),
            resolved: Some(answered),
            admission: Some(admission),
        }
    }

    fn read_pressure_state(&self) -> Result<(StoredState, Vec<AttentionItem>), PressureFailure> {
        let inner = lock(&self.inner);
        let state = inner.store.state().map_err(store)?;
        let closed = inner
            .store
            .closed_attention_by_policy(false, STATS_CLOSED_LIMIT)
            .map_err(store)?;
        Ok((state, closed))
    }

    fn policy_dto(
        record: &PressureRecord,
        hold_limit: u32,
        daily_target: Option<u32>,
    ) -> PressurePolicy {
        let stage = |config: Option<deck_api::StageConfig>| {
            config.map(|c| StagePolicy {
                trigger: c.trigger,
                release_below_or_at: c.release,
                release_source: c.source,
            })
        };
        PressurePolicy {
            mode: record.mode,
            l1: stage(record.l1),
            l2: stage(record.l2),
            l3: StagePolicy {
                trigger: hold_limit,
                release_below_or_at: record.l3_release,
                release_source: record.l3_source,
            },
            effective_hold_limit: hold_limit,
            daily_target,
            max_concurrent_auto_generations: record.max_concurrent_auto_generations,
        }
    }

    /// 応答を組み立てる。`record.since` は呼ぶ側が決めた段の入った時刻（保存の有無は問わない）。
    fn pressure_response(
        project: &ProjectId,
        record: &PressureRecord,
        state: &StoredState,
        measured: &Measured,
        now: Timestamp,
    ) -> AttentionPressureResponse {
        let hold_limit = effective_hold_limit(state, project);
        let daily_target = daily_target_of(state, project);
        let enforce = record.mode == Mode::Enforce;
        let stages = valid_stages(record, hold_limit);
        let would = measured.admission.map(|_| highest(&record.since));
        let latched = highest(&record.since);
        let active = if enforce { latched } else { Stage::L0 };

        let mut reasons = Vec::new();
        for (index, stage) in [Stage::L1, Stage::L2, Stage::L3].into_iter().enumerate() {
            let (Some((trigger, release)), Some(since)) = (stages[index], record.since[index])
            else {
                continue;
            };
            reasons.push(PressureReason {
                reason_code: ReasonCode::QueuePressure,
                scope: ReasonScope::NewPolicy,
                effect: if enforce {
                    ReasonEffect::Hold
                } else {
                    ReasonEffect::Warn
                },
                stage: Some(stage),
                metric: Some(MetricName::AdmissionCount),
                observed: measured.admission,
                threshold: Some(threshold(CompareOp::Gte, trigger)),
                since: Some(since),
                release: ReleaseCondition {
                    kind: ReleaseKind::Metric,
                    metric: Some(MetricName::AdmissionCount),
                    threshold: Some(threshold(CompareOp::Lte, release)),
                    action: None,
                    expires_at: None,
                    text: format!("判断待ち＋予約が {release} 件以下になれば再判定"),
                },
            });
        }

        let legacy_active = measured.open.map(|open| open >= u64::from(hold_limit));
        let legacy_reasons: Vec<PressureReason> = if legacy_active == Some(true) {
            vec![PressureReason {
                reason_code: ReasonCode::LegacyStartHold,
                scope: ReasonScope::Legacy,
                effect: ReasonEffect::Hold,
                stage: None,
                metric: Some(MetricName::OpenCount),
                observed: measured.open,
                threshold: Some(threshold(CompareOp::Gte, hold_limit)),
                since: None,
                release: ReleaseCondition {
                    kind: ReleaseKind::Metric,
                    metric: Some(MetricName::OpenCount),
                    threshold: Some(threshold(CompareOp::Lt, hold_limit)),
                    action: None,
                    expires_at: None,
                    text: format!("開いている判断待ちが {hold_limit} 件を下回れば戻る"),
                },
            }]
        } else {
            Vec::new()
        };
        reasons.extend(legacy_reasons.iter().cloned());

        if let (Some(target), Some(resolved)) = (daily_target, measured.resolved)
            && resolved >= u64::from(target)
        {
            reasons.push(PressureReason {
                reason_code: ReasonCode::DailyGuideReached,
                scope: ReasonScope::NewPolicy,
                effect: ReasonEffect::Warn,
                stage: None,
                metric: Some(MetricName::ResolvedByUserToday),
                observed: Some(resolved),
                threshold: Some(threshold(CompareOp::Gte, target)),
                since: None,
                release: release(
                    ReleaseKind::Config,
                    Some(ReleaseAction::DailyResetOrEdit),
                    "日が替わるか、1日の目安を変えると解除される",
                ),
            });
        }
        if record.needs_hold_limit_confirmation {
            reasons.push(PressureReason {
                reason_code: ReasonCode::HoldLimitChangedReconfirm,
                scope: ReasonScope::NewPolicy,
                effect: ReasonEffect::Warn,
                stage: None,
                metric: None,
                observed: None,
                threshold: None,
                since: None,
                release: release(
                    ReleaseKind::Config,
                    Some(ReleaseAction::ReconfirmPolicy),
                    "現在の実効旧上限と L3 の解除値を明示して再確認する",
                ),
            });
        }
        if measured.metrics.oldest_open_age_s.data_issue.is_some() {
            reasons.push(PressureReason {
                reason_code: ReasonCode::MeasurementUnavailable,
                scope: ReasonScope::NewPolicy,
                effect: ReasonEffect::Warn,
                stage: None,
                metric: Some(MetricName::OldestOpenAgeS),
                observed: None,
                threshold: None,
                since: None,
                release: release(
                    ReleaseKind::Recovery,
                    Some(ReleaseAction::RevalidateMeasurement),
                    "未来時刻の判断待ちが直れば再判定",
                ),
            });
        }
        let not_supported = PressureReason {
            reason_code: ReasonCode::GeneratorNotSupported,
            scope: ReasonScope::Capability,
            effect: ReasonEffect::Info,
            stage: None,
            metric: None,
            observed: None,
            threshold: None,
            since: None,
            release: release(
                ReleaseKind::Capability,
                Some(ReleaseAction::VerifyGenerator),
                "生成経路の接続・認可を検証できていない（停止したとは扱わない）",
            ),
        };
        reasons.push(not_supported.clone());

        let would_hold = |kind: GeneratorKind| {
            would.map(|stage| match kind {
                GeneratorKind::Survey => stage >= Stage::L1,
                GeneratorKind::LowPriority => stage >= Stage::L2,
                GeneratorKind::NewWork => stage >= Stage::L3,
            })
        };
        let generators = [
            GeneratorKind::Survey,
            GeneratorKind::LowPriority,
            GeneratorKind::NewWork,
        ]
        .into_iter()
        .map(|kind| GeneratorStatus {
            kind,
            effect: GeneratorEffect::NotSupported,
            would_hold: would_hold(kind),
            reasons: vec![not_supported.clone()],
        })
        .collect();

        AttentionPressureResponse {
            schema_version: 1,
            project: project.clone(),
            config_generation: record.generation,
            observed_at: now,
            next_check_at: None,
            policy: Self::policy_dto(record, hold_limit, daily_target),
            active_stage: active,
            would_stage: would,
            metrics: measured.metrics.clone(),
            generators,
            legacy_start_hold: LegacyHoldStatus {
                active: legacy_active,
                reasons: legacy_reasons,
            },
            blocked_stages: record.blocked_stages(),
            research: ResearchStatus {
                requested: None,
                effective: ResearchEffect::NotSupported,
            },
            reasons,
        }
    }

    fn known_project(state: &StoredState, project: &ProjectId) -> Result<(), PressureFailure> {
        if state.projects.iter().any(|p| &p.id == project) {
            Ok(())
        } else {
            Err(fail(
                PressureErrorCode::ProjectNotFound,
                format!("企画 {} は見つからない", project.0),
            ))
        }
    }

    /// `GET /v2/attention-pressure?project=…`。副作用なし。段の入った時刻は保存済みの値から計算するだけで、
    /// 保存しない。
    pub fn attention_pressure(
        &self,
        project: &ProjectId,
    ) -> Result<AttentionPressureResponse, PressureFailure> {
        let (state, closed) = self.read_pressure_state()?;
        Self::known_project(&state, project)?;
        let now = self.clock.now();
        let record = lock(&self.inner)
            .store
            .pressure_record(project)
            .map_err(store)?
            .unwrap_or_default();
        let measured = self.measure_pressure(&state, &closed, project, now);
        let hold_limit = effective_hold_limit(&state, project);
        let mut shown = record;
        shown.since = next_since(&shown, hold_limit, measured.admission, now);
        Ok(Self::pressure_response(
            project, &shown, &state, &measured, now,
        ))
    }

    /// `GET /v2/attention-pressure/{project}/policy`。保存状態と、強い `ETag`。
    pub fn attention_pressure_policy(
        &self,
        project: &ProjectId,
    ) -> Result<(AttentionPressurePolicySnapshot, String), PressureFailure> {
        let inner = lock(&self.inner);
        let state = inner.store.state().map_err(store)?;
        Self::known_project(&state, project)?;
        let record = inner
            .store
            .pressure_record(project)
            .map_err(store)?
            .unwrap_or_default();
        let hold_limit = effective_hold_limit(&state, project);
        let snapshot = AttentionPressurePolicySnapshot {
            project: project.clone(),
            config_generation: record.generation,
            policy: Self::policy_dto(&record, hold_limit, daily_target_of(&state, project)),
            needs_hold_limit_confirmation: record.needs_hold_limit_confirmation,
            blocked_stages: record.blocked_stages(),
        };
        Ok((snapshot, etag(project, record.generation)))
    }

    /// `PUT /v2/attention-pressure/{project}/policy`。更新順序：認可 → 企画の存在 → 冪等性検索 → `If-Match`
    /// → 本文検証 → 更新・応答の同時確定。
    pub fn set_pressure_policy(
        &self,
        project: &ProjectId,
        if_match: Option<&str>,
        request: SetPressurePolicyRequest,
    ) -> Result<PressureReply, PressureFailure> {
        let _writes = lock(&self.runtime);
        // 認可：トークンで済んでいる（主体は PRINCIPAL の1つ）。
        let (state, closed) = self.read_pressure_state()?;
        Self::known_project(&state, project)?;
        if request.idempotency_key.0.is_empty() {
            return Err(fail(
                PressureErrorCode::InvalidRequest,
                "idempotency_key が空",
            ));
        }
        let fingerprint = format!(
            "{}|{}",
            serde_json::to_string(&request).unwrap_or_default(),
            if_match.unwrap_or("-")
        );
        let mut inner = lock(&self.inner);
        if let Some(saved) = inner
            .store
            .settings_idempotency(PRINCIPAL, POLICY_ROUTE, project, &request.idempotency_key)
            .map_err(store)?
        {
            return if saved.fingerprint == fingerprint {
                Ok(PressureReply::from_stored(saved))
            } else {
                Err(fail(
                    PressureErrorCode::IdempotencyConflict,
                    "この idempotency_key は別の要求（本文か If-Match が違う）で使われている",
                ))
            };
        }
        let current = inner
            .store
            .pressure_record(project)
            .map_err(store)?
            .unwrap_or_default();
        let current_tag = etag(project, current.generation);
        match if_match {
            None => {
                return Err(fail(
                    PressureErrorCode::IfMatchRequired,
                    "If-Match が必要（設定の GET の ETag を送る）",
                ));
            }
            Some(header) if !if_match_holds(header, &current_tag) => {
                return Err(fail(
                    PressureErrorCode::ConfigGenerationConflict,
                    "設定世代が変わっている。設定を読み直して、新しい ETag で送る",
                ));
            }
            Some(_) => {}
        }

        let hold_limit = effective_hold_limit(&state, project);
        let mut next = apply_put(&current, hold_limit, &request)
            .map_err(|message| fail(PressureErrorCode::InvalidPressurePolicy, message))?;
        if next.config() != current.config() {
            next.generation = current.generation + 1;
        }
        let now = self.clock.now();
        let measured = self.measure_pressure(&state, &closed, project, now);
        next.since = next_since(&next, hold_limit, measured.admission, now);

        let response = Self::pressure_response(project, &next, &state, &measured, now);
        let body = serde_json::to_string(&response)
            .map_err(|error| unavailable(format!("応答を作れない: {error}")))?;
        let headers = BTreeMap::from([("etag".to_owned(), etag(project, next.generation))]);
        let reply = PressureReply {
            status: 200,
            headers,
            body,
        };
        let mut audit = Vec::new();
        if next.config() != current.config() {
            audit.push(PressureAudit {
                at: now,
                project: project.clone(),
                operation: "set_policy".into(),
                principal: PRINCIPAL.into(),
                generation: next.generation,
                detail: format!(
                    "mode={:?} blocked={:?} reconfirm={}",
                    next.mode,
                    next.blocked_stages(),
                    next.needs_hold_limit_confirmation
                ),
            });
        }
        audit.extend(stage_audit(
            project,
            &current,
            &next,
            measured.admission,
            now,
        ));
        inner
            .store
            .commit_pressure(PressureCommit {
                project: project.clone(),
                record: next,
                legacy: None,
                idempotency: Some(SettingsIdempotency {
                    principal: PRINCIPAL.into(),
                    route: POLICY_ROUTE.into(),
                    project: project.clone(),
                    key: request.idempotency_key.clone(),
                    fingerprint,
                    status: reply.status,
                    headers: serde_json::to_string(&reply.headers).unwrap_or_default(),
                    body: reply.body.clone(),
                }),
                audit,
                at: now,
            })
            .map_err(store)?;
        Ok(reply)
    }

    /// 旧 `POST /v2/attention-limits`。旧欄（`hold_limit`・`daily_target`）だけを書く。実効旧上限が変わり、
    /// 新ポリシーがある企画なら、同じトランザクションで互換処理を掛ける。順序：認可 → 企画の存在 → 冪等性検索
    /// → 本文検証（`If-Match` の段階はない）。
    pub fn set_attention_limit(
        &self,
        request: SetAttentionLimitRequest,
    ) -> Result<AttentionLimits, PressureFailure> {
        let _writes = lock(&self.runtime);
        let project = request.project.clone();
        let (state, _) = self.read_pressure_state()?;
        Self::known_project(&state, &project)?;
        if request.idempotency_key.0.is_empty() {
            return Err(fail(
                PressureErrorCode::InvalidRequest,
                "idempotency_key が空",
            ));
        }
        let fingerprint = Self::fingerprint(SettingsRoute::SetAttentionLimit, "", &request);
        let mut inner = lock(&self.inner);
        if let Some(saved) = inner
            .store
            .settings_idempotency(PRINCIPAL, LEGACY_ROUTE, &project, &request.idempotency_key)
            .map_err(store)?
        {
            return if saved.fingerprint == fingerprint {
                serde_json::from_str(&saved.body)
                    .map_err(|error| unavailable(format!("保存した応答を読めない: {error}")))
            } else {
                Err(fail(
                    PressureErrorCode::IdempotencyConflict,
                    "この idempotency_key は別の要求で使われている",
                ))
            };
        }
        // 移行前の旧キーは、主体・応答範囲の記録がない。再実行も過去の応答の開示もしない。
        if inner
            .store
            .idempotent_response(&request.idempotency_key)
            .map_err(store)?
            .is_some()
        {
            return Err(fail(
                PressureErrorCode::IdempotencyConflict,
                "この idempotency_key は移行前に使われ、主体・応答範囲を確認できない。現在の設定を確認して、新しいキーで送る",
            ));
        }
        if request.hold_limit == Some(0) {
            return Err(fail(
                PressureErrorCode::InvalidRequest,
                "判断待ちの上限は 1 以上にする",
            ));
        }
        if request.daily_target == Some(0) {
            return Err(fail(
                PressureErrorCode::InvalidRequest,
                "1日の目安は 1 以上にする（目安をなくすなら省く）",
            ));
        }

        let old_limit = legacy_row(&state, &project);
        let old_effective = effective_hold_limit(&state, &project);
        let new_limit = (!request.clears()).then(|| {
            (
                request.hold_limit.unwrap_or(DEFAULT_ATTENTION_HOLD_LIMIT),
                request.daily_target,
            )
        });
        let new_effective = new_limit.map_or(DEFAULT_ATTENTION_HOLD_LIMIT, |(hold, _)| hold.max(1));
        let current = inner
            .store
            .pressure_record(&project)
            .map_err(store)?
            .unwrap_or_default();
        let compat = apply_legacy_change(&current, old_effective, new_effective);
        let now = self.clock.now();
        let mut next = compat.clone().unwrap_or_else(|| current.clone());
        if compat.is_some() || old_limit != new_limit {
            // 新設定・旧設定の行の有無・旧欄のどれかが変わったので、世代を一度だけ進める。
            next.generation = current.generation + 1;
        }
        let audit = (next.generation != current.generation)
            .then(|| PressureAudit {
                at: now,
                project: project.clone(),
                operation: if compat.is_some() {
                    "legacy_limit_changed_reconfirm".into()
                } else {
                    "legacy_limit_changed".into()
                },
                principal: PRINCIPAL.into(),
                generation: next.generation,
                detail: format!("effective_hold_limit {old_effective}->{new_effective}"),
            })
            .into_iter()
            .collect();

        // 応答は、確定後の状態から作る（同じトランザクションで控える）。
        let mut after = state.clone();
        after.attention_limits.retain(|l| l.project != project);
        if let Some((hold_limit, daily_target)) = new_limit {
            after.attention_limits.push(ProjectAttentionLimit {
                project: project.clone(),
                hold_limit,
                daily_target,
                updated_at: now,
            });
            after
                .attention_limits
                .sort_by(|a, b| a.project.cmp(&b.project));
        }
        let limits = self.attention_limits_of(&after);
        let body = serde_json::to_string(&limits)
            .map_err(|error| unavailable(format!("応答を作れない: {error}")))?;
        inner
            .store
            .commit_pressure(PressureCommit {
                project: project.clone(),
                record: next,
                legacy: Some(new_limit),
                idempotency: Some(SettingsIdempotency {
                    principal: PRINCIPAL.into(),
                    route: LEGACY_ROUTE.into(),
                    project: project.clone(),
                    key: request.idempotency_key.clone(),
                    fingerprint,
                    status: 200,
                    headers: "{}".into(),
                    body,
                }),
                audit,
                at: now,
            })
            .map_err(store)?;
        Ok(limits)
    }

    /// 任意生成の入場の判定（`kind` と、経路が確定した優先度）。enforce の実効段、observe の参考の段から
    /// 保留・警告・許可と理由の種類を返す。呼び出し元の producer の接続は別件（§5.1 の未確認）。
    pub fn pressure_admission(
        &self,
        project: &ProjectId,
        kind: GeneratorKind,
        priority: PriorityState,
    ) -> Result<Admission, PressureFailure> {
        let response = self.attention_pressure(project)?;
        let measurement_missing = response.would_stage.is_none();
        Ok(decide(
            response.policy.mode,
            response.active_stage,
            response.would_stage,
            measurement_missing,
            kind,
            priority,
        ))
    }

    /// 定期の処理から、全企画の段の入った時刻を最新の実測に合わせて保存する（設定世代は進めない）。
    /// `runtime` のロックを持ったまま呼ぶ。失敗は記録するだけで、既存の処理を止めない。
    pub(super) fn tick_pressure_locked(&self, state: &StoredState, now: Timestamp) {
        let result = (|| -> Result<(), PressureFailure> {
            let closed = lock(&self.inner)
                .store
                .closed_attention_by_policy(false, STATS_CLOSED_LIMIT)
                .map_err(store)?;
            for project in state.projects.iter().map(|p| &p.id) {
                let mut inner = lock(&self.inner);
                let Some(record) = inner.store.pressure_record(project).map_err(store)? else {
                    continue;
                };
                drop(inner);
                let measured = self.measure_pressure(state, &closed, project, now);
                let hold_limit = effective_hold_limit(state, project);
                let mut next = record.clone();
                next.since = next_since(&record, hold_limit, measured.admission, now);
                if next.since == record.since {
                    continue;
                }
                let audit = stage_audit(project, &record, &next, measured.admission, now)
                    .into_iter()
                    .collect();
                inner = lock(&self.inner);
                inner
                    .store
                    .commit_pressure(PressureCommit {
                        project: project.clone(),
                        record: next,
                        legacy: None,
                        idempotency: None,
                        audit,
                        at: now,
                    })
                    .map_err(store)?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            eprintln!("deck-service: 注意予算の段を更新できない: {error}");
        }
    }
}

/// 段が変わったときの監査（段遷移）。
fn stage_audit(
    project: &ProjectId,
    before: &PressureRecord,
    after: &PressureRecord,
    admission: Option<u64>,
    now: Timestamp,
) -> Option<PressureAudit> {
    let (from, to) = (highest(&before.since), highest(&after.since));
    (from != to).then(|| PressureAudit {
        at: now,
        project: project.clone(),
        operation: "stage_change".into(),
        principal: PRINCIPAL.into(),
        generation: after.generation,
        detail: format!("{from:?}->{to:?} admission_count={admission:?}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_etag_is_strong_and_bound_to_the_project_and_the_generation() {
        let a = ProjectId("a".into());
        let b = ProjectId("b".into());
        assert_ne!(etag(&a, 1), etag(&b, 1), "他企画の ETag は一致とみなさない");
        assert_ne!(etag(&a, 1), etag(&a, 2));
        assert_eq!(etag(&a, 1), etag(&a, 1));
        assert!(etag(&a, 1).starts_with('"') && !etag(&a, 1).starts_with("W/"));
    }

    #[test]
    fn if_match_is_a_strong_comparison_that_accepts_a_list_and_a_star() {
        let current = etag(&ProjectId("a".into()), 4);
        let stale = etag(&ProjectId("a".into()), 3);
        let other = etag(&ProjectId("b".into()), 4);
        assert!(if_match_holds(&current, &current));
        assert!(if_match_holds(&format!("{stale}, {current}"), &current));
        assert!(if_match_holds("*", &current));
        assert!(!if_match_holds(&stale, &current));
        assert!(
            !if_match_holds(&other, &current),
            "別企画の ETag は一致しない"
        );
        assert!(
            !if_match_holds(&format!("W/{current}"), &current),
            "弱い ETag は強い比較で一致しない"
        );
    }
}
