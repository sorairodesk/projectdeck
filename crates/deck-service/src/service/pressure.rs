//! 注意予算と生成側の背圧（#272、設計 v2.7）の service。
//!
//! - 実測の未解決（`open_count`）・日次から段階を決める。段の判定には、`open_count` から始まらない Todo の知らせを
//!   除いた `admission_count` を使う（予約はまだ作らない）。合成の点数は持たず、保存もしない。
//! - 新規制御の既定は observe（計測と警告だけ）。`enforce` は、企画ごとに利用者が選び、現在の実効旧上限を確認した
//!   ときだけ使える。
//! - 設定の変更は `PUT`（`set_pressure_policy`）。旧 `POST /v2/attention-limits`（`set_attention_limit`）は旧欄だけを
//!   書き、実効旧上限が変わったときだけ新ポリシーに互換処理（observe へ戻す・L3 再確認待ち・無効印）を掛ける。
//!   どちらも同じストアの1つのトランザクションで、設定・世代・応答の控え・監査を確定する。
//! - 主体：認証済みの [`Principal`] ごとに、閲覧・管理の権限を検査する（`pressure_access.rs`）。冪等の検索キーと
//!   監査には主体の `id` を使い、再送では保存した応答の範囲を今の閲覧権限で確かめ直してから返す。
//! - 競合：設定の世代と実効旧上限は、読んだ値をそのまま保存のトランザクションに渡し、そこで照合する
//!   （`PressureCommit::expect`）。読んだあとに変わっていれば何も書かない。
//! - 生成経路への接続（#783）：`enforce` の企画では、Deck が自分で始める作業を、始める前に [`PressureHolds`] で止める。
//!   つないだのは、待っている作業の見回り（`start_round.rs`）、bot の頼み（`start_queue.rs` の `run_dot_write`）、Todo の
//!   知らせ（`todo_notice.rs`）、止まりの見張り（`stall_watch.rs`）。枠切れで止まった会話の続き、利用者が画面から始める
//!   作業、利用者がその場で許可した頼みは止めない。既存の開始ゲートは、どちらの設定でも今までどおり別に効く。
//!   予約はまだなく、`reserved_count` は常に 0。調査・探索（survey）と
//!   同時稼働数の上限は未接続（`not_supported`）で、初回生成の件数と同時稼働数は欠測。

use std::cell::OnceCell;
use std::collections::{BTreeMap, HashSet};

