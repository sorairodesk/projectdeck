//! 窓口（Duet・Muse など）から、どの種類の判断待ちに答えられるかの線（#791）。
//!
//! 線を引くのはここだけ（[`refusal`]）。答えられるのは**戻せるもの**だけで、ほかは読むだけにして Deck の
//! 画面で答えてもらう（2026-12-22 に利用者が決めた）。
//!
//! - 答えられる：段階が「読み取り」「元に戻せる」の権限の確認、おやすみモードの表
//!   （`docs/overnight-mode.md`）で「決める」もののうち段階が「元に戻せる」bot の書き込み、戻せて、しかも main・費用・権限・公開に
//!   かかわらないと印の付いたエージェントの質問、
//!   Deck が自分で出す戻せる問いと知らせ。
//! - 読むだけ：戻せないもの、`main` へ進める判断、費用や権限が動くもの、**戻せるか分からないもの**。窓口に
//!   つなぐ許可など、窓口や bot の権限・設定そのものを変えるものもここ（自分の権限を自分で広げさせない）。
//! - 新しい種類の判断待ちを足したら、ここに書くまで答えられない。

use deck_api::*;
use deck_store::{CoordinatorRecord, StoredState};

use super::is_cloud_ask;
use super::mcp_scopes::is_mcp_scope_ask;
use super::oauth::is_connect_ask;
use crate::service::dot_writes::DotWrite;
use crate::service::{
    budget_policy, calibration, claude_account, fix_loop, harness, integrity_watch, is_dot_ask,
    is_dot_go, is_dot_write, is_promote, overlap_watch, overnight_decide, restart_permission,
    stall_watch, worktree_hooks,
};

/// 窓口から答えられない理由。答えられるなら `None`。`low_impact` は、エージェントの質問で、頼んだ側が
/// main・費用・権限・外への公開にかかわらないと明示したか（`ask_user` の `high_impact: false`）。
pub(super) fn refusal(
    item: &AttentionItem,
    state: &StoredState,
    dots: &[CoordinatorRecord],
    low_impact: bool,
    now: Timestamp,
) -> Option<&'static str> {
    let id = &item.id;
    if is_connect_ask(id) {
        return Some("窓口につなぐ許可は、Deck の画面でだけ答える");
    }
    if is_mcp_scope_ask(id) {
        return Some("MCP の道具の範囲を変える判断は、Deck の画面でだけ答える");
    }
    if is_dot_go(id) {
        return Some("「使っていいよ」は長く効く許しなので、Deck の画面かアプリでだけ答える");
    }
    if worktree_hooks::is_hook_ask(id) {
        return Some(
            "worktree のフックの承認は以後の自動の実行を許すので、Deck の画面でだけ答える",
        );
    }
    if harness::is_harness_unreadable_ask(id)
        || claude_account::is_account_ask(id)
        || budget_policy::is_budget_ask(id)
    {
        return Some(
            "企画の設定（ハーネス・アカウント・予算）にかかわる判断は、Deck の画面でだけ答える",
        );
    }
    if is_promote(id) {
        return Some("main へ進める判断なので、Deck の画面で答える");
    }
    if is_dot_write(id) {
        // Done に動かすと、定期の整理が作業のセッションを終わりにし（`settle.rs`）、列を戻しても戻らない。
        if moves_to_done(item) {
            return Some(
                "Track を Done に動かすと作業のセッションが終わり、戻せないので、Deck の画面で答える",
            );
        }
        // おやすみモードの表は「夜に Deck が決めてよいか」の線で、公開の GitHub に書く・作業を始めるなど、
        // Deck が「元に戻せない」と付けた書き込み（`DotWrite::risk`）も入る。窓口は段階も見る。
        if !matches!(item.risk, Some(RiskTier::Read | RiskTier::ReversibleWrite)) {
            return Some(
                "公開の GitHub に書く・作業を始める・作業に送るなど、元に戻せない bot の書き込みなので、Deck の画面で答える",
            );
        }
        return match overnight_decide::undoable_dot_write(item, state, dots) {
            true => None,
            false => {
                Some("採用の範囲が広がるなど、戻しにくい bot の書き込みなので、Deck の画面で答える")
            }
        };
    }
    if item.kind == AttentionKind::Permission {
        return match (&item.session, item.risk) {
            (Some(_), Some(RiskTier::Read | RiskTier::ReversibleWrite)) => None,
            _ => Some("元に戻せないか、戻せるか分からない操作の許可なので、Deck の画面で答える"),
        };
    }
    if is_dot_ask(id) || is_cloud_ask(id) {
        if item.cannot_undo() || item.lacks_rollback() {
            return Some("頼んだ側が「戻せない」と印を付けた判断なので、Deck の画面で答える");
        }
        if !low_impact {
            return Some(
                "頼んだ側が「main・費用・権限・外への公開にかかわらない」（high_impact: false）と付けていないので、Deck の画面で答える",
            );
        }
        return match (&item.reversal, item.risk) {
            // 戻せる期限を過ぎたものも、もう戻せない。
            (Some(plan), _) if plan.gaps(now).is_empty() => None,
            (None, Some(RiskTier::Read | RiskTier::ReversibleWrite)) => None,
            _ => Some(
                "頼んだ側が、戻せるかの印（reversibility）を付けていないか、戻せる期限が過ぎているので、Deck の画面で答える",
            ),
        };
    }
    if integrity_watch::is_integrity_ask(id) {
        return Some("保存したデータを直す判断なので、Deck の画面で答える");
    }
    if restart_permission::is_restart_ask(id)
        || fix_loop::is_fix_stop(id)
        || overlap_watch::is_pair_ask(id)
        || calibration::is_calibration(id)
        || is_notice(id)
    {
        return None;
    }
    Some("窓口から答えてよいと決めていない種類なので、Deck の画面で答える")
}

