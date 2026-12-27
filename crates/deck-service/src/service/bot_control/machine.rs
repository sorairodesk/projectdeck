//! 4状態の遷移と、確認対象・除外・被覆の判定（設計書 §2・§2.2）。純粋で、保存・時計・外部通信を使わない。
//!
//! 呼ぶ側（`ops.rs`）が、状態を読み、この関数で新しい状態を作り、版つきの1回の書き込みで保存する。
//! 書き込みに失敗すれば何も変わらないので、「確定直前の再照合」と「保存失敗時は確定しない」は、この関数が
//! 読んだ状態と書き込みの版が同じであることで成り立つ。

use deck_api::{
    BOT_PAUSE_DEFAULT_REASON, BOT_PAUSE_OVERLONG_SECS, BotControlStatus, BotExclusionView,
    BotHandoffMode, BotHandoffView, BotPhase, BotPriorBootsView, BotScope, BotUnresolvedView,
    Timestamp,
};
use serde_json::{Value, json};

use super::scope::{self, PartitionRegistry};
use super::state::{
    BotState, Exclusion, ExclusionSource, Handoff, HandoffState, Item, ItemKind, ItemStatus,
    Release,
};

/// 拒否の種類。HTTP では `Conflict`＝409、`Invalid`＝400、`Forbidden`＝403。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RejectKind {
    Conflict,
    Invalid,
    #[allow(dead_code)]
    Forbidden,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Reject {
    pub kind: RejectKind,
    pub code: &'static str,
    pub message: String,
}

impl Reject {
    pub(crate) fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind: RejectKind::Conflict,
            code,
            message: message.into(),
        }
    }

    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self {
            kind: RejectKind::Invalid,
            code: "invalid",
            message: message.into(),
        }
    }

    /// `ApiError::message` に出す文（先頭が理由コード）。
    pub(crate) fn shown(&self) -> String {
        if self.code == "invalid" {
            self.message.clone()
        } else {
            format!("{}: {}", self.code, self.message)
        }
    }
}

/// 監査1件。保存の側が時刻を付ける。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Audit(pub Value);

pub(crate) struct Ctx<'a> {
    pub now: Timestamp,
    /// 書き込む前の制御状態の版。
    pub revision: i64,
    pub actor: &'a str,
    pub origin: &'a str,
}

fn audit(event: &str, ctx: &Ctx<'_>, detail: Value) -> Audit {
    Audit(json!({
        "event": event,
        "actor": ctx.actor,
        "origin": ctx.origin,
        "revision": ctx.revision,
        "detail": detail,
    }))
}

// ---- 確認対象・被覆 ----

/// 項目を覆う、有効な個別排他（引き渡しのリースは使わない）。**被覆**であって重複ではない
/// （[`scope::covers`]）。
pub(crate) fn covering_exclusion<'a>(state: &'a BotState, item: &Item) -> Option<&'a Exclusion> {
    state
        .exclusions
        .iter()
        .filter(|e| e.active && e.source != ExclusionSource::Handoff)
        .find(|e| scope::covers(&e.scope, &item.scope))
}

fn is_past(state: &BotState, item: &Item) -> bool {
    state
        .stop_generation
        .is_some_and(|current| item.origin_generation < current)
}

/// 過去の停止世代から持ち越した項目で、被覆する個別排他が保存済みのため、後続世代の判定から外れる項目。
pub(crate) fn excluded_items(state: &BotState) -> Vec<(&Item, &Exclusion)> {
    state
        .items
        .iter()
        .filter(|item| item.status != ItemStatus::Resolved && is_past(state, item))
        .filter_map(|item| covering_exclusion(state, item).map(|e| (item, e)))
        .collect()
}

/// 今回の確認対象のうち、まだ確認が終わっていない項目。今の停止世代の項目と、排他に覆われない過去世代の
/// 項目（移行時の不整合などを含む）。永続除外はその世代の中では確認を妨げない（解消の結果だから）。
pub(crate) fn blocking_items(state: &BotState) -> Vec<&Item> {
    state
        .items
        .iter()
        .filter(|item| item.status != ItemStatus::Resolved)
        .filter(|item| {
            if is_past(state, item) {
                covering_exclusion(state, item).is_none()
            } else {
                item.kind != ItemKind::PersistentExclusion
            }
        })
        .collect()
}

/// `scope` に重なる有効な個別排他（引き渡しのリースを含む）。
pub(crate) fn conflicting_exclusion<'a>(
    state: &'a BotState,
    scope: &BotScope,
) -> Option<&'a Exclusion> {
    state
        .exclusions
        .iter()
        .filter(|e| e.active)
        .find(|e| scope::conflicts(&e.scope, scope))
}

/// 新規起動・再接続・同じ副作用の再発行を、保護範囲に対して断るべきか（Running の間）。
pub(crate) fn write_blocked<'a>(state: &'a BotState, scope: &BotScope) -> Option<&'a Exclusion> {
    conflicting_exclusion(state, scope)
}

fn exclusion_audit(state: &BotState, ctx: &Ctx<'_>) -> Vec<Audit> {
    excluded_items(state)
        .into_iter()
        .map(|(item, exclusion)| {
            audit(
                "exclusion_applied",
                ctx,
                json!({
                    "stop_generation": state.stop_generation,
                    "origin_generation": item.origin_generation,
                    "item_id": item.id,
                    "reference": item.reference,
                    "kind": item.kind,
                    "item_scope": scope::label(&item.scope),
                    "exclusion_id": exclusion.id,
                    "exclusion_scope": scope::label(&exclusion.scope),
                    "exclusion_revision": exclusion.created_revision,
                }),
            )
        })
        .collect()
}

// ---- 遷移 ----

pub(crate) struct PauseInput<'a> {
    pub reason: Option<&'a str>,
    pub note: Option<&'a str>,
    pub mode: Option<BotHandoffMode>,
    pub scopes: &'a [BotScope],
}

