//! 終わった外部発行の記録を消す条件（#1186）。
//!
//! 台帳は、停止の判定、「同じ件から `queue` ラベルを外すのは1度だけ」の判定、「Update branch」の照合、テストの案の
//! 採用が読む。早く消すと判定を誤るので、どれからも要らなくなったと分かる行だけを、最後に変えてから
//! [`KEEP_SECS`] たって消す。GitHub は読まない。

use std::collections::{HashMap, HashSet};

use deck_api::{ApiError, BotPhase, MergeQueueState};
use deck_store::BotTable;
use serde_json::json;

use super::ideas::{IdeaRow, IdeaState};
use super::ledger::{IssuanceKind, IssuanceRow, IssuanceState, QUEUE_LABEL_OFF};
use super::machine::Audit;
use super::state::ItemStatus;
use super::writes::elapsed;
use crate::service::{Service, internal, lock};

/// 終わった記録を残す時間。
const KEEP_SECS: i64 = 30 * 24 * 60 * 60;

impl Service {
    /// 要らなくなった台帳の行を消し、消した数を返す。`Running` のときだけ動き、読めない行が1つでもあれば何も
    /// 消さない。
    pub(super) fn bot_forget_finished(&self) -> Result<usize, ApiError> {
        if !self.bot_running() {
            return Ok(0);
        }
        // 行を書く側はどれも `bot.lock` を持つので、読んでから消すまでの間に行は変わらない。
        let _serial = lock(&self.bot.lock);
        let (state, revision) = self.bot_read().map_err(internal)?;
        if state.phase != BotPhase::Running {
            return Ok(0);
        }
        let now = self.clock.now();
        let rows = self.bot_docs::<IssuanceRow>(BotTable::Issuance)?;
        let (ideas, waiting) = {
            let inner = lock(&self.inner);
            let store = inner.store.as_ref();
            let waiting: HashSet<String> = store
                .state()?
                .merge_queue
                .into_iter()
                .filter(|entry| entry.state == MergeQueueState::Waiting)
                .map(|entry| entry.id.0)
                .collect();
            (IdeaRow::all(store)?, waiting)
        };
        // 解けていない項目と、有効な保護が指す行。
        let items = state.items.iter().filter(|item| {
            let held = |e: &super::state::Exclusion| e.active && e.item_ids.contains(&item.id);
            item.status != ItemStatus::Resolved || state.exclusions.iter().any(held)
        });
        let pointed: HashSet<&str> = items.map(|item| item.reference.as_str()).collect();
        // 開いた行のある PR・Issue。「Update branch」の照合は、同じ PR の前の行も数える。
        let unsettled: HashSet<(&str, u32)> = rows
            .iter()
            .filter(|row| row.state.open())
            .filter_map(place)
            .collect();
        let needed = |row: &IssuanceRow| {
            row.state.open()
                || row.state == IssuanceState::RetainedInert
                || row.kind == IssuanceKind::Unknown
                || row.follow_up
                || row.attempts.iter().any(|a| a.state.open())
                || elapsed(row.updated_at, now) < KEEP_SECS
                || pointed.contains(row.operation_id.as_str())
                || place(row).is_some_and(|at| unsettled.contains(&at))
                || (row.is_op(QUEUE_LABEL_OFF)
                    && row.entry_id.as_ref().is_some_and(|e| waiting.contains(e)))
                || ideas.iter().any(|idea| waits(idea, row))
        };
        // 回収の子の行は、元の行と一緒に消す。
        let root = |row: &IssuanceRow| {
            let parent = row.parent_operation_id.as_ref();
            parent.unwrap_or(&row.operation_id).clone()
        };
        let mut families: HashMap<String, Vec<&IssuanceRow>> = HashMap::new();
        for row in &rows {
            families.entry(root(row)).or_default().push(row);
        }
        let mut gone: Vec<String> = families
            .into_values()
            .filter(|family| !family.iter().any(|row| needed(row)))
            .flatten()
            .map(|row| row.operation_id.clone())
            .collect();
        if gone.is_empty() {
            return Ok(0);
        }
        gone.sort();
        let count = gone.len();
        let audits = [Audit(json!({
            "event": "ledger_forgotten", "actor": "service", "origin": "service", "revision": revision,
            "detail": {"operations": gone},
        }))];
        let remove = gone.into_iter().map(|id| (BotTable::Issuance, id));
        self.bot_remove_docs(&audits, remove.collect())?;
        Ok(count)
    }

    /// Issue の要求 `row` の結果を待つ案が、まだあるか。
    pub(super) fn bot_idea_waits(&self, row: &IssuanceRow) -> Result<bool, ApiError> {
        let ideas = IdeaRow::all(lock(&self.inner).store.as_ref())?;
        Ok(ideas.iter().any(|idea| waits(idea, row)))
    }
}

/// 行の書いた先（リポジトリと、PR か Issue の番号）。
fn place(row: &IssuanceRow) -> Option<(&str, u32)> {
    Some((row.repo.as_deref()?, row.pr?))
}

/// 案 `idea` の採用が、まだ要求 `row` を使うか。
fn waits(idea: &IdeaRow, row: &IssuanceRow) -> bool {
    matches!(idea.state, IdeaState::Asked | IdeaState::Adopting)
        && row.kind == IssuanceKind::IssueCreate
        && row.request.as_deref().is_some_and(|r| idea.owns(r))
}
