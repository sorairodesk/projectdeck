//! #773 の表を知らない版に、保存先を開かせてはいけない間かの決まり（[`BotReaderRule`]）。
//!
//! 知らない版には停止の仕組みそのものがなく、停止中に開くと bot が動き出す。採用の途中やめた直後に開くと、同じ答えを
//! 処理し直して Issue を二重に作る。保存は行の本文を読まないので、決まりはここに置き、書き込みと同じ取引の中で当てる。
//!
//! [`BotReaderRule`]: deck_store::BotReaderRule

use deck_api::{BotPhase, Timestamp};
use deck_store::BotReaderRows;

use super::ideas::{IdeaEnd, IdeaRow, IdeaState};
use super::ledger::{IssuanceKind, IssuanceRow};
use super::state::BotState;

/// 知らない版が「Track にする」の答えを拾うのは7日以内。1日の余裕を足す。
const ABANDONED_SECS: i64 = 8 * 24 * 60 * 60;

/// 読めない行があれば、理由が残っているものとして扱う。
pub(crate) fn needs_bot_tables(rows: &BotReaderRows, at: Timestamp) -> bool {
    let stopped = rows.control.as_deref().is_some_and(|body| {
        serde_json::from_str::<BotState>(body).map_or(true, |state| {
            state.phase != BotPhase::Running || state.exclusions.iter().any(|e| e.active)
        })
    });
    stopped
        || rows
            .issuance
            .iter()
            .any(|body| serde_json::from_str::<IssuanceRow>(body).map_or(true, |r| unfinished(&r)))
        || rows.test_ideas.iter().any(|body| {
            serde_json::from_str::<IdeaRow>(body).map_or(true, |row| undecided(&row, at))
        })
}

/// 台帳の行が「済み」でない。Issue の作成は、GitHub の側が終わっていても、Track につなぐか要らなくなるまで残る。
/// 統括 bot の道具が頼んだものは数えない（作った Issue は、知らない版も Idea の目印で見つける）。
/// 外す操作は、遅れて反映されても merge されにくくなるだけなので数えない。
fn unfinished(row: &IssuanceRow) -> bool {
    !row.withdraws()
        && (row.state.open()
            || (row.kind == IssuanceKind::IssueCreate && row.end.is_none() && !row.by_tool()))
}