/// `Running → Pausing`。フェンスを先に閉じる（世代を進める）。
pub(crate) fn pause(
    state: &mut BotState,
    ctx: &Ctx<'_>,
    input: PauseInput<'_>,
    registry: &PartitionRegistry,
) -> Result<Vec<Audit>, Reject> {
    if state.phase != BotPhase::Running {
        return Err(Reject::conflict(
            "bot_pause_not_running",
            format!("今は {:?} で、Running のときだけ停止できる", state.phase),
        ));
    }
    let mode = input.mode.ok_or_else(|| {
        Reject::invalid("handoff_mode（registered か none）を明示する。省略は none に解釈しない")
    })?;
    let mut scopes: Vec<BotScope> = Vec::new();
    match mode {
        BotHandoffMode::Registered => {
            if input.scopes.is_empty() {
                return Err(Reject::invalid(
                    "registered には引き渡す範囲を1件以上登録する（未登録・空は断る）",
                ));
            }
            for requested in input.scopes {
                let normalized = scope::normalize(requested, registry)
                    .map_err(|e| Reject::invalid(e.to_string()))?;
                if !scopes.contains(&normalized) {
                    scopes.push(normalized);
                }
            }
            for wanted in &scopes {
                if let Some(held) = conflicting_exclusion(state, wanted) {
                    return Err(Reject::conflict(
                        "bot_pause_handoff_scope_held",
                        format!(
                            "{} は保護中の範囲 {}（{}）と重なる",
                            scope::label(wanted),
                            scope::label(&held.scope),
                            held.source.as_str()
                        ),
                    ));
                }
            }
        }
        BotHandoffMode::Without => {
            if !input.scopes.is_empty() {
                return Err(Reject::invalid("none は範囲を持てない"));
            }
        }
    }
    state.generation += 1;
    let stop = state.generation;
    state.phase = BotPhase::Pausing;
    state.stop_generation = Some(stop);
    state.reason = Some(
        input
            .reason
            .filter(|r| !r.trim().is_empty())
            .unwrap_or(BOT_PAUSE_DEFAULT_REASON)
            .to_string(),
    );
    state.note = input.note.map(str::to_string).filter(|n| !n.is_empty());
    state.origin = Some(ctx.origin.to_string());
    state.actor = Some(ctx.actor.to_string());
    state.since = Some(ctx.now);
    state.handoff_mode = Some(mode);
    state.blocked = None;
    state.handoffs = Vec::new();
    for wanted in scopes {
        let id = state.next_id("handoff");
        state.handoffs.push(Handoff {
            id,
            scope: wanted,
            state: HandoffState::Requested,
            stop_generation: stop,
            release: None,
        });
    }
    Ok(vec![audit(
        "pause_requested",
        ctx,
        json!({
            "stop_generation": stop,
            "mode": mode,
            "scopes": state.handoffs.iter().map(|h| scope::label(&h.scope)).collect::<Vec<_>>(),
            "reason": state.reason,
        }),
    )])
}

pub(crate) enum Finalize {
    Paused(Vec<Audit>),
    Blocked,
}

/// `Pausing → Paused` を試みる。確認対象（除外を適用した後の全件）が残っていれば `Blocked`。
pub(crate) fn try_finalize(state: &mut BotState, ctx: &Ctx<'_>) -> Finalize {
    if state.phase != BotPhase::Pausing {
        return Finalize::Blocked;
    }
    if !blocking_items(state).is_empty() {
        state.blocked = None;
        return Finalize::Blocked;
    }
    // 重複が判明したら、Paused を確定せず理由を表示する（HTTP の 409 ではない内部の遷移）。
    for handoff in &state.handoffs {
        if handoff.state == HandoffState::Requested
            && let Some(held) = state
                .exclusions
                .iter()
                .filter(|e| e.active && e.source != ExclusionSource::Handoff)
                .find(|e| scope::conflicts(&e.scope, &handoff.scope))
        {
            state.blocked = Some(format!(
                "bot_pause_handoff_scope_held: {} は {} と重なる",
                scope::label(&handoff.scope),
                scope::label(&held.scope)
            ));
            return Finalize::Blocked;
        }
    }
    let mut audits = exclusion_audit(state, ctx);
    state.blocked = None;
    state.phase = BotPhase::Paused;
    let revision = ctx.revision + 1;
    let mut leases = Vec::new();
    for handoff in &mut state.handoffs {
        if handoff.state == HandoffState::Requested {
            handoff.state = HandoffState::Active;
            leases.push((handoff.id.clone(), handoff.scope.clone()));
        }
    }
    let stop = state.stop_generation.unwrap_or(state.generation);
    for (handoff_id, handoff_scope) in leases {
        let id = state.next_id("lease");
        state.exclusions.push(Exclusion {
            id,
            scope: handoff_scope,
            origin_generation: stop,
            source: ExclusionSource::Handoff,
            item_ids: Vec::new(),
            handoff_id: Some(handoff_id),
            created_revision: revision,
            active: true,
        });
    }
    audits.push(audit(
        "paused",
        ctx,
        json!({"stop_generation": stop, "handoffs": state.handoffs.iter().map(|h| &h.id).collect::<Vec<_>>()}),
    ));
    Finalize::Paused(audits)
}

pub(crate) struct CancelInput {
    pub stop_generation: Option<u64>,
    pub confirm: bool,
}

/// `Pausing → Running`（停止取消）。取消は停止をやめる操作であり、安全確認ではない。
pub(crate) fn cancel_pause(
    state: &mut BotState,
    ctx: &Ctx<'_>,
    input: CancelInput,
) -> Result<Vec<Audit>, Reject> {
    if state.phase != BotPhase::Pausing {
        return Err(Reject::conflict(
            "bot_pause_not_running",
            "停止取消は Pausing のときだけ（Paused なら正規の解放・再開を使う）",
        ));
    }
    if input.stop_generation != state.stop_generation {
        return Err(Reject::conflict(
            "bot_pause_fenced",
            "停止世代が今の停止と違う",
        ));
    }
    if !input.confirm {
        return Err(Reject::invalid(
            "引き渡しは開始していないことの確認（confirm）が要る",
        ));
    }
    let stop = state.stop_generation.unwrap_or(state.generation);
    let leased = state
        .handoffs
        .iter()
        .any(|h| h.state == HandoffState::Active)
        || state
            .exclusions
            .iter()
            .any(|e| e.active && e.source == ExclusionSource::Handoff);
    if leased {
        return Err(Reject::conflict(
            "bot_pause_handoff_scope_held",
            "同じ停止世代の引き渡しが active か、外部リースが残っている",
        ));
    }
    // 未確定対象＝今の停止世代の未確認項目と、被覆されない過去世代の項目（移行時の不整合を含む）。
    let targets: Vec<String> = blocking_items(state).iter().map(|i| i.id.clone()).collect();
    let revision = ctx.revision + 1;
    let mut protected = Vec::new();
    for id in &targets {
        let Some(at) = state.items.iter().position(|i| &i.id == id) else {
            continue;
        };
        // 未登録・証拠なしの実行は、人の対応が要る恒久保留にする（時間切れはない）。
        if state.items[at].kind == ItemKind::Execution {
            state.items[at].kind = ItemKind::LocalHold;
            state.items[at].code = "bot_pause_manual_hold_required".into();
        }
        let item = state.items[at].clone();
        let source = match item.kind {
            ItemKind::Ledger => ExclusionSource::Ledger,
            ItemKind::PersistentExclusion => ExclusionSource::PersistentExclusion,
            ItemKind::LocalHold | ItemKind::Execution => ExclusionSource::LocalHold,
        };
        let exclusion_id = state.next_id("excl");
        state.exclusions.push(Exclusion {
            id: exclusion_id.clone(),
            scope: item.scope.clone(),
            origin_generation: stop,
            source,
            item_ids: vec![item.id.clone()],
            handoff_id: None,
            created_revision: revision,
            active: true,
        });
        protected.push(json!({
            "item_id": item.id,
            "reference": item.reference,
            "scope": scope::label(&item.scope),
            "exclusion_id": exclusion_id,
        }));
    }
    for handoff in &mut state.handoffs {
        if handoff.state == HandoffState::Requested {
            handoff.state = HandoffState::Cancelled;
        }
    }
    state.generation += 1;
    state.phase = BotPhase::Running;
    state.stop_generation = None;
    state.handoff_mode = None;
    state.blocked = None;
    Ok(vec![audit(
        "bot_pause_cancelled_by_owner",
        ctx,
        json!({"origin_generation": stop, "unconfirmed": protected}),
    )])
}