use deck_api::{
    AttentionItem, AttentionLimits, AttentionPressurePolicySnapshot, AttentionPressureResponse,
    CompareOp, DEFAULT_ATTENTION_HOLD_LIMIT, GeneratorEffect, GeneratorKind, GeneratorStatus,
    LegacyHoldStatus, MetricDataIssue, MetricName, MetricQuality, MetricReading, MetricThreshold,
    MetricUnit, Mode, PressureErrorCode, PressureFailure, PressureMetrics, PressurePolicy,
    PressureReason, PressureRecord, Priority, ProjectAttentionLimit, ProjectId, ReasonCode,
    ReasonEffect, ReasonScope, ReleaseAction, ReleaseCondition, ReleaseKind, ResearchEffect,
    ResearchStatus, SetAttentionLimitRequest, SetPressurePolicyRequest, SettingsRoute, Stage,
    StagePolicy, Timestamp, Track, TrackId,
};
use deck_store::{
    IdempotentResponse, PressureAudit, PressureBase, PressureCommit, SettingsIdempotency,
    StoreError, StoredSettingsResponse, StoredState,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::attention_stats::{STATS_CLOSED_LIMIT, budget, day_start};
use super::pressure_access::Principal;
use super::pressure_policy::{
    Admission, AdmissionEffect, PriorityState, apply_legacy_change, apply_put, decide,
    detect_foreign_limit_change, highest, next_since, valid_stages,
};
use super::stall_watch::is_todo_stall;
use super::todo_notice::{self, open_attention_items_by_project};
use super::{Service, lock, track_order};
use crate::activity::attention_of_project;
use crate::coordinator::coordinator_id;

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

pub(super) fn store(error: StoreError) -> PressureFailure {
    unavailable(error)
}

/// 設定の GET が返す内容（保存状態）。GET・PUT の `If-Match` の照合・PUT の応答の `ETag` は、同じこの関数で
/// 作った内容から `ETag` を作る。`record` は互換処理後（未保存でもよい）の状態。
fn policy_snapshot(
    project: &ProjectId,
    record: &PressureRecord,
    hold_limit: u32,
    daily_target: Option<u32>,
) -> AttentionPressurePolicySnapshot {
    AttentionPressurePolicySnapshot {
        project: project.clone(),
        config_generation: record.generation,
        policy: Service::policy_dto(record, hold_limit, daily_target),
        needs_hold_limit_confirmation: record.needs_hold_limit_confirmation,
        blocked_stages: record.blocked_stages(),
    }
}

/// 強い `ETag`。設定の GET が返す内容の全体（欄の順は型の定義順で決まる。順序の決まらない Map は含まない）を
/// 直列化した SHA-256 の先頭 16 バイト。世代・上限・目安・再確認待ち・段の設定のどれかが違えば別の値になり、
/// 段の入った時刻や計測値は内容に入らないので変わらない（計測 GET には流用しない）。
pub(crate) fn etag(snapshot: &AttentionPressurePolicySnapshot) -> Result<String, PressureFailure> {
    let bytes = serde_json::to_vec(snapshot)
        .map_err(|error| unavailable(format!("ETag を作れない: {error}")))?;
    let digest = Sha256::digest(&bytes);
    let id: String = digest.iter().take(16).map(|b| format!("{b:02x}")).collect();
    Ok(format!("\"pp-{id}\""))
}

/// 新 PUT の冪等の指紋。本文と `If-Match` の組（ヘッダーなしは null）を直列化した SHA-256 の16進。要求の値
/// （`confirmed_hold_limit` など）を控えに残さないよう、本文そのものは保存しない。
fn policy_fingerprint(
    request: &SetPressurePolicyRequest,
    if_match: Option<&str>,
) -> Result<String, PressureFailure> {
    let bytes = serde_json::to_vec(&(request, if_match))
        .map_err(|error| unavailable(format!("冪等の指紋を作れない: {error}")))?;
    let digest = Sha256::digest(&bytes);
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

/// 旧 POST が成功したときに、従来の `idempotency` 表に残す値。前の版は `request` と `response` だけを読み、
/// ほかの欄を読み飛ばすので、前の版へ戻しても、同じ要求の再送には保存した応答を返し、実行し直さない。
#[derive(Serialize, Deserialize)]
struct LegacyReply {
    request: String,
    response: serde_json::Value,
    /// 新しい版が書いた印。主体・企画ごとの控えが別の表にあるので、移行前の鍵とは扱わない。
    has_settings_reply: bool,
}

impl LegacyReply {
    fn encode(request: &str, limits: &AttentionLimits) -> Result<String, PressureFailure> {
        serde_json::to_value(limits)
            .and_then(|response| {
                serde_json::to_string(&Self {
                    request: request.to_owned(),
                    response,
                    has_settings_reply: true,
                })
            })
            .map_err(|error| unavailable(format!("前の版のための控えを作れない: {error}")))
    }

    /// 新しい版の旧 POST が残した行か。印のない行は、移行前かほかの経路のもの。
    fn is_ours(row: &str) -> bool {
        serde_json::from_str::<Self>(row).is_ok_and(|reply| reply.has_settings_reply)
    }
}

/// `If-Match` が今の `ETag` と一致するか（強い比較）。`*` は、ヘッダー全体が `*` のときだけ、存在する企画との
/// 一致とみなす。形の崩れたヘッダーは、途中に今の `ETag` があっても一致しない。
fn if_match_holds(header: &str, current: &str) -> bool {
    header.trim() == "*" || strong_tags(header).is_some_and(|tags| tags.contains(&current))
}

/// entity-tag の引用符の中に使える文字か（RFC 9110 の `etagc`。空白・タブ・制御文字・`"` は使えない）。
fn is_etag_char(c: char) -> bool {
    matches!(c, '!' | '#'..='~') || !c.is_ascii()
}

/// entity-tag のリストから、強いタグ（引用符を含む）を取り出す。引用符の中のカンマは区切りにせず、空の要素は
/// 読み飛ばす。形が崩れていれば（引用符の中に使えない文字があるタグを含む）`None`。
fn strong_tags(header: &str) -> Option<Vec<&str>> {
    let mut tags = Vec::new();
    let mut rest = header.trim();
    while !rest.is_empty() {
        if let Some(next) = rest.strip_prefix(',') {
            rest = next.trim_start();
            continue;
        }
        let weak = rest.strip_prefix("W/");
        let quoted = weak.unwrap_or(rest);
        let (opaque, _) = quoted.strip_prefix('"')?.split_once('"')?;
        if !opaque.chars().all(is_etag_char) {
            return None;
        }
        // 前後の引用符の2バイトを足す。
        let (tag, after) = quoted.split_at(opaque.len() + 2);
        if weak.is_none() {
            tags.push(tag);
        }
        rest = after.trim_start();
        if !rest.is_empty() && !rest.starts_with(',') {
            return None;
        }
    }
    Some(tags)
}

/// 前の版が旧上限だけを変えていれば（検査した上限と今の実効旧上限が違う）、互換処理を掛けた状態を返す。
/// 世代は1つ進める。保存はしない（GET は書かずに、この結果だけを返す）。
fn detected_record(record: &PressureRecord, hold_limit: u32) -> Option<PressureRecord> {
    let mut next = detect_foreign_limit_change(record, hold_limit)?;
    next.generation = record.generation + 1;
    Some(next)
}

/// 前の版で変わった上限を検出したときの、互換処理後の状態（世代は1つ進めたもの）と監査。保存はしない。
/// 要求（PUT・旧 POST）は、成功するときだけ、この監査を本体の監査の前に並べて、同じ取引で保存する。
/// 見回りは [`settle_foreign_limit_change`] で単独に保存する。
fn foreign_limit_change(
    project: &ProjectId,
    stored: &PressureRecord,
    hold_limit: u32,
    now: Timestamp,
) -> Option<(PressureRecord, PressureAudit)> {
    let next = detected_record(stored, hold_limit)?;
    let checked = stored.checked_hold_limit.unwrap_or(hold_limit);
    let audit = PressureAudit {
        at: now,
        project: project.clone(),
        operation: "hold_limit_change_detected".into(),
        principal: SERVICE_PRINCIPAL.into(),
        generation: next.generation,
        detail: format!(
            "前の版で変わった上限を検出（検査した上限 {checked}、今の実効旧上限 {hold_limit}）"
        ),
    };
    Some((next, audit))
}

/// 見回り用：[`foreign_limit_change`] を単独の取引で保存し、確定後の状態を返す。掛けることがなければ
/// `current` のまま。読んだあとに変わっていれば `ConfigGenerationConflict`。
fn settle_foreign_limit_change(
    store: &mut dyn deck_store::DeckStore,
    project: &ProjectId,
    current: PressureRecord,
    hold_limit: u32,
    now: Timestamp,
) -> Result<PressureRecord, PressureFailure> {
    let Some((next, audit)) = foreign_limit_change(project, &current, hold_limit, now) else {
        return Ok(current);
    };
    store
        .commit_pressure(PressureCommit {
            project: project.clone(),
            record: next.clone(),
            legacy: None,
            idempotency: None,
            older_version_reply: None,
            audit: vec![audit],
            at: now,
            expect: Some(PressureBase {
                generation: current.generation,
                effective_hold_limit: hold_limit,
            }),
        })
        .map_err(commit_error)?;
    Ok(next)
}

/// 企画の実効旧上限（旧設定の行があれば `max(1, hold_limit)`、なければ既定 10）。既存ゲートと同じ正規化。
pub(super) fn effective_hold_limit(state: &StoredState, project: &ProjectId) -> u32 {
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
pub(super) struct Measured {
    metrics: PressureMetrics,
    pub(super) open: Option<u64>,
    resolved: Option<u64>,
    pub(super) admission: Option<u64>,
}

/// 段の判定に使う、企画ごとの未解決の件数。既存の開始ゲートの数（`open`）から、始まらない Todo の知らせだけを除く。
/// 数えると、この知らせで段が上がったまま止め続け、始まらないので知らせも閉じない。
pub(super) fn admission_counts(
    open: &BTreeMap<ProjectId, Vec<&AttentionItem>>,
) -> BTreeMap<ProjectId, u64> {
    let count = |items: &Vec<&AttentionItem>| {
        let counted = items.iter().filter(|item| !is_todo_stall(&item.id));
        u64::try_from(counted.count()).unwrap_or(u64::MAX)
    };
    open.iter()
        .map(|(project, items)| (project.clone(), count(items)))
        .collect()
}

/// `enforce` を選んだ企画の、今の実効の段と、L3 を解く件数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pressed {
    stage: Stage,
    l3_release: Option<u32>,
}

/// `enforce` を選んだ企画と、その段（[`Service::pressure_holds`]）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct PressureHolds {
    projects: BTreeMap<ProjectId, Pressed>,
    /// 段で止めない作業が終わりを待っている Track（[`track_order::awaited`]）。L2 の企画があるときだけ求める。
    awaited: HashSet<TrackId>,
}

impl PressureHolds {
    /// 新しい作業 `track` を、Deck が自分で始めないわけ（bot に返す文）。始めてよければ `None`。優先度のない作業は、低い
    /// 優先度とは扱わず、L3 だけで止める。
    ///
    /// L2 で止める作業でも、止めない作業がそのあとで待っていれば始める。区画を予約したリファクタ（`lane_lock.rs`）などを
    /// 止めたままにすると、優先度の高い作業まで始まらない。
    pub(super) fn held(&self, track: &Track) -> Option<&'static str> {
        if !self.presses(track) {
            return None;
        }
        if self.projects.get(&track.project)?.stage == Stage::L3 {
            return Some("企画の判断待ちが多いので、減るまで新しい作業を始めない");
        }
        (!self.awaited.contains(&track.id)).then_some(
            "企画の判断待ちが増えているので、減るまで優先度の低い作業（P3・P4）を始めない",
        )
    }

    /// 待っている作業を見ずに、`track` の優先度だけで決めると、段で止めるか。
    fn presses(&self, track: &Track) -> bool {
        let pressed = self.projects.get(&track.project);
        pressed.is_some_and(|pressed| holds(pressed.stage, track.priority))
    }

    /// 企画が L3 で止まっていれば、何件以下で解けるか。
    pub(super) fn l3_release(&self, project: &ProjectId) -> Option<u32> {
        let pressed = self.projects.get(project)?;
        pressed.l3_release.filter(|_| pressed.stage == Stage::L3)
    }
}

