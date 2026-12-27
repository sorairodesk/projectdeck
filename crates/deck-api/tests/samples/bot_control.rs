//! bot 一時停止（#773）の見本。値はすべて架空。

use deck_api::*;
use serde_json::Value;

use super::{Case, at, case, schema};

fn repo_all() -> BotScope {
    BotScope {
        kind: BotScopeKind::RepoAll,
        repo: Some("example/project-deck".into()),
        partition: None,
    }
}

fn status_paused() -> BotControlStatus {
    BotControlStatus {
        phase: BotPhase::Paused,
        revision: 4,
        generation: 2,
        reason: Some(BOT_PAUSE_DEFAULT_REASON.into()),
        note: Some("別のエージェントで repo を直す".into()),
        origin: Some("web".into()),
        actor: Some("owner".into()),
        since: Some(at("2026-12-18T01:00:00Z")),
        handoff_mode: Some(BotHandoffMode::Registered),
        handoffs: vec![BotHandoffView {
            handoff_id: "handoff-0001".into(),
            scope: repo_all(),
            state: "active".into(),
        }],
        unresolved: vec![
            BotUnresolvedView {
                code: "bot_pause_handoff_unresolved".into(),
                target: "op-0001".into(),
                scope: repo_all(),
                detail: "ラベル発行の結果が未確認".into(),
                item_id: Some("item-0001".into()),
                origin_generation: Some(1),
                blocks_pause: Some(false),
                closing: Some(BotClosingView {
                    operation_id: "op-0001".into(),
                    risk: "閉じたあとに遅れて届くと、ラベルが変わる".into(),
                    not_before: at("2026-12-18T01:05:00Z"),
                    seen: Some(BotSeenView {
                        at: at("2026-12-18T01:06:00Z"),
                        text: "PR #7（開いている、ラベル：queue）".into(),
                        failed: false,
                        until: at("2026-12-18T01:16:00Z"),
                    }),
                }),
                sessions: vec![],
                outside: vec![],
            },
            BotUnresolvedView {
                code: "bot_pause_manual_hold_required".into(),
                target: "session-1".into(),
                scope: repo_all(),
                detail: "接続先で終わったかを確かめられない".into(),
                item_id: Some("item-0002".into()),
                origin_generation: Some(1),
                blocks_pause: Some(false),
                closing: None,
                sessions: vec![SessionId("session-1".into())],
                outside: vec!["session-1".into()],
            },
        ],
        exclusions: vec![BotExclusionView {
            exclusion_id: "excl-0001".into(),
            scope: repo_all(),
            origin_generation: 1,
            source: "ledger".into(),
        }],
        conditions: vec!["release_handoff".into(), "resume".into()],
        prior_boots: Some(BotPriorBootsView {
            ended: 2,
            unknown: 1,
            detail: "過去の起動 1 件は確かめていない".into(),
        }),
        withdrawn: vec![BotWithdrawnView {
            repo: "example/project-deck".into(),
            pr: 12,
            detail: "キューのラベルを外した".into(),
            at: at("2026-12-18T01:03:00Z"),
        }],
        late_auto_merge: vec![BotLateAutoMergeView {
            repo: "example/project-deck".into(),
            pr: 15,
            detail: "遅れて自動マージが入り得る".into(),
        }],
        not_withdrawn: vec![
            BotNotWithdrawnView {
                repo: "example/project-deck".into(),
                pr: Some(18),
                detail: "GitHub の利用制限で外せず、自動マージは有効なまま".into(),
                note: "検査が通ると merge される。確実に止めるには、GitHub で Draft に戻す".into(),
                since: Some(at("2026-12-18T01:02:00Z")),
            },
            BotNotWithdrawnView {
                repo: "example/other".into(),
                pr: None,
                detail: "止めたか Deck を起動した直後で、まだ PR を確かめていない".into(),
                note: "次の見直し（30秒ごと）で確かめる。急ぐなら、止めたい PR を GitHub で Draft に戻す"
                    .into(),
                since: None,
            },
        ],
        external_work_ready: true,
        cancelled_unconfirmed: false,
        overlong: false,
        checked_at: at("2026-12-18T01:05:00Z"),
        read_only: Some("この Deck には API のトークンがない".into()),
    }
}

fn pause_command() -> BotControlCommand {
    BotControlCommand {
        op: BotOperation::Pause,
        request_id: "9b2d6c1e-bot-pause-0001".into(),
        expected_revision: 3,
        stop_generation: None,
        reason: Some(BOT_PAUSE_DEFAULT_REASON.into()),
        note: None,
        handoff_mode: Some(BotHandoffMode::Registered),
        scopes: vec![repo_all()],
        handoff_id: None,
        operation_id: None,
        hold_id: None,
        execution_id: None,
        execution_generation: None,
        run_id: None,
        run_attempt: None,
        approval_id: None,
        approval_kind: None,
        evidence_ref: None,
        link: None,
        confirm: false,
        grant_operation: None,
        subject: None,
    }
}

pub fn cases() -> Vec<Case> {
    vec![
        case("bot_control_status", status_paused()),
        case("bot_control_command_pause", pause_command()),
        case(
            "bot_control_response",
            BotControlResponse {
                status: status_paused(),
                issued_id: Some("approval-0001".into()),
                issued_token: None,
            },
        ),
    ]
}

pub fn root_schemas() -> Vec<(String, Value)> {
    vec![
        schema::<BotControlStatus>(),
        schema::<BotControlCommand>(),
        schema::<BotControlResponse>(),
    ]
}