/// 引き渡し1件の解放（Deck 管理外は利用者確認）。
pub(crate) fn release_handoff(
    state: &mut BotState,
    ctx: &Ctx<'_>,
    stop_generation: Option<u64>,
    handoff_id: &str,
    released: &[BotScope],
    release: Release,
    registry: &PartitionRegistry,
) -> Result<Vec<Audit>, Reject> {
    if state.phase != BotPhase::Paused {
        return Err(Reject::conflict(
            "bot_pause_not_running",
            "引き渡しの解放は Paused のときだけ",
        ));
    }
    if stop_generation != state.stop_generation {
        return Err(Reject::conflict("bot_pause_fenced", "停止世代が違う"));
    }
    let at = state
        .handoffs
        .iter()
        .position(|h| h.id == handoff_id)
        .ok_or_else(|| Reject::invalid(format!("引き渡し {handoff_id} がない")))?;
    if state.handoffs[at].state != HandoffState::Active {
        return Err(Reject::conflict(
            "bot_pause_fenced",
            format!("引き渡し {handoff_id} は active ではない"),
        ));
    }
    // 範囲の違う記録・古い記録は解放とみなさない：登録した範囲と完全に一致する場合だけ。
    let mut normalized: Vec<BotScope> = Vec::new();
    for item in released {
        let n = scope::normalize(item, registry).map_err(|e| Reject::invalid(e.to_string()))?;
        if !normalized.contains(&n) {
            normalized.push(n);
        }
    }
    if normalized != vec![state.handoffs[at].scope.clone()] {
        return Err(Reject::conflict(
            "bot_pause_handoff_scope_held",
            "解放した範囲が登録した範囲と完全には一致しない",
        ));
    }
    state.handoffs[at].state = HandoffState::Released;
    state.handoffs[at].release = Some(release.clone());
    for e in &mut state.exclusions {
        if e.source == ExclusionSource::Handoff && e.handoff_id.as_deref() == Some(handoff_id) {
            e.active = false;
        }
    }
    Ok(vec![audit(
        "handoff_released",
        ctx,
        json!({
            "handoff_id": handoff_id,
            "scope": scope::label(&state.handoffs[at].scope),
            "kind": release.kind,
            "link": release.link,
        }),
    )])
}

/// `Paused → Resuming`。外部の解放と利用者の再開がそろう場合だけ。
pub(crate) fn begin_resume(
    state: &mut BotState,
    ctx: &Ctx<'_>,
    confirm: bool,
) -> Result<Vec<Audit>, Reject> {
    if state.phase != BotPhase::Paused {
        return Err(Reject::conflict(
            "bot_pause_not_running",
            "再開は Paused のときだけ",
        ));
    }
    check_resume(state, confirm)?;
    state.phase = BotPhase::Resuming;
    Ok(vec![audit(
        "resume_started",
        ctx,
        json!({"stop_generation": state.stop_generation}),
    )])
}

fn check_resume(state: &BotState, confirm: bool) -> Result<(), Reject> {
    match state.handoff_mode {
        Some(BotHandoffMode::Registered) => {
            // 登録した範囲は、すべて解放されるまで全体再開しない（未登録・範囲不一致は解放とみなさない）。
            if let Some(open) = state
                .handoffs
                .iter()
                .find(|h| !matches!(h.state, HandoffState::Released | HandoffState::Cancelled))
            {
                return Err(Reject::conflict(
                    "bot_pause_handoff_scope_held",
                    format!("引き渡し {} が未解放", open.id),
                ));
            }
        }
        Some(BotHandoffMode::Without) | None => {
            if !confirm {
                return Err(Reject::invalid(
                    "外部作業・引き渡しがないことの明示確認（confirm）が要る",
                ));
            }
        }
    }
    // 除外を適用したあとの確認対象に、未回収・未確認がゼロであること。
    if let Some(item) = blocking_items(state).first() {
        return Err(Reject::conflict(
            "bot_pause_handoff_unresolved",
            format!("確認対象 {}（{}）が残っている", item.id, item.code),
        ));
    }
    Ok(())
}

pub(crate) enum Resumed {
    Running(Vec<Audit>),
    BackToPaused(String),
}

/// `Resuming → Running`、または復元・照合に失敗して `Resuming → Paused`（フェンスは開けない）。
/// `restore` は、手動OFFだった機能・設定を復元できたか（停止は設定を変えないので、ふつうは成功）。
pub(crate) fn finish_resume(
    state: &mut BotState,
    ctx: &Ctx<'_>,
    restore: Result<(), String>,
) -> Resumed {
    if state.phase != BotPhase::Resuming {
        return Resumed::BackToPaused("Resuming ではない".into());
    }
    let confirm = true; // 明示確認は begin_resume の時点で済ませてある
    let failure = restore
        .err()
        .or_else(|| check_resume(state, confirm).err().map(|r| r.shown()));
    if let Some(reason) = failure {
        state.phase = BotPhase::Paused;
        state.blocked = Some(reason.clone());
        return Resumed::BackToPaused(reason);
    }
    let audits = exclusion_audit(state, ctx);
    let stop = state.stop_generation;
    for e in &mut state.exclusions {
        if e.source == ExclusionSource::Handoff {
            e.active = false;
        }
    }
    state.handoffs.clear();
    state.generation += 1;
    state.phase = BotPhase::Running;
    state.stop_generation = None;
    state.handoff_mode = None;
    state.blocked = None;
    let mut all = audits;
    all.push(audit(
        "resumed",
        ctx,
        json!({"stop_generation": stop, "generation": state.generation}),
    ));
    Resumed::Running(all)
}

