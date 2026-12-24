//! bot の書き込みを、いま頼まれたら聞くかと、聞かずに行ったもの（`GET /v2/delegation`、#236）。
//!
//! 聞くかは、頼まれたときと同じ `charter.rs` の [`charter::unasked`] で決める。見る設定（[`gate_of`]）だけは、ここに
//! ある。記録は `delegated_acts.rs`。

use deck_api::*;
use deck_store::StoredState;

use super::dot_writes::Gate;
use super::{Service, charter, lock, not_found};

/// `op` を頼まれたときに見る設定（`dot_writes.rs` の `resolve_dot_write`）。`enqueue` は、企画のマージキューが、
/// どれも聞かずに入れる設定か。
fn gate_of(op: BotOp, enqueue: bool) -> Gate {
    match op {
        BotOp::CreateTrack => Gate::Kind(DotWriteKind::CreateTrack),
        BotOp::MoveTrack => Gate::Kind(DotWriteKind::MoveTrack),
        BotOp::StartSession => Gate::Kind(DotWriteKind::StartSession),
        BotOp::SendMessage => Gate::Kind(DotWriteKind::SendMessage),
        BotOp::CreateIssue | BotOp::ReviewIdea => Gate::IdeaIssue,
        BotOp::ReportDeckIssue => Gate::Always,
        BotOp::EnqueuePr => Gate::Enqueue { auto: enqueue },
    }
}

/// 聞かない設定でも、聞く場合。
fn still_asks(op: BotOp) -> Option<&'static str> {
    match op {
        BotOp::StartSession => Some("採用（Todo・作業中・Preview）していない Track の作業は聞く"),
        BotOp::SendMessage => Some("企画の分からないセッションに送るときは聞く"),
        BotOp::CreateIssue => Some("採用（Todo・作業中・Preview）した Track に付ける Issue は聞く"),
        BotOp::CreateTrack
        | BotOp::MoveTrack
        | BotOp::ReviewIdea
        | BotOp::ReportDeckIssue
        | BotOp::EnqueuePr => None,
    }
}

/// 企画の、種類ごとの決まり。`go_ahead` は「使っていいよ」が切れる時刻。
fn ops_of(
    state: &StoredState,
    project: &ProjectId,
    go_ahead: Option<Timestamp>,
    enqueue: bool,
) -> Vec<OpDelegation> {
    let of = |op| {
        let gate = gate_of(op, enqueue);
        let projects = Some(std::slice::from_ref(project));
        let basis = charter::unasked(gate, projects, state, || go_ahead.is_some());
        OpDelegation {
            op,
            reach: charter::reach(op),
            asks: basis.is_none(),
            basis,
            until: go_ahead.filter(|_| basis == Some(ActBasis::GoAhead)),
            still_asks: still_asks(op).filter(|_| basis.is_some()).map(Into::into),
        }
    };
    BotOp::ALL.into_iter().map(of).collect()
}

impl Service {
    /// 企画のマージキューが、どれも bot の頼みを聞かずに入れる設定か。キューがなければ偽。
    fn enqueues_unasked(&self, project: &ProjectId) -> bool {
        let Some(queue) = self.merge_queue.get() else {
            return false;
        };
        let mut repos = queue
            .repos
            .iter()
            .filter(|repo| &repo.project == project)
            .peekable();
        repos.peek().is_some() && repos.all(|repo| repo.dot_enqueue_auto)
    }

    /// bot の書き込みを、いま聞かずに行うかと、聞かずに行ったもの。
    pub fn delegation(&self, query: &DelegationQuery) -> Result<Delegation, ApiError> {
        let state = lock(&self.inner).store.state()?;
        let only = query.project.as_ref();
        if let Some(id) = only
            && !state.projects.iter().any(|project| &project.id == id)
        {
            return Err(not_found(format!("企画 {id}")));
        }
        let go_ahead = self.devices.go_ahead_until();
        let projects = state
            .projects
            .iter()
            .map(|project| &project.id)
            .filter(|id| only.is_none_or(|only| only == *id))
            .map(|id| ProjectDelegation {
                project: id.clone(),
                ops: ops_of(&state, id, go_ahead, self.enqueues_unasked(id)),
                work_autonomy: self
                    .work_autonomy
                    .get()
                    .is_some_and(|settings| settings.of(id).is_some()),
            })
            .collect();
        Ok(Delegation {
            at: self.clock.now(),
            go_ahead_until: go_ahead,
            overnight_until: self.overnight().active.map(|night| night.until),
            projects,
            acts: self.delegated_acts(only)?,
        })
    }
}
