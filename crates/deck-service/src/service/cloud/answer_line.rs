//! 利用者がその場にいないときに、どの判断待ちへ答えてよいかの線。窓口（Duet・Muse など、#791）と、
//! おやすみモードの夜に Deck が答える道（`overnight_decide.rs`、#829）が、同じ [`refusal`] を通る。
//!
//! 線を引くのはここだけ（bot の書き込み1つずつの線は `charter.rs` に聞く）。答えられるのは**戻せるもの**
//! だけで、ほかは Deck の画面で利用者が答えるまで待つ（2026-12-22 に利用者が決めた）。
//!
//! - 答えられる：段階が「読み取り」「元に戻せる」の権限の確認、おやすみモードの表
//!   （`docs/overnight-mode.md`）で「決める」もののうち段階が「元に戻せる」bot の書き込み、戻せて、
//!   しかも main・費用・権限・公開にかかわらないと印の付いたエージェントの質問、Deck が自分で出す
//!   戻せる問いと知らせ。
//! - 窓口からだけ答えられる（夜の Deck は答えない。#3129）：予算の決まりで止めた問い、テストの案を
//!   Track にするか、develop 向けの Draft PR を作る権限の確認（[`super::draft_pr`]）。
//! - `high_impact` が `true` か未指定の質問は、main へ進める判断と見分ける印がないので答えない。
//! - 答えない：戻せないもの、`main` へ進める判断、費用や権限が動くもの、**戻せるか分からないもの**。窓口に
//!   つなぐ許可など、窓口や bot の権限・設定そのものを変えるものもここ（自分の権限を自分で広げさせない）。
//! - 新しい種類の判断待ちを足したら、ここに書くまで答えられない。
//!
//! 夜は、この線を通ったものから、さらに `overnight_decide.rs` の表で「決める」ものだけに答える。夜の方が広く
//! 答えるのは bot の書き込みだけ：利用者が表で許した、Issue を立てる・Deck が立てた Issue に精査を書く・
//! 採用済みの作業を始める・作業に送るは、段階が「元に戻せない」でも夜は決める（[`By::Overnight`]）。

use deck_api::*;
use deck_store::{CoordinatorRecord, StoredState};

use super::draft_pr::is_draft_pr_to_develop;
use super::is_cloud_ask;
use super::mcp_scopes::is_mcp_scope_ask;
use super::oauth::is_connect_ask;
use crate::service::attention_timeout::undoable_after;
use crate::service::charter::{self, Limit};
use crate::service::{
    budget_policy, calibration, claude_account, fix_loop, harness, integrity_watch, is_dot_ask,
    is_dot_go, is_dot_write, is_promote, is_release_ask, measurement, overlap_watch,
    restart_permission, schedules, stall_watch, track_attempts, worktree_hooks,
};

/// 利用者の画面の外で、だれが答えるか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::service) enum By {
    /// 利用者がチャットで決めた答えを、窓口が届ける。
    Gateway,
    /// おやすみモードの夜に、Deck が推す案で答える。`ends` は夜の終わる時刻。
    Overnight { ends: Timestamp },
}

impl By {
    /// 「戻せる」と印の付いた判断を、答えたあとに本当に戻せるか。窓口では利用者がたった今決めているので、
    /// 今戻せればよい。夜は、利用者が起きてから余裕をもって戻せるもの（[`undoable_after`]）に限る。
    fn can_undo(self, plan: &ReversalPlan, now: Timestamp) -> bool {
        match self {
            By::Gateway => plan.gaps(now).is_empty(),
            By::Overnight { ends } => undoable_after(plan, ends.max(now)),
        }
    }
}