// ---- 項目・排他 ----

/// 項目を足す（同じ `reference` の未解決項目があれば、新しい項目は作らない）。
pub(crate) fn add_item(state: &mut BotState, mut item: Item) -> String {
    if let Some(existing) = state.items.iter().find(|i| {
        i.reference == item.reference && i.kind == item.kind && i.status != ItemStatus::Resolved
    }) {
        return existing.id.clone();
    }
    item.id = state.next_id("item");
    let id = item.id.clone();
    state.items.push(item);
    id
}

/// 項目を解消する。守っていた排他は、守る項目がすべて解消されたときに失効する（読取り専用で終結した
/// 項目が残る間は失効しない）。
pub(crate) fn resolve_item(state: &mut BotState, item_id: &str) {
    if let Some(item) = state.items.iter_mut().find(|i| i.id == item_id) {
        item.status = ItemStatus::Resolved;
    }
    let resolved: Vec<String> = state
        .items
        .iter()
        .filter(|i| i.status == ItemStatus::Resolved)
        .map(|i| i.id.clone())
        .collect();
    for e in &mut state.exclusions {
        if e.active
            && e.source != ExclusionSource::Handoff
            && e.item_ids.iter().any(|id| id == item_id)
            && e.item_ids.iter().all(|id| resolved.contains(id))
        {
            e.active = false;
        }
    }
}

/// 永続除外の項目と排他を同じ書き込みで足す。範囲は `repo_all`／`instance_all`（§2.2）。
pub(crate) fn add_persistent_exclusion(
    state: &mut BotState,
    ctx: &Ctx<'_>,
    repo: Option<&str>,
    reference: &str,
    detail: &str,
    code: &str,
    stop: u64,
) -> String {
    let scope = scope::item_scope(repo);
    let id = add_item(
        state,
        Item {
            id: String::new(),
            kind: ItemKind::PersistentExclusion,
            scope: scope.clone(),
            origin_generation: stop,
            status: ItemStatus::Open,
            code: code.into(),
            detail: detail.into(),
            reference: reference.into(),
            service_boot: None,
            outside: false,
            created_at: ctx.now,
        },
    );
    let exclusion_id = state.next_id("excl");
    state.exclusions.push(Exclusion {
        id: exclusion_id,
        scope,
        origin_generation: stop,
        source: ExclusionSource::PersistentExclusion,
        item_ids: vec![id.clone()],
        handoff_id: None,
        created_revision: ctx.revision + 1,
        active: true,
    });
    id
}

// ---- 表示 ----

pub(crate) fn status(state: &BotState, revision: i64, now: Timestamp) -> BotControlStatus {
    let has_open = state.items.iter().any(|i| i.status != ItemStatus::Resolved);
    let blocking: Vec<&str> = blocking_items(state)
        .iter()
        .map(|i| i.id.as_str())
        .collect();
    let paused_long = matches!(
        state.phase,
        BotPhase::Pausing | BotPhase::Paused | BotPhase::Resuming
    ) && state
        .since
        .is_some_and(|since| now.unix_secs() - since.unix_secs() >= BOT_PAUSE_OVERLONG_SECS);
    let external_work_ready = state.phase == BotPhase::Paused
        && state.handoff_mode == Some(BotHandoffMode::Registered)
        && state
            .handoffs
            .iter()
            .any(|h| h.state == HandoffState::Active)
        && !state
            .handoffs
            .iter()
            .any(|h| h.state == HandoffState::Requested);
    let mut conditions: Vec<String> = Vec::new();
    match state.phase {
        BotPhase::Running => {
            if has_open {
                conditions.push("resolve_unconfirmed_items".into());
            }
        }
        BotPhase::Pausing => {
            for item in blocking_items(state) {
                if !conditions.contains(&item.code) {
                    conditions.push(item.code.clone());
                }
            }
            if let Some(blocked) = &state.blocked {
                conditions.push(blocked.clone());
            }
            conditions.push("cancel_pause".into());
        }
        BotPhase::Paused => {
            for h in state
                .handoffs
                .iter()
                .filter(|h| h.state == HandoffState::Active)
            {
                conditions.push(format!("release_handoff:{}", h.id));
            }
            conditions.push("resume".into());
            if let Some(blocked) = &state.blocked {
                conditions.push(blocked.clone());
            }
        }
        BotPhase::Resuming => conditions.push("resume_confirming".into()),
    }
    BotControlStatus {
        phase: state.phase,
        revision,
        generation: state.generation,
        reason: state.reason.clone(),
        note: state.note.clone(),
        origin: state.origin.clone(),
        actor: state.actor.clone(),
        since: state.since,
        handoff_mode: state.handoff_mode,
        handoffs: state
            .handoffs
            .iter()
            .map(|h| BotHandoffView {
                handoff_id: h.id.clone(),
                scope: h.scope.clone(),
                state: h.state.as_str().into(),
            })
            .collect(),
        unresolved: state
            .items
            .iter()
            .filter(|i| i.status != ItemStatus::Resolved)
            .map(|i| BotUnresolvedView {
                code: if i.status == ItemStatus::RetiredReadOnly {
                    "bot_pause_retired_read_only".into()
                } else {
                    i.code.clone()
                },
                target: i.reference.clone(),
                scope: i.scope.clone(),
                detail: i.detail.clone(),
                item_id: Some(i.id.clone()),
                origin_generation: Some(i.origin_generation),
                blocks_pause: (state.phase == BotPhase::Pausing)
                    .then(|| blocking.contains(&i.id.as_str())),
                sessions: vec![],
                outside: vec![],
                closing: None,
            })
            .collect(),
        exclusions: state
            .exclusions
            .iter()
            .filter(|e| e.active)
            .map(|e| BotExclusionView {
                exclusion_id: e.id.clone(),
                scope: e.scope.clone(),
                origin_generation: e.origin_generation,
                source: e.source.as_str().into(),
            })
            .collect(),
        conditions,
        prior_boots: state
            .prior_boots
            .filter(|_| state.phase != BotPhase::Running)
            .map(|seen| BotPriorBootsView {
                ended: seen.ended,
                unknown: seen.unknown,
                detail: if seen.unknown > 0 {
                    format!(
                        "過去の起動 {} 件は確かめていない（この版より前か、別のホストの記録）",
                        seen.unknown
                    )
                } else if state.phase == BotPhase::Pausing {
                    "過去の起動を確かめている".into()
                } else {
                    "過去の起動まで確かめた".into()
                },
            }),
        // 台帳から作る（`bot_status_of`）。
        withdrawn: Vec::new(),
        late_auto_merge: Vec::new(),
        // マージキューの覚えから作る（`bot_status_of`）。
        not_withdrawn: Vec::new(),
        external_work_ready,
        cancelled_unconfirmed: state.phase == BotPhase::Running && has_open,
        overlong: paused_long,
        checked_at: now,
        // 要求の相手で決まるので、HTTP の口が付ける。
        read_only: None,
    }
}

