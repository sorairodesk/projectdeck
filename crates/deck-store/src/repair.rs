//! 整合性の監査（[`crate::audit_database`]）で見つけたものを直す（#242 の④）。
//!
//! 直すかは利用者が判断待ちで決め、deck-service が答えを受けてから、今の保存先の状態でこの計画を作り、
//! 出来事（[`DeckEvent`]）を1つのトランザクションで記録する。出来事で直すので、版（`rev`）と出来事の記録と
//! 状態がずれず、画面にもいつもの道で届く。
//!
//! - 計画は今の状態から作り直す。答えたあとで直っていた行（相手が戻った紐づけ、閉じた判断待ちなど）は
//!   直さない。
//! - 直すもの（[`REPAIRABLE`]）：
//!   - 参照切れの紐づけ → 紐づけを外す（`BindingRemoved`）。
//!   - セッションか作業がない、開いた判断待ち → 取り下げて閉じる（権限の確認は断って閉じる）。
//!   - 終わったセッションの、開いたままの権限の確認 → 断って閉じる。
//!   - 企画がない Track → しまう（`archived_at`）。つなぎ直す先の企画は保存に手がかりがないので決めない。
//!     しまった Track は、`archived_at` を外せば戻る。
//! - 直さないもの：
//!   - SQLite の壊れ（[`RESTORE_ONLY`]）。出来事では直せないので、サービスを止めてバックアップから戻す
//!     手順を知らせるだけ。
//!   - 企画がない作業とスレッド、セッションがない発言とスレッドの会話。作業とスレッドは企画が名前の一部
//!     で、つなぎ直す出来事もしまう出来事もない。発言とスレッドの会話の行を消すと、その版の出来事を
//!     読み直せなくなる（`events_since` は行から出来事を組み立て直す）ので消さない。どれも残しても
//!     画面には出ない。

use std::collections::{BTreeMap, HashSet};

use deck_api::*;

use crate::StoredState;

/// 直せる項目（監査の項目の `id`）。
pub const REPAIRABLE: &[&str] = &[
    "binding_without_session",
    "binding_without_target",
    "open_attention_without_session",
    "open_attention_without_work",
    "open_permission_on_ended_session",
    "track_without_project",
];

/// 直さず、バックアップから戻す手順を知らせるだけの項目（SQLite の壊れ）。
pub const RESTORE_ONLY: &[&str] = &["sqlite_integrity", "sqlite_foreign_keys"];

/// 取り下げた判断待ちと断った権限の確認に添える理由。
pub const REPAIR_REASON: &str = "整合性の監査で、利用者が賛成した直す案に従って閉じた";

/// 直す計画。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RepairPlan {
    /// 記録する出来事。
    pub events: Vec<DeckEvent>,
    /// 項目ごとの直した数。選んだ項目は 0 でも入る（調べ直したら直っていた）。
    pub fixed: BTreeMap<&'static str, u64>,
}

fn known_id(id: &str) -> Option<&'static str> {
    REPAIRABLE.iter().copied().find(|known| *known == id)
}