/// 段 `stage` で、優先度 `priority` の新しい作業を止めるか。
fn holds(stage: Stage, priority: Option<Priority>) -> bool {
    let (kind, priority) = match priority {
        Some(priority) => (GeneratorKind::LowPriority, PriorityState::Known(priority)),
        None => (GeneratorKind::NewWork, PriorityState::Unknown),
    };
    let admission = decide(Mode::Enforce, stage, Some(stage), false, kind, priority);
    admission.effect == AdmissionEffect::Held
}

impl Service {
    /// `enforce` を選んだ企画の、今の実効の段。Deck が自分で作業を始める前に見る（#783）。計測の `GET` と同じ段になるが、
    /// 閉じた判断待ちを読まない。件数は、`enforce` の企画があるときだけ数える。
    pub(super) fn pressure_holds(&self, state: &StoredState) -> Result<PressureHolds, StoreError> {
        let now = self.clock.now();
        let counts = OnceCell::new();
        let mut holds = PressureHolds::default();
        for project in state.projects.iter().map(|p| &p.id) {
            let Some(stored) = lock(&self.inner).store.pressure_record(project)? else {
                continue;
            };
            let hold_limit = effective_hold_limit(state, project);
            let record = detected_record(&stored, hold_limit).unwrap_or(stored);
            if record.mode != Mode::Enforce {
                continue;
            }
            let counts =
                counts.get_or_init(|| admission_counts(&open_attention_items_by_project(state)));
            let admission = counts.get(project).copied().unwrap_or(0);
            let stage = highest(&next_since(&record, hold_limit, Some(admission), now));
            let l3_release = valid_stages(&record, hold_limit)[2].map(|(_, release)| release);
            let pressed = Pressed { stage, l3_release };
            holds.projects.insert(project.clone(), pressed);
        }
        if holds.projects.values().any(|p| p.stage == Stage::L2) {
            let waits = lock(&self.start_waits);
            let approved = |track: &Track| waits.approved(track).is_some();
            holds.awaited = track_order::awaited(state, &approved, &|track| !holds.presses(track));
        }
        Ok(holds)
    }