/// `by` が答えられない理由（窓口に返す文）。答えられるなら `None`。
pub(in crate::service) fn refusal(
    item: &AttentionItem,
    state: &StoredState,
    dots: &[CoordinatorRecord],
    by: By,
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
    if harness::is_harness_unreadable_ask(id) || claude_account::is_account_ask(id) {
        return Some("企画の設定（ハーネス・アカウント）にかかわる判断は、Deck の画面でだけ答える");
    }
    // 予算の答えは `budget-overrides.json` に残るだけで戻せる（#3129）。費用が増える答えなので、夜の
    // Deck は決めない。
    if budget_policy::is_budget_ask(id) {
        let undoable = item
            .reversal
            .as_ref()
            .is_some_and(|plan| by.can_undo(plan, now));
        return match by == By::Gateway && undoable {
            true => None,
            false => Some("利用者が戻せる形で答えられない予算の判断は、Deck の画面で答える"),
        };
    }
    // 「もう1度作る／やめる」（`test-ideas-again:`）は含まない。
    if is_test_ideas(id) {
        return match by {
            By::Gateway => None,
            By::Overnight { .. } => Some("テストの案を Track にするかは、利用者が答える"),
        };
    }
    if is_promote(id) || is_release_ask(id) {
        return Some("main へ進める判断なので、Deck の画面で答える");
    }
    if is_dot_write(id) {
        let limit = charter::limit_of(item, state, dots);
        if limit == Some(Limit::ToDone) {
            return Some(
                "Track を Done に動かすと作業のセッションが終わり、戻せないので、Deck の画面で答える",
            );
        }
        // おやすみモードの表は「夜に Deck が決めてよいか」の線で、公開の GitHub に書く・作業を始めるなど、
        // Deck が「元に戻せない」と付けた書き込み（`charter::risk`）も入る（利用者が 2026-12-13 に
        // 決めた）。窓口は段階も見る。夜の方が広く答えるのは、ここだけ。
        if by == By::Gateway
            && !matches!(item.risk, Some(RiskTier::Read | RiskTier::ReversibleWrite))
        {
            return Some(
                "公開の GitHub に書く・作業を始める・作業に送るなど、元に戻せない bot の書き込みなので、Deck の画面で答える",
            );
        }
        return limit.map(
            |_| "採用の範囲が広がるなど、戻しにくい bot の書き込みなので、Deck の画面で答える",
        );
    }
    if item.kind == AttentionKind::Permission {
        return match (&item.session, item.risk) {
            (Some(_), Some(RiskTier::Read | RiskTier::ReversibleWrite)) => None,
            (Some(_), Some(RiskTier::Irreversible))
                if by == By::Gateway && is_draft_pr_to_develop(item, state) =>
            {
                None
            }
            // Codex の確認（#90）には段階が付かないので、いつもここに来る。
            (_, None)
                if item
                    .permission
                    .as_ref()
                    .is_some_and(|p| p.approval.is_some()) =>
            {
                Some("Codex の確認は、Deck の画面で答える")
            }
            _ => Some("元に戻せないか、戻せるか分からない操作の許可なので、Deck の画面で答える"),
        };
    }
    if is_dot_ask(id) || is_cloud_ask(id) {
        if item.cannot_undo() || item.lacks_rollback() {
            return Some("頼んだ側が「戻せない」と印を付けた判断なので、Deck の画面で答える");
        }
        if !item.is_low_impact() {
            return Some(
                "頼んだ側が「main・費用・権限・外への公開にかかわらない」（high_impact: false）と付けていないので、Deck の画面で答える",
            );
        }
        return match (&item.reversal, item.risk) {
            // 戻せる期限を過ぎたものも、もう戻せない。
            (Some(plan), _) if by.can_undo(plan, now) => None,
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
        || track_attempts::is_attempt_stop(id)
        || overlap_watch::is_pair_ask(id)
        || calibration::is_calibration(id)
        // 計測の結果を採るか（#205）。記録だけで、答えても何も動かない。
        || measurement::is_measurement_ask(id)
        || is_notice(id)
    {
        return None;
    }
    Some("窓口から答えてよいと決めていない種類なので、Deck の画面で答える")
}

/// レビューで出たテストの案を Track にするかの問い（`merge_queue/test_ideas.rs`）。
fn is_test_ideas(id: &AttentionId) -> bool {
    id.0.starts_with("test-ideas:")
}

/// 窓口に返す注意。費用や公開にかかわる問いは、選択肢ごとの影響と戻し方を書く。
pub(super) fn caution(item: &AttentionItem, state: &StoredState) -> Option<&'static str> {
    if budget_policy::is_budget_ask(&item.id) {
        return Some(
            "費用にかかわる。「止めたままにする」は何も変えない。「今回の1回だけ始める」と「24時間外す」は、予算の決まりを超えて作業を始め、費用が増える。答えは budget-overrides.json に残り、該当の行を消せば、そのあとの開始からは戻る（使った費用は戻らない）。",
        );
    }
    if is_test_ideas(&item.id) {
        return Some(
            "公開にかかわる。「Track にする」は、案を書いた Issue を GitHub に立て（公開のリポジトリなら誰でも読める）、Track を Todo に置くので、作業が始まると費用（使用量）がかかる。戻すには Issue を閉じて Track をしまう（書いた Issue の通知は戻らない）。「足さない」は何も作らない。",
        );
    }
    if is_draft_pr_to_develop(item, state) {
        return Some(
            "公開にかかわる。allow は今回の1回だけ、題と本文を GitHub に書いて develop 向けの Draft PR を作る（公開のリポジトリなら誰でも読める）。戻すには PR を閉じる（通知と本文の記録は残る）。deny は何も作らない。",
        );
    }
    None
}

/// 知らせるだけの判断待ち（閉じても何も起きない）か。
pub(super) fn is_notice(id: &AttentionId) -> bool {
    [
        stall_watch::STALL_PREFIX,
        overlap_watch::OVERLAP_PREFIX,
        schedules::FAILED_PREFIX,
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
            high_impact: None,
            touches_main: None,
            by_policy: None,
            reversal: None,
            display: None,
            suggestion: None,
        }
    }

    fn refused(item: &AttentionItem) -> bool {
        let now = Timestamp::from_unix_secs(1000).unwrap();
        refusal(item, &StoredState::default(), &[], By::Gateway, now).is_some()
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
            "gh-identity:1-2:1",
            // 戻し方のない予算の問いは、戻せるか分からない。
            "budget:p:r:1",
            "test-ideas-again:o:r:1:1",
            "merge-queue-promote:1",
            "release:1",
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
            "track-attempts:t:1",
            "restart-perm:x",
            "calibration:1",
            "measurement:0a",
            "stall:pr:p:1",
            "schedule-failed:sc1:1",
            "test-ideas:o:r:1",
        ] {
            assert!(!refused(&item(id, AttentionKind::Decision)), "{id}");
        }
    }

    #[test]
    fn budget_and_test_ideas_are_answered_by_the_user_not_at_night() {
        let now = Timestamp::from_unix_secs(1000).unwrap();
        let ends = Timestamp::from_unix_secs(30_000).unwrap();
        let mut budget = item("budget:p:r:1", AttentionKind::Decision);
        budget.reversal = Some(ReversalPlan {
            reversibility: Reversibility::Instant,
            how: None,
            until: None,
        });
        let ideas = item("test-ideas:o:r:1", AttentionKind::Decision);
        for ask in [budget, ideas] {
            let why = |by| refusal(&ask, &StoredState::default(), &[], by, now);
            assert_eq!(why(By::Gateway), None, "{}", ask.id);
            assert!(why(By::Overnight { ends }).is_some(), "{}", ask.id);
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
        ask.high_impact = Some(false);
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
        for (high_impact, screen_only) in [(Some(false), false), (Some(true), true), (None, true)] {
            ask.high_impact = high_impact;
            assert_eq!(refused(&ask), screen_only, "{high_impact:?}");
        }
    }

    /// 夜は、利用者が起きてから戻せるものだけ（夜の途中や、起きてすぐに戻せなくなるものは待たせる）。
    #[test]
    fn at_night_a_windowed_question_must_stay_undoable_until_the_morning() {
        let at = |secs| Timestamp::from_unix_secs(secs).unwrap();
        let (now, ends) = (at(1000), at(30_000));
        let mut ask = item("dot-ask:project-p:1", AttentionKind::Decision);
        ask.risk = Some(RiskTier::ReversibleWrite);
        ask.high_impact = Some(false);
        for (until, waits) in [
            (20_000, true),
            (30_001, true),
            (40_800, true),
            (40_801, false),
        ] {
            ask.reversal = Some(ReversalPlan {
                reversibility: Reversibility::Windowed,
                how: Some("元の値に戻す".into()),
                until: Some(at(until)),
            });
            let why = |by| refusal(&ask, &StoredState::default(), &[], by, now);
            assert_eq!(why(By::Overnight { ends }).is_some(), waits, "{until}");
            assert_eq!(why(By::Gateway), None, "{until}");
        }
    }
}