/// Track を Done に動かす bot の書き込みか。中身を読めないものは [`overnight_decide::undoable_dot_write`]
/// が断る。
fn moves_to_done(item: &AttentionItem) -> bool {
    item.permission.as_ref().is_some_and(|permission| {
        matches!(
            serde_json::from_str(&permission.input_preview),
            Ok(DotWrite::MoveTrack {
                to: Column::Done,
                ..
            })
        )
    })
}

/// 知らせるだけの判断待ち（閉じても何も起きない）か。
pub(super) fn is_notice(id: &AttentionId) -> bool {
    [
        stall_watch::STALL_PREFIX,
        overlap_watch::OVERLAP_PREFIX,
        integrity_watch::FIXED_PREFIX,
        budget_policy::NOTE_PREFIX,
    ]
    .iter()
    .any(|prefix| id.0.starts_with(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, kind: AttentionKind) -> AttentionItem {
        AttentionItem {
            id: AttentionId(id.into()),
            kind,
            status: AttentionStatus::Open,
            ask: "どれにするか".into(),
            options: vec!["A".into(), "B".into()],
            multi_select: false,
            recommended: None,
            work: None,
            session: None,
            permission: None,
            answer: None,
            created_at: Timestamp::from_unix_secs(0).unwrap(),
            resolved_at: None,
            deadline: None,
            on_timeout: TimeoutDefault::Hold,
            premise: None,
            replaces: None,
            resolution: None,
            risk: None,
            by_policy: None,
            reversal: None,
            display: None,
        }
    }

    fn refused(item: &AttentionItem) -> bool {
        let now = Timestamp::from_unix_secs(1000).unwrap();
        refusal(item, &StoredState::default(), &[], true, now).is_some()
    }

    #[test]
    fn asks_that_widen_a_permission_or_reach_main_stay_on_the_screen() {
        for id in [
            "gateway-connect:1",
            "mcp-scope:cloud_agent:answer_attention:-:1",
            "dot-go:project-p:1",
            "worktree-hook:s:1",
            "harness-unreadable:p:r:n:1",
            "claude-account:p:1",
            "budget:p:r:1",
            "merge-queue-promote:1",
            "integrity:1",
            "まだ知らない種類:1",
        ] {
            // 戻せると印が付いていても変わらない。
            let mut ask = item(id, AttentionKind::Decision);
            ask.risk = Some(RiskTier::ReversibleWrite);
            assert!(refused(&ask), "{id}");
        }
        for id in [
            "fix-loop:o:r:1:abc",
            "restart-perm:x",
            "calibration:1",
            "stall:pr:p:1",
        ] {
            assert!(!refused(&item(id, AttentionKind::Decision)), "{id}");
        }
    }

    #[test]
    fn permissions_follow_their_risk_tier() {
        let mut permission = item("permission:s:1", AttentionKind::Permission);
        permission.session = Some(SessionId("s".into()));
        for (risk, screen_only) in [
            (Some(RiskTier::Read), false),
            (Some(RiskTier::ReversibleWrite), false),
            (Some(RiskTier::Irreversible), true),
            (None, true),
        ] {
            permission.risk = risk;
            assert_eq!(refused(&permission), screen_only, "{risk:?}");
        }
    }

    #[test]
    fn agent_questions_need_the_mark_that_they_can_be_undone() {
        let mut ask = item("dot-ask:project-p:1", AttentionKind::Decision);
        assert!(refused(&ask), "印がない");
        ask.risk = Some(RiskTier::ReversibleWrite);
        assert!(!refused(&ask));
        ask.risk = Some(RiskTier::Irreversible);
        assert!(refused(&ask));
        for (reversibility, until, screen_only) in [
            (Reversibility::Instant, None, false),
            (Reversibility::Windowed, Some(2000), false),
            (Reversibility::Windowed, Some(999), true),
            (Reversibility::Irreversible, None, true),
        ] {
            ask.reversal = Some(ReversalPlan {
                reversibility,
                how: Some("元の値に戻す".into()),
                until: until.map(|at| Timestamp::from_unix_secs(at).unwrap()),
            });
            assert_eq!(refused(&ask), screen_only, "{reversibility:?} {until:?}");
        }
        // 戻せても、main・費用・権限・公開にかかわらないと付けていなければ答えられない。
        ask.reversal = None;
        ask.risk = Some(RiskTier::ReversibleWrite);
        let now = Timestamp::from_unix_secs(1000).unwrap();
        for (low_impact, screen_only) in [(true, false), (false, true)] {
            let why = refusal(&ask, &StoredState::default(), &[], low_impact, now);
            assert_eq!(why.is_some(), screen_only);
        }
    }
}