    /// 日次を数える日の境に使う、サービスの PC の時差。`date` コマンドを待つことがあるので、`runtime`・`inner` の
    /// ロックを取る前に呼ぶ（#783）。
    fn pressure_day_offset(&self) -> i32 {
        self.utc_offset(self.clock.now())
    }

    /// 企画の実測。既存の開始ゲートと同じ企画帰属・除外規則で未解決を数え、日次は #764 のサービスの PC の
    /// 固定オフセットの日で数える。旧日分の埋め戻しも、欠測の0扱いもしない。`offset` は
    /// [`Self::pressure_day_offset`] で先に読んだもの。
    pub(super) fn measure_pressure(
        &self,
        state: &StoredState,
        closed: &[AttentionItem],
        project: &ProjectId,
        now: Timestamp,
        offset: i32,
    ) -> Measured {
        let today = day_start(now, offset);
        let end = Timestamp::from_unix_secs(today.unix_secs() + 86_400).unwrap_or(now);
        let complete = |value: u64, unit| MetricReading::complete(value, unit, now);

        let mut by_project = open_attention_items_by_project(state);
        let admission = admission_counts(&by_project)
            .remove(project)
            .unwrap_or_default();
        let open_items = by_project.remove(project).unwrap_or_default();
        let open = u64::try_from(open_items.len()).unwrap_or(u64::MAX);
        let open_count = complete(open, MetricUnit::Count);
        // 生成予約はまだ作らないので、常に 0。判定に使う件数は未解決だけ（[`admission_counts`]）。
        let reserved_count = complete(0, MetricUnit::Count);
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
        // 将来時刻（同じ日の中でも、今より後）・窓外（日の終わり以降）の解決は数えない。
        let items: Vec<AttentionItem> = state
            .open_attention
            .iter()
            .chain(closed.iter())
            .filter(|item| of_project(item))
            .filter(|item| item.resolved_at.is_none_or(|at| at <= now && at < end))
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

    /// 計測の `GET` が読むもの（保存状態・閉じた判断待ち・企画の設定）を、`inner` の1回のロックの中で読む。
    /// 別々に読むと、読む間に旧上限や設定が変わり、違う時点の上限とポリシーを混ぜた応答になる。
    fn read_pressure_view(
        &self,
        project: &ProjectId,
    ) -> Result<(StoredState, Vec<AttentionItem>, Option<PressureRecord>), PressureFailure> {
        let inner = lock(&self.inner);
        let state = inner.store.state().map_err(store)?;
        let closed = inner
            .store
            .closed_attention_by_policy(false, STATS_CLOSED_LIMIT)
            .map_err(store)?;
        let record = inner.store.pressure_record(project).map_err(store)?;
        Ok((state, closed, record))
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
                    text: format!("判断待ちが {release} 件以下になれば再判定"),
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
                "調査・探索（survey）と研究の生成経路は接続・認可を検証できていない（停止したとは扱わない）",
            ),
        };
        reasons.push(not_supported.clone());