/// 今の状態 `state` から、選んだ項目 `checks` を直す計画を作る。直せない項目と知らない項目は飛ばす。
/// 同じ紐づけや判断待ちが2つの項目に当てはまるときは、[`REPAIRABLE`] の順で先の項目で1回だけ直す。
pub fn plan_repair(state: &StoredState, checks: &[&str], at: Timestamp) -> RepairPlan {
    let chosen: HashSet<&'static str> = checks.iter().filter_map(|id| known_id(id)).collect();
    let mut plan = RepairPlan::default();
    for id in REPAIRABLE {
        if chosen.contains(id) {
            plan.fixed.insert(id, 0);
        }
    }
    let count = |plan: &mut RepairPlan, id: &'static str| {
        *plan.fixed.entry(id).or_insert(0) += 1;
    };
    let projects: HashSet<&ProjectId> = state.projects.iter().map(|p| &p.id).collect();
    let works: HashSet<&WorkRef> = state.works.iter().map(|w| &w.work).collect();
    let tracks: HashSet<&TrackId> = state.tracks.iter().map(|t| &t.id).collect();
    let sessions: HashSet<&SessionId> = state.sessions.iter().map(|s| &s.id).collect();
    let ended: HashSet<&SessionId> = state
        .sessions
        .iter()
        .filter(|s| matches!(s.state, SessionState::Done | SessionState::Failed))
        .map(|s| &s.id)
        .collect();

    for binding in &state.bindings {
        let no_session = !sessions.contains(&binding.session);
        let no_target = !match &binding.target {
            BindingTarget::Project(project) => projects.contains(project),
            BindingTarget::Work(work) => works.contains(work),
            BindingTarget::Track(track) => tracks.contains(track),
        };
        let by = if no_session && chosen.contains("binding_without_session") {
            Some("binding_without_session")
        } else if no_target && chosen.contains("binding_without_target") {
            Some("binding_without_target")
        } else {
            None
        };
        if let Some(by) = by {
            plan.events.push(DeckEvent::BindingRemoved(binding.clone()));
            count(&mut plan, by);
        }
    }

    for item in &state.open_attention {
        let no_session = item.session.as_ref().is_some_and(|s| !sessions.contains(s));
        let no_work = item.work.as_ref().is_some_and(|w| !works.contains(w));
        // 監査と同じく、セッションがあるときだけ「終わったセッションの権限の確認」とみなす。
        let ended_permission = !no_session
            && item.kind == AttentionKind::Permission
            && item.session.as_ref().is_some_and(|s| ended.contains(s));
        let by = if no_session && chosen.contains("open_attention_without_session") {
            Some("open_attention_without_session")
        } else if no_work && chosen.contains("open_attention_without_work") {
            Some("open_attention_without_work")
        } else if ended_permission && chosen.contains("open_permission_on_ended_session") {
            Some("open_permission_on_ended_session")
        } else {
            None
        };
        let Some(by) = by else {
            continue;
        };
        // 権限の確認は断って閉じる（許可したことにしない）。ほかは取り下げる。版を確かめて答える確認（#90）は、答えた
        // ことにすると保存先が書き込みの全体を断るので、取り下げる。
        let versioned = item
            .permission
            .as_ref()
            .is_some_and(|p| p.approval.is_some());
        let (status, answer) = if item.kind == AttentionKind::Permission && !versioned {
            (
                AttentionStatus::Answered,
                AttentionAnswer::Deny(DenyAnswer {
                    message: REPAIR_REASON.into(),
                }),
            )
        } else {
            (
                AttentionStatus::Dismissed,
                AttentionAnswer::Dismiss(DismissAnswer {
                    reason: Some(REPAIR_REASON.into()),
                }),
            )
        };
        plan.events
            .push(DeckEvent::AttentionResolved(AttentionResolved {
                id: item.id.clone(),
                status,
                answer: Some(answer),
                resolved_at: at,
                resolution: None,
            }));
        count(&mut plan, by);
    }

    if chosen.contains("track_without_project") {
        for track in &state.tracks {
            if track.archived_at.is_none() && !projects.contains(&track.project) {
                let mut archived = track.clone();
                archived.archived_at = Some(at);
                archived.updated_at = at;
                plan.events.push(DeckEvent::TrackUpdated(archived));
                count(&mut plan, "track_without_project");
            }
        }
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DeckStore, SqliteStore, StoreLocation, audit_database, backup_database};

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    #[test]
    fn every_listed_id_is_an_audit_check() {
        let ids: Vec<&str> = crate::audit::AUDIT_CHECKS
            .iter()
            .map(|(id, _)| *id)
            .collect();
        for id in REPAIRABLE.iter().chain(RESTORE_ONLY) {
            assert!(ids.contains(id), "{id}");
        }
    }

    #[test]
    fn an_empty_choice_plans_nothing_and_unknown_ids_are_skipped() {
        let state = StoredState::default();
        assert_eq!(plan_repair(&state, &[], at(1)), RepairPlan::default());
        let plan = plan_repair(&state, &["sqlite_integrity", "nope"], at(1));
        assert!(plan.events.is_empty() && plan.fixed.is_empty());
        let plan = plan_repair(&state, &["binding_without_target"], at(1));
        assert!(plan.events.is_empty());
        assert_eq!(plan.fixed.get("binding_without_target"), Some(&0));
    }

    #[test]
    fn a_track_without_a_project_is_archived_once() {
        let track: Track = serde_json::from_value(serde_json::json!({
            "id": "t",
            "project": "gone",
            "title": "T",
            "column": "todo",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z",
        }))
        .unwrap();
        let state = StoredState {
            tracks: vec![track.clone()],
            ..StoredState::default()
        };
        assert!(
            plan_repair(&state, &["binding_without_target"], at(5))
                .events
                .is_empty()
        );
        let plan = plan_repair(&state, &["track_without_project"], at(5));
        let mut archived = track;
        archived.archived_at = Some(at(5));
        archived.updated_at = at(5);
        assert_eq!(plan.events, [DeckEvent::TrackUpdated(archived)]);
        assert_eq!(plan.fixed.get("track_without_project"), Some(&1));
    }

    /// 参照切れのある保存先を作り、直す計画を当てると監査で 0 件になる。
    #[test]
    fn a_repaired_store_audits_clean_for_the_chosen_checks_only() {
        let dir = tempfile::tempdir().unwrap();
        let location = StoreLocation {
            database: dir.path().join("deck.sqlite3"),
            backup_dir: dir.path().join("backups"),
        };
        let mut store = SqliteStore::open(location.clone()).unwrap();
        let ghost = SessionId("ghost".into());
        let binding = WorkBinding {
            session: ghost.clone(),
            target: BindingTarget::Project(ProjectId("p".into())),
        };
        let attention = AttentionItem {
            id: AttentionId("a".into()),
            kind: AttentionKind::Decision,
            status: AttentionStatus::Open,
            ask: "?".into(),
            options: vec!["x".into()],
            multi_select: false,
            recommended: None,
            work: None,
            session: Some(ghost.clone()),
            permission: None,
            answer: None,
            created_at: at(1),
            resolved_at: None,
            deadline: None,
            on_timeout: TimeoutDefault::Hold,
            premise: None,
            replaces: None,
            resolution: None,
            risk: None,
            high_impact: None,
            touches_main: None,
            by_policy: None,
            reversal: None,
            display: None,
            suggestion: None,
        };
        store
            .commit(
                at(1),
                vec![
                    DeckEvent::BindingAdded(binding.clone()),
                    DeckEvent::AttentionOpened(attention),
                ],
            )
            .unwrap();
        let state = store.state().unwrap();
        // 紐づけだけ選ぶ。
        let plan = plan_repair(&state, &["binding_without_session"], at(2));
        assert_eq!(plan.fixed.get("binding_without_session"), Some(&1));
        assert_eq!(plan.events, [DeckEvent::BindingRemoved(binding)]);
        store.commit(at(2), plan.events).unwrap();
        // 同じ選び方でもう一度計画すると、直っているので何もしない。
        let state = store.state().unwrap();
        let again = plan_repair(&state, &["binding_without_session"], at(3));
        assert!(again.events.is_empty());
        assert_eq!(again.fixed.get("binding_without_session"), Some(&0));
        drop(store);
        let copies = dir.path().join("copies");
        let copy = backup_database(&location.database, &copies).unwrap();
        let report = audit_database(&copy).unwrap();
        let count = |id: &str| report.checks.iter().find(|c| c.id == id).unwrap().count;
        assert_eq!(count("binding_without_session"), 0);
        // 選ばなかった判断待ちは残る。
        assert_eq!(count("open_attention_without_session"), 1);
    }
}