/// 案の行に、知らない版が処理し直しかねない答えが残っている。Track までできた件（`adopted`）は数えない。
fn undecided(row: &IdeaRow, at: Timestamp) -> bool {
    match (row.state, row.end) {
        (IdeaState::Asked | IdeaState::Adopting, _) => true,
        (IdeaState::Done, Some(IdeaEnd::Abandoned)) => {
            let answered = row.answered_at.unwrap_or(row.updated_at);
            at.unix_secs() - answered.unix_secs() < ABANDONED_SECS
        }
        (IdeaState::Waiting | IdeaState::Done, _) => false,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::super::ledger::{AUTO_MERGE_OFF, AUTO_MERGE_ON, QUEUE_LABEL_OFF};
    use super::super::scope;
    use super::super::state::{Exclusion, ExclusionSource};
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_700_000_000 + secs).unwrap()
    }

    fn issuance(state: &str, extra: Value) -> bool {
        let mut row = json!({
            "operation_id": "op",
            "kind": "maintenance",
            "generation": 1,
            "fingerprint": "f",
            "state": state,
            "created_at": at(0),
            "updated_at": at(0),
        });
        row.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value::<IssuanceRow>(row.clone()).expect("行の形");
        needed(BotReaderRows {
            issuance: vec![row.to_string()],
            ..Default::default()
        })
    }

    fn idea(state: &str, end: Option<&str>, answered: Option<i64>, now: i64) -> bool {
        let row = json!({
            "id": "a", "repo": "o/r", "pr": 1, "head": "h", "title": "t", "ideas": "i",
            "shown": "s", "state": state, "end": end, "answered_at": answered.map(at),
            "created_at": at(0), "updated_at": at(5),
        });
        serde_json::from_value::<IdeaRow>(row.clone()).expect("行の形");
        needs_bot_tables(
            &BotReaderRows {
                test_ideas: vec![row.to_string()],
                ..Default::default()
            },
            at(now),
        )
    }

    fn needed(rows: BotReaderRows) -> bool {
        needs_bot_tables(&rows, at(0))
    }

    #[test]
    fn a_pause_or_a_hold_needs_the_tables() {
        assert!(!needed(BotReaderRows::default()));
        let control = |phase: BotPhase, active: Option<bool>| {
            let exclusions = active.map(|active| Exclusion {
                id: "e".into(),
                scope: scope::item_scope(None),
                origin_generation: 1,
                source: ExclusionSource::LocalHold,
                item_ids: vec![],
                handoff_id: None,
                created_revision: 1,
                active,
            });
            let state = BotState {
                phase,
                exclusions: exclusions.into_iter().collect(),
                ..BotState::default()
            };
            needed(BotReaderRows {
                control: Some(serde_json::to_string(&state).unwrap()),
                ..Default::default()
            })
        };
        assert!(!control(BotPhase::Running, None));
        assert!(!control(BotPhase::Running, Some(false)));
        assert!(control(BotPhase::Running, Some(true)));
        for phase in [BotPhase::Pausing, BotPhase::Paused, BotPhase::Resuming] {
            assert!(control(phase, None), "{phase:?}");
        }
    }

    #[test]
    fn unfinished_rows_need_the_tables_and_withdrawals_do_not() {
        for state in ["sending", "sent", "unresolved"] {
            assert!(issuance(state, json!({ "operation": AUTO_MERGE_ON })));
            for withdrawal in [AUTO_MERGE_OFF, QUEUE_LABEL_OFF] {
                assert!(!issuance(state, json!({ "operation": withdrawal })));
            }
        }
        let tool = json!({ "kind": "issue_create", "request": "bot-idea:i" });
        assert!(issuance("unresolved", tool));
        for state in ["settled", "not_sent"] {
            assert!(!issuance(state, json!({ "operation": AUTO_MERGE_ON })));
            // Issue の要求は、Track につなぐか要らなくなるまで残る。
            assert!(issuance(state, json!({ "kind": "issue_create" })));
            // 統括 bot の道具が頼んだものは、終わっていれば数えない。
            let tool = json!({ "kind": "issue_create", "request": "bot-idea:i" });
            assert!(!issuance(state, tool));
            for end in ["tracked", "unneeded", "abandoned"] {
                let done = json!({ "kind": "issue_create", "end": end });
                assert!(!issuance(state, done), "{end}");
            }
        }
    }

    #[test]
    fn an_answer_an_older_version_would_repeat_needs_the_tables() {
        assert!(idea("asked", None, None, 0));
        assert!(idea("adopting", None, Some(0), 100 * ABANDONED_SECS));
        assert!(!idea("waiting", None, None, 0));
        assert!(!idea("done", Some("declined"), Some(0), 0));
        assert!(!idea("done", Some("adopted"), Some(0), 0));
        // やめた採用は、答えてから8日まで。答えた時刻がなければ、最後に変えた時刻から数える。
        assert!(idea("done", Some("abandoned"), Some(0), ABANDONED_SECS - 1));
        assert!(!idea("done", Some("abandoned"), Some(0), ABANDONED_SECS));
        assert!(idea("done", Some("abandoned"), None, ABANDONED_SECS + 4));
        assert!(!idea("done", Some("abandoned"), None, ABANDONED_SECS + 5));
    }

    #[test]
    fn a_row_that_cannot_be_read_is_taken_as_a_reason() {
        let broken = || "{}".to_string();
        assert!(needed(BotReaderRows {
            control: Some(broken()),
            ..Default::default()
        }));
        assert!(needed(BotReaderRows {
            issuance: vec![broken()],
            ..Default::default()
        }));
        assert!(needed(BotReaderRows {
            test_ideas: vec![broken()],
            ..Default::default()
        }));
        // 知らない種類の行も、開いていれば数える。
        assert!(issuance("sending", json!({ "kind": "later" })));
    }
}