        let threshold_stage = |kind: GeneratorKind| match kind {
            GeneratorKind::Survey => Stage::L1,
            GeneratorKind::LowPriority => Stage::L2,
            GeneratorKind::NewWork => Stage::L3,
        };
        let would_hold = |kind: GeneratorKind| would.map(|stage| stage >= threshold_stage(kind));
        // 接続した生成経路（Deck が自分で始める作業）は、新規作業（L3）と低優先度の新規 Track（L2）。
        // 調査・探索は未接続のまま `not_supported`。
        let generators = [
            GeneratorKind::Survey,
            GeneratorKind::LowPriority,
            GeneratorKind::NewWork,
        ]
        .into_iter()
        .map(|kind| {
            if kind == GeneratorKind::Survey {
                return GeneratorStatus {
                    kind,
                    effect: GeneratorEffect::NotSupported,
                    would_hold: would_hold(kind),
                    reasons: vec![not_supported.clone()],
                };
            }
            let holding = would_hold(kind) == Some(true);
            GeneratorStatus {
                kind,
                effect: match (holding, enforce) {
                    (false, _) => GeneratorEffect::Allow,
                    (true, true) => GeneratorEffect::Held,
                    (true, false) => GeneratorEffect::Warn,
                },
                would_hold: would_hold(kind),
                reasons: if holding {
                    reasons
                        .iter()
                        .filter(|r| {
                            r.reason_code == ReasonCode::QueuePressure
                                && r.stage >= Some(threshold_stage(kind))
                        })
                        .cloned()
                        .collect()
                } else {
                    Vec::new()
                },
            }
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
    /// 保存しない。企画の閲覧権限が要る。
    pub fn attention_pressure(
        &self,
        principal: &Principal,
        project: &ProjectId,
    ) -> Result<AttentionPressureResponse, PressureFailure> {
        principal.require_view(project)?;
        let offset = self.pressure_day_offset();
        let (state, closed, record) = self.read_pressure_view(project)?;
        Self::known_project(&state, project)?;
        let now = self.clock.now();
        let record = record.unwrap_or_default();
        let measured = self.measure_pressure(&state, &closed, project, now, offset);
        let hold_limit = effective_hold_limit(&state, project);
        let mut shown = detected_record(&record, hold_limit).unwrap_or(record);
        shown.since = next_since(&shown, hold_limit, measured.admission, now);
        Ok(Self::pressure_response(
            project, &shown, &state, &measured, now,
        ))
    }

    /// `GET /v2/attention-pressure/{project}/policy`。保存状態と、強い `ETag`。企画の閲覧権限が要る。
    pub fn attention_pressure_policy(
        &self,
        principal: &Principal,
        project: &ProjectId,
    ) -> Result<(AttentionPressurePolicySnapshot, String), PressureFailure> {
        principal.require_view(project)?;
        let inner = lock(&self.inner);
        let state = inner.store.state().map_err(store)?;
        Self::known_project(&state, project)?;
        let record = inner
            .store
            .pressure_record(project)
            .map_err(store)?
            .unwrap_or_default();
        let hold_limit = effective_hold_limit(&state, project);
        let record = detected_record(&record, hold_limit).unwrap_or(record);
        let snapshot = policy_snapshot(
            project,
            &record,
            hold_limit,
            daily_target_of(&state, project),
        );
        let tag = etag(&snapshot)?;
        Ok((snapshot, tag))
    }

    /// `PUT /v2/attention-pressure/{project}/policy`。更新順序：認可（企画の管理権限）→ 企画の存在 →
    /// 冪等性検索（保存した応答は、今の閲覧権限を確かめ直してから返す）→ `If-Match` → 本文検証 →
    /// 更新・応答の同時確定（読んだ世代・実効旧上限は、保存のトランザクションの中で照合する）。
    pub fn set_pressure_policy(
        &self,
        principal: &Principal,
        project: &ProjectId,
        if_match: Option<&str>,
        request: SetPressurePolicyRequest,
    ) -> Result<PressureReply, PressureFailure> {
        principal.require_manage(project)?;
        let offset = self.pressure_day_offset();
        let _writes = lock(&self.runtime);
        let mut inner = lock(&self.inner);
        let state = inner.store.state().map_err(store)?;
        Self::known_project(&state, project)?;
        if request.idempotency_key.0.is_empty() {
            return Err(fail(
                PressureErrorCode::InvalidRequest,
                "idempotency_key が空",
            ));
        }
        let fingerprint = policy_fingerprint(&request, if_match)?;
        if let Some(saved) = inner
            .store
            .settings_idempotency(
                principal.id(),
                POLICY_ROUTE,
                project,
                &request.idempotency_key,
            )
            .map_err(store)?
        {
            // 保存した応答を返す前に、今の権限（閲覧）を確かめ直す。失っていれば応答を返さない。
            principal.require_view(project)?;
            return if saved.fingerprint == fingerprint {
                Ok(PressureReply::from_stored(saved))
            } else {
                Err(fail(
                    PressureErrorCode::IdempotencyConflict,
                    "この idempotency_key は別の要求（本文か If-Match が違う）で使われている",
                ))
            };
        }
        let stored = inner
            .store
            .pressure_record(project)
            .map_err(store)?
            .unwrap_or_default();
        // 前の版が旧上限だけを変えていたら、互換処理後の状態をメモリ上に作り、ETag・enforce・本文の検査と
        // 適用はこの状態に対して行う。保存は、要求が成功するときに、検出の監査と本体を1つの取引にまとめる。
        let hold_limit = effective_hold_limit(&state, project);
        let daily_target = daily_target_of(&state, project);
        let detected = foreign_limit_change(project, &stored, hold_limit, self.clock.now());
        let current = detected
            .as_ref()
            .map_or_else(|| stored.clone(), |(record, _)| record.clone());
        let current_tag = etag(&policy_snapshot(
            project,
            &current,
            hold_limit,
            daily_target,
        ))?;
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

        let mut next = apply_put(&current, hold_limit, &request)
            .map_err(|message| fail(PressureErrorCode::InvalidPressurePolicy, message))?;
        if next.config() != current.config() {
            next.generation = current.generation + 1;
        }
        // 閉じた判断待ちは成功の応答の計測にだけ使うので、保存済みの応答の再送や断る要求では読まない。
        let closed = inner
            .store
            .closed_attention_by_policy(false, STATS_CLOSED_LIMIT)
            .map_err(store)?;
        let now = self.clock.now();
        let measured = self.measure_pressure(&state, &closed, project, now, offset);
        next.since = next_since(&next, hold_limit, measured.admission, now);

        let response = Self::pressure_response(project, &next, &state, &measured, now);
        let body = serde_json::to_string(&response)
            .map_err(|error| unavailable(format!("応答を作れない: {error}")))?;
        let headers = BTreeMap::from([(
            "etag".to_owned(),
            etag(&policy_snapshot(project, &next, hold_limit, daily_target))?,
        )]);
        let reply = PressureReply {
            status: 200,
            headers,
            body,
        };
        let mut audit: Vec<PressureAudit> = detected.into_iter().map(|(_, audit)| audit).collect();
        if next.config() != current.config() {
            audit.push(PressureAudit {
                at: now,
                project: project.clone(),
                operation: "set_policy".into(),
                principal: principal.id().into(),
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
            principal.id(),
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
                    principal: principal.id().into(),
                    route: POLICY_ROUTE.into(),
                    project: project.clone(),
                    key: request.idempotency_key.clone(),
                    fingerprint,
                    status: reply.status,
                    headers: serde_json::to_string(&reply.headers).unwrap_or_default(),
                    body: reply.body.clone(),
                }),
                // この経路は前の版にないので、従来の表には残さない。
                older_version_reply: None,
                audit,
                at: now,
                expect: Some(PressureBase {
                    generation: stored.generation,
                    effective_hold_limit: hold_limit,
                }),
            })
            .map_err(commit_error)?;
        Ok(reply)
    }

    /// 旧 `POST /v2/attention-limits`。旧欄（`hold_limit`・`daily_target`）だけを書く。実効旧上限が変わり、
    /// 新ポリシーがある企画なら、同じトランザクションで互換処理を掛ける。順序：認可（企画の管理権限）→
    /// 企画の存在 → 冪等性検索 → 本文検証（`If-Match` の段階はない）。読んだ世代・実効旧上限は、保存の
    /// トランザクションの中で照合し、競合したら読み直して数回やり直す。
    pub fn set_attention_limit(
        &self,
        principal: &Principal,
        request: SetAttentionLimitRequest,
    ) -> Result<AttentionLimits, PressureFailure> {
        for _ in 0..LEGACY_RETRIES {
            match self.set_attention_limit_once(principal, request.clone()) {
                Err(failure) if failure.code == PressureErrorCode::ConfigGenerationConflict => {}
                other => return other,
            }
        }
        Err(unavailable(
            "設定が続けて変わり続け、旧上限の変更を確定できなかった。読み直してやり直す",
        ))
    }

    fn set_attention_limit_once(
        &self,
        principal: &Principal,
        request: SetAttentionLimitRequest,
    ) -> Result<AttentionLimits, PressureFailure> {
        let project = request.project.clone();
        principal.require_manage(&project)?;
        let _writes = lock(&self.runtime);
        let state = lock(&self.inner).store.state().map_err(store)?;
        Self::known_project(&state, &project)?;
        if request.idempotency_key.0.is_empty() {
            return Err(fail(
                PressureErrorCode::InvalidRequest,
                "idempotency_key が空",
            ));
        }
        let fingerprint = Self::fingerprint(SettingsRoute::SetAttentionLimit, "", &request);
        let (saved, moved_before) = {
            let inner = lock(&self.inner);
            let saved = inner
                .store
                .settings_idempotency(
                    principal.id(),
                    LEGACY_ROUTE,
                    &project,
                    &request.idempotency_key,
                )
                .map_err(store)?;
            // 移行前の旧キーは、主体・応答範囲の記録がない。再実行も過去の応答の開示もしない。新しい版の旧 POST が
            // 残した行（印がある）は、別の主体・企画のものなので、この要求を妨げない。
            let moved_before = saved.is_none()
                && inner
                    .store
                    .idempotent_response(&request.idempotency_key)
                    .map_err(store)?
                    .is_some_and(|row| !LegacyReply::is_ours(&row));
            (saved, moved_before)
        };
        if let Some(saved) = saved {
            if saved.fingerprint != fingerprint {
                return Err(fail(
                    PressureErrorCode::IdempotencyConflict,
                    "この idempotency_key は別の要求で使われている",
                ));
            }
            let limits: AttentionLimits = serde_json::from_str(&saved.body)
                .map_err(|error| unavailable(format!("保存した応答を読めない: {error}")))?;
            // 保存した応答に入っている企画のどれかを今は閲覧できなければ、応答を返さない（他者の設定を
            // 開示しない）。
            if !limits
                .limits
                .iter()
                .map(|l| &l.project)
                .chain(limits.held.iter().map(|h| &h.project))
                .all(|p| principal.can_view(p))
            {
                return Err(fail(
                    PressureErrorCode::Forbidden,
                    "保存した応答に、今は閲覧権限のない企画が含まれる",
                ));
            }
            return Ok(limits);
        }
        if moved_before {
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
        let now = self.clock.now();

        // 応答は、確定後の状態から作る（同じトランザクションで控える）。応答に入れるのは、この主体が
        // 閲覧できる企画だけ。`todo_notices` のロックを取るので、`inner` のロックを持たずに作る。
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
        let mut limits = self.attention_limits_of(&after);
        limits.limits.retain(|l| principal.can_view(&l.project));
        limits.held.retain(|h| principal.can_view(&h.project));
        let body = serde_json::to_string(&limits)
            .map_err(|error| unavailable(format!("応答を作れない: {error}")))?;
        let older_version_reply = LegacyReply::encode(&fingerprint, &limits)?;

        let mut inner = lock(&self.inner);
        let stored = inner
            .store
            .pressure_record(&project)
            .map_err(store)?
            .unwrap_or_default();
        // 前の版が旧上限だけを変えていたら、互換処理後の状態をメモリ上に作り、この要求の本体はその上に掛ける。
        // 保存は、この要求の取引に検出の監査を先に並べてまとめる。
        let detected = foreign_limit_change(&project, &stored, old_effective, now);
        let current = detected
            .as_ref()
            .map_or_else(|| stored.clone(), |(record, _)| record.clone());
        let compat = apply_legacy_change(&current, old_effective, new_effective);
        let mut next = compat.clone().unwrap_or_else(|| current.clone());
        if compat.is_some() || old_limit != new_limit {
            // 新設定・旧設定の行の有無・旧欄のどれかが変わったので、世代を一度だけ進める。
            next.generation = current.generation + 1;
        }
        let body_audit = (next.generation != current.generation)
            .then(|| PressureAudit {
                at: now,
                project: project.clone(),
                operation: if compat.is_some() {
                    "legacy_limit_changed_reconfirm".into()
                } else {
                    "legacy_limit_changed".into()
                },
                principal: principal.id().into(),
                generation: next.generation,
                detail: format!("effective_hold_limit {old_effective}->{new_effective}"),
            })
            .into_iter();
        let audit: Vec<PressureAudit> = detected
            .into_iter()
            .map(|(_, audit)| audit)
            .chain(body_audit)
            .collect();

        inner
            .store
            .commit_pressure(PressureCommit {
                project: project.clone(),
                record: next,
                legacy: Some(new_limit),
                idempotency: Some(SettingsIdempotency {
                    principal: principal.id().into(),
                    route: LEGACY_ROUTE.into(),
                    project: project.clone(),
                    key: request.idempotency_key.clone(),
                    fingerprint,
                    status: 200,
                    headers: "{}".into(),
                    body,
                }),
                older_version_reply: Some(IdempotentResponse {
                    key: request.idempotency_key.clone(),
                    response: older_version_reply,
                }),
                audit,
                at: now,
                expect: Some(PressureBase {
                    generation: stored.generation,
                    effective_hold_limit: old_effective,
                }),
            })
            .map_err(commit_error)?;
        Ok(limits)
    }

    /// 任意生成の入場の判定（`kind` と、経路が確定した優先度）。enforce の実効段、observe の参考の段から
    /// 保留・警告・許可と理由の種類を返す。予約は積まない。
    pub fn pressure_admission(
        &self,
        project: &ProjectId,
        kind: GeneratorKind,
        priority: PriorityState,
    ) -> Result<Admission, PressureFailure> {
        let response = self.attention_pressure(&Principal::human("service"), project)?;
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
    /// `runtime` のロックを持ったまま呼ぶ。`admissions` は同じ `state` から数えた [`admission_counts`]
    /// （表にない企画は 0）で、計測の `admission_count` と同じ規則になる。
    /// 失敗は記録するだけで、既存の処理を止めない。
    pub(super) fn tick_pressure_locked(
        &self,
        state: &StoredState,
        admissions: &BTreeMap<ProjectId, u64>,
        now: Timestamp,
    ) {
        let result = (|| -> Result<(), PressureFailure> {
            for project in state.projects.iter().map(|p| &p.id) {
                let mut inner = lock(&self.inner);
                let Some(stored) = inner.store.pressure_record(project).map_err(store)? else {
                    continue;
                };
                // 前の版が旧上限だけを変えていたら、再確認待ちとして保存する。
                let settled = settle_foreign_limit_change(
                    &mut *inner.store,
                    project,
                    stored,
                    effective_hold_limit(state, project),
                    now,
                );
                drop(inner);
                let record = match settled {
                    Ok(record) => record,
                    // 世代・旧上限が読んだあとに変わった。次の巡回でやり直す（ほかの企画は続ける）。
                    Err(failure) if failure.code == PressureErrorCode::ConfigGenerationConflict => {
                        continue;
                    }
                    Err(failure) => return Err(failure),
                };
                let admission = Some(admissions.get(project).copied().unwrap_or(0));
                let hold_limit = effective_hold_limit(state, project);
                let mut next = record.clone();
                next.since = next_since(&record, hold_limit, admission, now);
                if next.since == record.since {
                    continue;
                }
                let audit = stage_audit(SERVICE_PRINCIPAL, project, &record, &next, admission, now)
                    .into_iter()
                    .collect();
                inner = lock(&self.inner);
                let committed = inner
                    .store
                    .commit_pressure(PressureCommit {
                        project: project.clone(),
                        record: next,
                        legacy: None,
                        idempotency: None,
                        older_version_reply: None,
                        audit,
                        at: now,
                        // 段の入った時刻だけを書く。世代・旧上限が変わっていたら、次の巡回でやり直す。
                        expect: Some(PressureBase {
                            generation: record.generation,
                            effective_hold_limit: hold_limit,
                        }),
                    })
                    .map(|_| ());
                // 世代・旧上限が読んだあとに変わった。次の巡回でやり直す（ほかの企画は続ける）。
                match committed {
                    Err(StoreError::Conflict(_)) => continue,
                    other => other.map_err(store)?,
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            eprintln!("deck-service: 注意予算の段を更新できない: {error}");
        }
        self.prune_pressure_history(now);
    }

    /// 保存してから [`HISTORY_RETENTION_DAYS`] 日を過ぎた応答の控えと監査を消す（#783）。書き込みを増やさないよう、
    /// [`PRUNE_INTERVAL_SECS`] 秒に1回まで。消せなくても見回りは止めず、次の回でやり直す。
    fn prune_pressure_history(&self, now: Timestamp) {
        {
            let mut last = lock(&self.pressure_pruned_at);
            if last.is_some_and(|at| at.secs_until(now).abs() < PRUNE_INTERVAL_SECS) {
                return;
            }
            *last = Some(now);
        }
        let Some(before) =
            Timestamp::from_unix_secs(now.unix_secs() - HISTORY_RETENTION_DAYS * 86_400)
        else {
            return;
        };
        if let Err(error) = lock(&self.inner).store.prune_pressure(before) {
            eprintln!("deck-service: 注意予算の古い控えと監査を消せない: {error}");
        }
    }
}

/// サービス自身（定期の処理）が監査に残す主体。
pub(super) const SERVICE_PRINCIPAL: &str = "service";
/// 設定の応答の控えと監査を残す日数（#783）。
const HISTORY_RETENTION_DAYS: i64 = 30;
/// 古い控えと監査を片付ける間隔（秒）。
const PRUNE_INTERVAL_SECS: i64 = 3600;
/// 旧 POST が競合したときの、読み直してやり直す回数。
const LEGACY_RETRIES: usize = 3;

/// 保存の失敗の写像。トランザクション内の照合の不一致（読んだあとに変わった）は 412、ほかは 503。
fn commit_error(error: StoreError) -> PressureFailure {
    match error {
        StoreError::Conflict(message) => fail(
            PressureErrorCode::ConfigGenerationConflict,
            format!(
                "設定が読んだあとに変わったので保存しなかった。読み直してやり直す（{message}）"
            ),
        ),
        other => store(other),
    }
}

/// 段が変わったときの監査（段遷移）。
fn stage_audit(
    principal: &str,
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
        principal: principal.into(),
        generation: after.generation,
        detail: format!("{from:?}->{to:?} admission_count={admission:?}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_etag_is_strong_and_follows_the_whole_content_of_the_policy_snapshot() {
        let a = ProjectId("a".into());
        let tag = |p: &ProjectId, record: &PressureRecord, hold, daily| {
            etag(&policy_snapshot(p, record, hold, daily)).unwrap()
        };
        let base = PressureRecord::default();
        let same = tag(&a, &base, 10, None);
        assert_eq!(same, tag(&a, &base, 10, None));
        assert!(same.starts_with("\"pp-") && same.ends_with('"') && !same.starts_with("W/"));
        assert_ne!(same, tag(&ProjectId("b".into()), &base, 10, None));
        let mut next = base.clone();
        next.generation = 1;
        assert_ne!(same, tag(&a, &next, 10, None));
        assert_ne!(same, tag(&a, &base, 12, None), "実効旧上限が違えば別");
        assert_ne!(same, tag(&a, &base, 10, Some(0)), "目安なしと目安ありは別");
        let mut pending = base.clone();
        pending.needs_hold_limit_confirmation = true;
        assert_ne!(same, tag(&a, &pending, 10, None), "再確認待ちが違えば別");
        let mut staged = base.clone();
        staged.l1 = Some(deck_api::StageConfig {
            trigger: 3,
            release: None,
            source: None,
        });
        assert_ne!(same, tag(&a, &staged, 10, None), "段の設定が違えば別");
        // 段の入った時刻（ランタイム）と、保存だけの検査値は、設定の表現に入らない。
        let mut runtime = base.clone();
        runtime.since = [Some(Timestamp::from_unix_secs(5).unwrap()), None, None];
        runtime.checked_hold_limit = Some(7);
        assert_eq!(same, tag(&a, &runtime, 10, None));
    }

    #[test]
    fn the_policy_fingerprint_tells_a_missing_if_match_from_a_dash() {
        let request = SetPressurePolicyRequest::new(Mode::Observe, "k");
        let print = |if_match| policy_fingerprint(&request, if_match).unwrap();
        assert_eq!(print(Some("-")), print(Some("-")));
        assert_ne!(print(None), print(Some("-")));
    }

    #[test]
    fn if_match_is_a_strong_comparison_that_accepts_a_list_and_a_star() {
        let tag = |project: &str, generation| {
            let record = PressureRecord {
                generation,
                ..PressureRecord::default()
            };
            etag(&policy_snapshot(
                &ProjectId(project.into()),
                &record,
                10,
                None,
            ))
            .unwrap()
        };
        let current = tag("a", 4);
        let stale = tag("a", 3);
        let other = tag("b", 4);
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

    #[test]
    fn if_match_reads_quoted_tags_and_refuses_a_malformed_header_as_a_whole() {
        let current = "\"pp-1\"";
        for header in [
            "\"old,*,tag\", \"pp-1\"",
            "*",
            " * ",
            ", ,\"old\",, \"pp-1\" ,",
            "\"old\"\t,\t\"pp-1\"",
            "W/\"old\",\"pp-1\"",
            // 引用符の中で使える文字の両端（`!`・`#`・`~`）と、空のタグ、ASCII の外の文字。
            "\"!#~\", \"pp-1\"",
            "\"\", \"pp-1\"",
            "\"é\", \"pp-1\"",
        ] {
            assert!(if_match_holds(header, current), "一致する: {header}");
        }
        for header in [
            "",
            " , ,",
            "\"old,*,tag\"",
            "\"*\"",
            "\"old,pp-1,tag\"",
            // リストの中の `*` は、今のタグが並んでいても認めない。
            "*, \"pp-1\"",
            "\"pp-1\", *",
            "*, *",
            "W/\"pp-1\"",
            // 形が崩れていれば、今のタグが途中にあっても全体を不一致にする。
            "\"pp-1\", \"open",
            "\"pp-1",
            "pp-1",
            "\"pp-1\", pp-1",
            "\"pp-1\"x",
            "\"pp-1\" \"old\"",
            "\"pp-1\", W/",
            "w/\"old\", \"pp-1\"",
            // 引用符の中に使えない文字（空白・タブ・制御文字）があるタグも、崩れた形として扱う。
            "\"o ld\", \"pp-1\"",
            "\"pp-1\", \"o ld\"",
            "\" old\", \"pp-1\"",
            "\"old \", \"pp-1\"",
            "\"o\tld\", \"pp-1\"",
            "\"o\u{7f}ld\", \"pp-1\"",
            "W/\"o ld\", \"pp-1\"",
        ] {
            assert!(!if_match_holds(header, current), "一致しない: {header}");
        }
    }

    #[test]
    fn a_policy_put_reads_the_utc_offset_before_it_takes_the_store_locks() {
        let home = tempfile::tempdir().unwrap();
        let service = crate::service::checkpoints::tests::service(home.path());
        let offset_was_read = || lock(&service.attention_digest).read_offset_at().is_some();
        assert!(!offset_was_read());
        std::thread::scope(|threads| {
            // 保存先のロックを持ったままにする。時差を調べるのがロックのあとなら、PUT は時差まで進めない。
            let runtime = lock(&service.runtime);
            let inner = lock(&service.inner);
            let put = threads.spawn(|| {
                service.set_pressure_policy(
                    &Principal::human("local"),
                    &ProjectId("p".into()),
                    None,
                    SetPressurePolicyRequest::new(Mode::Observe, "k"),
                )
            });
            let start = std::time::Instant::now();
            while !offset_was_read() && start.elapsed() < std::time::Duration::from_secs(10) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let read = offset_was_read();
            drop(inner);
            drop(runtime);
            assert!(put.join().unwrap().is_err(), "企画がないので断る");
            assert!(read, "ロックを待つ前に時差を調べ終えている");
        });
    }
}