#[cfg(test)]
mod tests {
    use deck_api::BotScopeKind;

    use super::*;
    use crate::service::bot_control::scope::{instance_all, item_scope, repo_all};

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_796_117_400 + secs).unwrap()
    }

    fn ctx(revision: i64) -> Ctx<'static> {
        Ctx {
            now: at(0),
            revision,
            actor: "owner",
            origin: "web",
        }
    }

    fn registry() -> PartitionRegistry {
        PartitionRegistry::new([("example/a".to_string(), vec!["docs".to_string()])])
    }

    fn partition(repo: &str, id: &str) -> BotScope {
        BotScope {
            kind: BotScopeKind::Partition,
            repo: Some(repo.into()),
            partition: Some(id.into()),
        }
    }

    fn registered(scopes: &[BotScope]) -> PauseInput<'_> {
        PauseInput {
            reason: None,
            note: None,
            mode: Some(BotHandoffMode::Registered),
            scopes,
        }
    }

    fn none() -> PauseInput<'static> {
        PauseInput {
            reason: Some("maintenance"),
            note: Some("メモ"),
            mode: Some(BotHandoffMode::Without),
            scopes: &[],
        }
    }

    fn item(kind: ItemKind, scope: BotScope, generation: u64, reference: &str) -> Item {
        Item {
            id: String::new(),
            kind,
            scope,
            origin_generation: generation,
            status: ItemStatus::Open,
            code: match kind {
                ItemKind::Execution => "bot_pause_stop_registration_missing",
                ItemKind::Ledger => "bot_pause_handoff_unresolved",
                ItemKind::PersistentExclusion => "bot_pause_handoff_unresolved",
                ItemKind::LocalHold => "bot_pause_manual_hold_required",
            }
            .into(),
            detail: "証拠が足りない".into(),
            reference: reference.into(),
            service_boot: None,
            outside: false,
            created_at: at(0),
        }
    }

    fn paused_state(scopes: &[BotScope]) -> BotState {
        let mut state = BotState::default();
        pause(&mut state, &ctx(0), registered(scopes), &registry()).unwrap();
        assert!(matches!(
            try_finalize(&mut state, &ctx(1)),
            Finalize::Paused(_)
        ));
        state
    }

    #[test]
    fn pause_requires_an_explicit_mode_and_scopes() {
        let reg = registry();
        let mut state = BotState::default();
        // 省略は none に解釈しない。
        let missing = PauseInput {
            reason: None,
            note: None,
            mode: None,
            scopes: &[],
        };
        assert_eq!(
            pause(&mut state, &ctx(0), missing, &reg).unwrap_err().kind,
            RejectKind::Invalid
        );
        // registered の空集合は断る。
        assert!(pause(&mut state, &ctx(0), registered(&[]), &reg).is_err());
        // none は範囲を持てない。
        let bad = PauseInput {
            mode: Some(BotHandoffMode::Without),
            scopes: &[repo_all("example/a")],
            ..none()
        };
        assert!(pause(&mut state, &ctx(0), bad, &reg).is_err());
        // どれも状態を変えない。
        assert_eq!(state, BotState::default());
    }

    #[test]
    fn pause_closes_the_fence_with_a_new_generation_and_defaults_the_reason() {
        let mut state = BotState::default();
        let scopes = [
            partition("Example/A", "docs"),
            partition("example/a", "nope"),
        ];
        let audits = pause(&mut state, &ctx(0), registered(&scopes), &registry()).unwrap();
        assert_eq!(audits.len(), 1);
        assert_eq!(state.phase, BotPhase::Pausing);
        assert_eq!((state.generation, state.stop_generation), (1, Some(1)));
        assert_eq!(state.reason.as_deref(), Some(BOT_PAUSE_DEFAULT_REASON));
        // 登録済みの区画はそのまま、未登録の区画は repo_all に広がる。
        assert_eq!(state.handoffs.len(), 2);
        assert_eq!(state.handoffs[0].scope, partition("example/a", "docs"));
        assert_eq!(state.handoffs[1].scope, repo_all("example/a"));
        assert!(
            state
                .handoffs
                .iter()
                .all(|h| h.state == HandoffState::Requested)
        );
        // Pausing の間は、外部作業開始可を出さない。
        let shown = status(&state, 1, at(1));
        assert!(!shown.external_work_ready);
        // 2回目の停止は Running のときだけ。
        assert_eq!(
            pause(&mut state, &ctx(1), none(), &registry())
                .unwrap_err()
                .code,
            "bot_pause_not_running"
        );
    }

    #[test]
    fn registered_becomes_ready_only_after_paused_with_active_handoffs() {
        let scopes = [repo_all("example/a")];
        let state = paused_state(&scopes);
        assert_eq!(state.phase, BotPhase::Paused);
        assert!(
            state
                .handoffs
                .iter()
                .all(|h| h.state == HandoffState::Active)
        );
        // active なリースが、同じ取引で保存されている。
        assert_eq!(
            state
                .exclusions
                .iter()
                .filter(|e| e.active && e.source == ExclusionSource::Handoff)
                .count(),
            1
        );
        assert!(status(&state, 2, at(1)).external_work_ready);
    }

    #[test]
    fn none_mode_never_shows_external_work_ready() {
        let mut state = BotState::default();
        pause(&mut state, &ctx(0), none(), &registry()).unwrap();
        assert!(matches!(
            try_finalize(&mut state, &ctx(1)),
            Finalize::Paused(_)
        ));
        assert!(state.handoffs.is_empty());
        assert!(!status(&state, 2, at(1)).external_work_ready);
    }

    #[test]
    fn open_items_keep_pausing() {
        let mut state = BotState::default();
        pause(&mut state, &ctx(0), none(), &registry()).unwrap();
        let id = add_item(
            &mut state,
            item(ItemKind::Execution, instance_all(), 1, "exec-1"),
        );
        assert!(matches!(
            try_finalize(&mut state, &ctx(1)),
            Finalize::Blocked
        ));
        assert_eq!(state.phase, BotPhase::Pausing);
        // 同じ参照の未解決項目は重複して作らない。
        assert_eq!(
            add_item(
                &mut state,
                item(ItemKind::Execution, instance_all(), 1, "exec-1")
            ),
            id
        );
        resolve_item(&mut state, &id);
        assert!(matches!(
            try_finalize(&mut state, &ctx(1)),
            Finalize::Paused(_)
        ));
    }

    #[test]
    fn cancel_requires_confirmation_generation_and_no_lease() {
        let mut state = BotState::default();
        pause(&mut state, &ctx(0), none(), &registry()).unwrap();
        let wrong = CancelInput {
            stop_generation: Some(9),
            confirm: true,
        };
        assert_eq!(
            cancel_pause(&mut state, &ctx(1), wrong).unwrap_err().code,
            "bot_pause_fenced"
        );
        let unconfirmed = CancelInput {
            stop_generation: Some(1),
            confirm: false,
        };
        assert!(cancel_pause(&mut state, &ctx(1), unconfirmed).is_err());
        assert_eq!(state.phase, BotPhase::Pausing);
        // 外部リースが残っていれば 409。
        state.exclusions.push(Exclusion {
            id: "lease".into(),
            scope: repo_all("example/a"),
            origin_generation: 1,
            source: ExclusionSource::Handoff,
            item_ids: vec![],
            handoff_id: Some("h".into()),
            created_revision: 1,
            active: true,
        });
        let ok = CancelInput {
            stop_generation: Some(1),
            confirm: true,
        };
        assert_eq!(
            cancel_pause(&mut state, &ctx(1), ok).unwrap_err().code,
            "bot_pause_handoff_scope_held"
        );
    }

    #[test]
    fn cancel_protects_unconfirmed_targets_and_opens_a_new_generation() {
        let mut state = BotState::default();
        pause(
            &mut state,
            &ctx(0),
            registered(&[repo_all("example/b")]),
            &registry(),
        )
        .unwrap();
        add_item(
            &mut state,
            item(ItemKind::Execution, repo_all("example/a"), 1, "exec-1"),
        );
        add_item(
            &mut state,
            item(ItemKind::Ledger, item_scope(Some("example/a")), 1, "op-1"),
        );
        let audits = cancel_pause(
            &mut state,
            &ctx(1),
            CancelInput {
                stop_generation: Some(1),
                confirm: true,
            },
        )
        .unwrap();
        assert_eq!(audits[0].0["event"], "bot_pause_cancelled_by_owner");
        assert_eq!(state.phase, BotPhase::Running);
        assert_eq!(state.generation, 2, "新しい稼働世代でフェンスを開く");
        assert_eq!(state.handoffs[0].state, HandoffState::Cancelled);
        // 未登録の実行は恒久保留に、台帳項目は台帳の排他になる。
        let hold = state
            .items
            .iter()
            .find(|i| i.reference == "exec-1")
            .unwrap();
        assert_eq!(
            (hold.kind, hold.code.as_str()),
            (ItemKind::LocalHold, "bot_pause_manual_hold_required")
        );
        assert_eq!(state.exclusions.iter().filter(|e| e.active).count(), 2);
        // Running でも「停止取消済み・対象は未確認」。外部作業可とは表示しない。
        let shown = status(&state, 2, at(1));
        assert!(shown.cancelled_unconfirmed && !shown.external_work_ready);
        // 保護範囲への新規書込みは個別の排他で拒否し、非競合な範囲は通る。
        assert!(write_blocked(&state, &repo_all("example/a")).is_some());
        assert!(write_blocked(&state, &partition("example/a", "docs")).is_some());
        assert!(write_blocked(&state, &repo_all("example/b")).is_none());
    }

    /// W／W′：過去世代の保護済み残件は、被覆する排他が保存済みなら後続世代の判定から外れる。
    fn cancelled_with_repo_a_item(kind: ItemKind) -> BotState {
        let mut state = BotState::default();
        pause(&mut state, &ctx(0), none(), &registry()).unwrap();
        let scope = match kind {
            ItemKind::Ledger | ItemKind::PersistentExclusion => item_scope(Some("example/a")),
            _ => repo_all("example/a"),
        };
        if kind == ItemKind::PersistentExclusion {
            // 永続除外は、項目と被覆する排他が同じ書き込みで保存される（§2.2）。
            add_persistent_exclusion(
                &mut state,
                &ctx(0),
                Some("example/a"),
                "held-1",
                "run 履歴の期限切れ",
                "bot_pause_persistent_exclusion",
                1,
            );
        } else {
            add_item(&mut state, item(kind, scope, 1, "held-1"));
        }
        cancel_pause(
            &mut state,
            &ctx(1),
            CancelInput {
                stop_generation: Some(1),
                confirm: true,
            },
        )
        .unwrap();
        state
    }

    #[test]
    fn covered_past_items_do_not_block_later_generations() {
        for kind in [
            ItemKind::LocalHold,
            ItemKind::Ledger,
            ItemKind::PersistentExclusion,
        ] {
            let mut state = cancelled_with_repo_a_item(kind);
            // repo B の registered はそのまま Paused に達し、B だけ開始可。
            let scopes = [repo_all("example/b")];
            pause(&mut state, &ctx(2), registered(&scopes), &registry()).unwrap();
            match try_finalize(&mut state, &ctx(3)) {
                Finalize::Paused(audits) => {
                    // 除外した元の停止世代・後続世代・保留ID・排他ID・範囲・版を監査に残す。
                    let applied: Vec<_> = audits
                        .iter()
                        .filter(|a| a.0["event"] == "exclusion_applied")
                        .collect();
                    assert_eq!(applied.len(), 1, "{kind:?}");
                    let detail = &applied[0].0["detail"];
                    assert_eq!(detail["origin_generation"], 1);
                    assert_eq!(detail["stop_generation"], 3);
                    assert_eq!(detail["reference"], "held-1");
                    assert!(detail["exclusion_id"].is_string());
                    assert!(detail["exclusion_revision"].is_number());
                }
                Finalize::Blocked => panic!("{kind:?} は被覆されているので除外される"),
            }
            assert!(status(&state, 4, at(1)).external_work_ready);
            // 排他は維持され、除外は照合の免除にすぎない（回収済みの認定ではない）。
            assert!(
                state
                    .items
                    .iter()
                    .any(|i| i.reference == "held-1" && i.status == ItemStatus::Open)
            );
        }
    }

    #[test]
    fn none_resume_is_allowed_with_only_covered_items() {
        let mut state = cancelled_with_repo_a_item(ItemKind::Ledger);
        pause(&mut state, &ctx(2), none(), &registry()).unwrap();
        assert!(matches!(
            try_finalize(&mut state, &ctx(3)),
            Finalize::Paused(_)
        ));
        // 外部作業がないことの明示確認がなければ再開しない。
        assert!(begin_resume(&mut state, &ctx(4), false).is_err());
        begin_resume(&mut state, &ctx(4), true).unwrap();
        match finish_resume(&mut state, &ctx(5), Ok(())) {
            Resumed::Running(audits) => {
                assert!(audits.iter().any(|a| a.0["event"] == "exclusion_applied"));
            }
            Resumed::BackToPaused(why) => panic!("{why}"),
        }
        assert_eq!(state.phase, BotPhase::Running);
        // 排他は残り、repo A への新規書込みは拒否のまま。
        assert!(write_blocked(&state, &repo_all("example/a")).is_some());
    }

    #[test]
    fn registered_resume_also_audits_exclusions() {
        let mut state = cancelled_with_repo_a_item(ItemKind::LocalHold);
        let scopes = [repo_all("example/b")];
        pause(&mut state, &ctx(2), registered(&scopes), &registry()).unwrap();
        assert!(matches!(
            try_finalize(&mut state, &ctx(3)),
            Finalize::Paused(_)
        ));
        let handoff = state.handoffs[0].id.clone();
        let release = Release {
            actor: "owner".into(),
            at: at(1),
            link: None,
            evidence_ref: None,
            kind: "user_confirmed".into(),
        };
        release_handoff(
            &mut state,
            &ctx(4),
            Some(3),
            &handoff,
            &scopes,
            release,
            &registry(),
        )
        .unwrap();
        begin_resume(&mut state, &ctx(5), false).unwrap();
        let Resumed::Running(audits) = finish_resume(&mut state, &ctx(6), Ok(())) else {
            panic!("再開できる");
        };
        assert!(audits.iter().any(|a| a.0["event"] == "exclusion_applied"));
    }

    /// V（負例）：同じ repo の区画排他だけでは、過去世代の台帳項目は除外されない。
    #[test]
    fn partition_only_exclusion_does_not_exclude_a_ledger_item() {
        let mut state = BotState::default();
        pause(&mut state, &ctx(0), none(), &registry()).unwrap();
        add_item(
            &mut state,
            item(ItemKind::Ledger, item_scope(Some("example/a")), 1, "op-1"),
        );
        cancel_pause(
            &mut state,
            &ctx(1),
            CancelInput {
                stop_generation: Some(1),
                confirm: true,
            },
        )
        .unwrap();
        // 台帳項目の排他を、元の作業区画だけの排他に差し替える（移行時の不整合を想定）。
        for e in &mut state.exclusions {
            e.scope = partition("example/a", "docs");
        }
        for scopes in [
            vec![repo_all("example/a")], // 同じ repo の別区画
            vec![repo_all("example/b")], // 別 repo
        ] {
            let mut next = state.clone();
            // repo A の registered は、区画排他と重なるので受付時に 409。repo B は受け付けるが、台帳項目が残る。
            let accepted = pause(&mut next, &ctx(2), registered(&scopes), &registry());
            if scopes[0].repo.as_deref() == Some("example/a") {
                assert_eq!(accepted.unwrap_err().code, "bot_pause_handoff_scope_held");
                continue;
            }
            accepted.unwrap();
            assert!(matches!(
                try_finalize(&mut next, &ctx(3)),
                Finalize::Blocked
            ));
            assert_eq!(next.phase, BotPhase::Pausing, "Paused に達しない");
            assert!(
                next.handoffs
                    .iter()
                    .all(|h| h.state == HandoffState::Requested),
                "handoff は active にならない"
            );
            assert!(!status(&next, 4, at(1)).external_work_ready);
        }
        // 別 repo の repo_all の排他も被覆にならない。
        for e in &mut state.exclusions {
            e.scope = repo_all("example/b");
        }
        let mut next = state.clone();
        pause(&mut next, &ctx(2), none(), &registry()).unwrap();
        assert!(matches!(
            try_finalize(&mut next, &ctx(3)),
            Finalize::Blocked
        ));
    }

    #[test]
    fn unknown_repo_ledger_item_needs_instance_all() {
        let mut state = BotState::default();
        pause(&mut state, &ctx(0), none(), &registry()).unwrap();
        add_item(
            &mut state,
            item(ItemKind::Ledger, item_scope(None), 1, "op-x"),
        );
        cancel_pause(
            &mut state,
            &ctx(1),
            CancelInput {
                stop_generation: Some(1),
                confirm: true,
            },
        )
        .unwrap();
        assert_eq!(state.exclusions[0].scope, instance_all());
        // repo_all に差し替えると覆えない。
        let mut weak = state.clone();
        weak.exclusions[0].scope = repo_all("example/a");
        pause(&mut weak, &ctx(2), none(), &registry()).unwrap();
        assert!(matches!(
            try_finalize(&mut weak, &ctx(3)),
            Finalize::Blocked
        ));
        // instance_all なら覆い、registered は全 repo で受付時 409。
        let mut ok = state.clone();
        assert_eq!(
            pause(
                &mut ok,
                &ctx(2),
                registered(&[repo_all("example/zzz")]),
                &registry()
            )
            .unwrap_err()
            .code,
            "bot_pause_handoff_scope_held"
        );
        pause(&mut ok, &ctx(2), none(), &registry()).unwrap();
        assert!(matches!(
            try_finalize(&mut ok, &ctx(3)),
            Finalize::Paused(_)
        ));
    }

    #[test]
    fn missing_exclusion_blocks_and_repair_path_covers_uncovered_past_items() {
        // 排他の欠落（移行時の不整合）：過去世代の項目は除外されず、今回の確認対象になる。
        let mut state = cancelled_with_repo_a_item(ItemKind::Ledger);
        state.exclusions.clear();
        pause(&mut state, &ctx(2), none(), &registry()).unwrap();
        assert!(matches!(
            try_finalize(&mut state, &ctx(3)),
            Finalize::Blocked
        ));
        // 停止取消は、被覆されない過去世代の項目にも排他を作り直す（修復経路）。
        cancel_pause(
            &mut state,
            &ctx(3),
            CancelInput {
                stop_generation: Some(3),
                confirm: true,
            },
        )
        .unwrap();
        assert_eq!(state.exclusions.iter().filter(|e| e.active).count(), 1);
        assert!(write_blocked(&state, &repo_all("example/a")).is_some());
    }

    #[test]
    fn current_generation_items_are_never_excluded() {
        let mut state = cancelled_with_repo_a_item(ItemKind::Ledger);
        pause(&mut state, &ctx(2), none(), &registry()).unwrap();
        // 今の停止世代で生まれた項目は、同じ範囲を覆う排他があっても除外しない。
        add_item(
            &mut state,
            item(ItemKind::Ledger, item_scope(Some("example/a")), 3, "op-new"),
        );
        assert!(matches!(
            try_finalize(&mut state, &ctx(3)),
            Finalize::Blocked
        ));
        assert_eq!(blocking_items(&state).len(), 1);
    }

    #[test]
    fn registered_release_and_resume_follow_the_handoff_states() {
        let scopes = [repo_all("example/a"), partition("example/b", "x")];
        let mut state = paused_state(&scopes);
        let first = state.handoffs[0].id.clone();
        let release = || Release {
            actor: "owner".into(),
            at: at(1),
            link: Some("https://example.com/pr/1".into()),
            evidence_ref: None,
            kind: "user_confirmed".into(),
        };
        // 未解放があれば再開できない。
        assert_eq!(
            begin_resume(&mut state, &ctx(2), true).unwrap_err().code,
            "bot_pause_handoff_scope_held"
        );
        // 範囲が違う・世代が違う解放は受けない。
        assert!(
            release_handoff(
                &mut state,
                &ctx(2),
                Some(1),
                &first,
                &[repo_all("example/zzz")],
                release(),
                &registry()
            )
            .is_err()
        );
        assert!(
            release_handoff(
                &mut state,
                &ctx(2),
                Some(99),
                &first,
                &scopes[..1],
                release(),
                &registry()
            )
            .is_err()
        );
        release_handoff(
            &mut state,
            &ctx(2),
            Some(1),
            &first,
            &scopes[..1],
            release(),
            &registry(),
        )
        .unwrap();
        // 同じ解放の2回目は active ではないので断る。
        assert!(
            release_handoff(
                &mut state,
                &ctx(3),
                Some(1),
                &first,
                &scopes[..1],
                release(),
                &registry()
            )
            .is_err()
        );
        assert!(
            begin_resume(&mut state, &ctx(3), false).is_err(),
            "1件だけの解放では全体再開しない"
        );
        let second = state.handoffs[1].id.clone();
        // 登録外の区画は repo_all に広がるので、登録した範囲と同じ正規形で解放する。
        release_handoff(
            &mut state,
            &ctx(4),
            Some(1),
            &second,
            &scopes[1..],
            release(),
            &registry(),
        )
        .unwrap();
        begin_resume(&mut state, &ctx(5), false).unwrap();
        assert_eq!(state.phase, BotPhase::Resuming);
        assert!(matches!(
            finish_resume(&mut state, &ctx(6), Ok(())),
            Resumed::Running(_)
        ));
        assert_eq!(state.phase, BotPhase::Running);
        assert_eq!(state.generation, 2);
        assert!(state.exclusions.iter().all(|e| !e.active));
    }

    #[test]
    fn failed_restore_goes_back_to_paused_without_opening_the_fence() {
        let mut state = BotState::default();
        pause(&mut state, &ctx(0), none(), &registry()).unwrap();
        assert!(matches!(
            try_finalize(&mut state, &ctx(1)),
            Finalize::Paused(_)
        ));
        begin_resume(&mut state, &ctx(2), true).unwrap();
        let generation = state.generation;
        let Resumed::BackToPaused(why) =
            finish_resume(&mut state, &ctx(3), Err("復元に失敗".into()))
        else {
            panic!("開けない");
        };
        assert_eq!(why, "復元に失敗");
        assert_eq!(
            (state.phase, state.generation),
            (BotPhase::Paused, generation)
        );
        assert_eq!(state.blocked.as_deref(), Some("復元に失敗"));
        // 新しい残件が現れたときも、フェンスは開けない。
        begin_resume(&mut state, &ctx(4), true).unwrap();
        add_item(
            &mut state,
            item(ItemKind::Ledger, instance_all(), 1, "op-late"),
        );
        assert!(matches!(
            finish_resume(&mut state, &ctx(5), Ok(())),
            Resumed::BackToPaused(_)
        ));
        assert_eq!(state.phase, BotPhase::Paused);
    }

    #[test]
    fn retired_read_only_keeps_its_exclusion_and_is_terminal() {
        let mut state = cancelled_with_repo_a_item(ItemKind::LocalHold);
        let id = state.items[0].id.clone();
        state.items[0].status = ItemStatus::RetiredReadOnly;
        // 終結しても排他は失効しない。
        resolve_unrelated(&mut state);
        assert!(
            state
                .exclusions
                .iter()
                .any(|e| e.active && e.item_ids.contains(&id))
        );
        assert!(write_blocked(&state, &repo_all("example/a")).is_some());
        let shown = status(&state, 3, at(1));
        assert_eq!(shown.unresolved[0].code, "bot_pause_retired_read_only");
    }

    fn resolve_unrelated(state: &mut BotState) {
        resolve_item(state, "item-nonexistent");
    }

    #[test]
    fn resolving_the_last_item_releases_its_exclusion() {
        let mut state = cancelled_with_repo_a_item(ItemKind::Ledger);
        let id = state.items[0].id.clone();
        assert!(write_blocked(&state, &repo_all("example/a")).is_some());
        resolve_item(&mut state, &id);
        assert!(write_blocked(&state, &repo_all("example/a")).is_none());
        assert!(!status(&state, 3, at(1)).cancelled_unconfirmed);
    }

    #[test]
    fn long_pause_is_only_a_warning() {
        let mut state = BotState::default();
        pause(&mut state, &ctx(0), none(), &registry()).unwrap();
        assert!(!status(&state, 1, at(BOT_PAUSE_OVERLONG_SECS - 1)).overlong);
        let shown = status(&state, 1, at(BOT_PAUSE_OVERLONG_SECS));
        assert!(shown.overlong);
        assert_eq!(shown.phase, BotPhase::Pausing, "自動再開・自動取消はしない");
    }

    /// 前の停止を取り消して残った保護に覆われた項目は、次の停止を妨げない。妨げるかを項目ごとに出す。
    #[test]
    fn the_status_tells_which_items_keep_the_stop_open() {
        let blocks = |state: &BotState| -> Vec<Option<bool>> {
            let shown = status(state, 1, at(0));
            shown.unresolved.iter().map(|u| u.blocks_pause).collect()
        };
        let mut state = BotState::default();
        pause(&mut state, &ctx(1), none(), &registry()).unwrap();
        let stop = state.generation;
        add_item(
            &mut state,
            item(ItemKind::Execution, repo_all("example/a"), stop, "run-1"),
        );
        assert_eq!(blocks(&state), [Some(true)]);
        let cancel = CancelInput {
            stop_generation: Some(stop),
            confirm: true,
        };
        cancel_pause(&mut state, &ctx(2), cancel).unwrap();
        assert_eq!(blocks(&state), [None], "動いている間は付けない");

        pause(&mut state, &ctx(3), none(), &registry()).unwrap();
        let stop = state.generation;
        add_item(
            &mut state,
            item(ItemKind::Ledger, instance_all(), stop, "op-1"),
        );
        assert_eq!(blocks(&state), [Some(false), Some(true)]);
    }
}
