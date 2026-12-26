//! bot の書き込みを、いま頼まれたら聞くかと、聞かずに行ったもの（`GET /v2/delegation`、#236）。
//!
//! 聞くかは、頼まれたときと同じ `charter.rs` の [`charter::unasked`] で決める。見る設定（[`gate_of`]）だけは、ここに
//! ある。記録は `delegated_acts.rs`。

use deck_api::*;
use deck_store::StoredState;

use super::dot_writes::Gate;
use super::merge_queue::QueueRepo;
use super::{Service, charter, lock, not_found};

/// 企画のマージキューの、`dot_enqueue` の設定。リポジトリごとに違うことがある。
#[derive(Debug, Default)]
struct Enqueue {
    /// 聞かずに入れるリポジトリがある。
    auto: bool,
    /// 聞くリポジトリ（`owner/repo`）。
    asks: Vec<String>,
}

/// `op` を頼まれたときに見る設定（`dot_writes.rs` の `resolve_dot_write`）。
fn gate_of(op: BotOp, enqueue: &Enqueue) -> Gate {
    match op {
        BotOp::CreateTrack => Gate::Kind(DotWriteKind::CreateTrack),
        BotOp::MoveTrack => Gate::Kind(DotWriteKind::MoveTrack),
        BotOp::StartSession => Gate::Kind(DotWriteKind::StartSession),
        BotOp::SendMessage => Gate::Kind(DotWriteKind::SendMessage),
        BotOp::CreateIssue | BotOp::ReviewIdea => Gate::IdeaIssue,
        BotOp::ReportDeckIssue => Gate::Always,
        BotOp::EnqueuePr => Gate::Enqueue { auto: enqueue.auto },
    }
}

/// 聞かない設定でも、聞く場合。
fn still_asks(op: BotOp, enqueue: &Enqueue) -> Option<String> {
    let text = match op {
        BotOp::StartSession => "採用（Todo・作業中・Preview）していない Track の作業は聞く",
        BotOp::SendMessage => {
            "始めたあとで採用から外れたか終わった作業、企画の分からないセッション、聞く設定の企画にもつないだセッションに送るときは聞く"
        }
        BotOp::CreateIssue => "採用（Todo・作業中・Preview）した Track に付ける Issue は聞く",
        BotOp::EnqueuePr => {
            let asks = (!enqueue.asks.is_empty()).then(|| enqueue.asks.join("、"));
            return asks.map(|repos| format!("{repos} の PR は聞く"));
        }
        BotOp::CreateTrack | BotOp::MoveTrack | BotOp::ReviewIdea | BotOp::ReportDeckIssue => {
            return None;
        }
    };
    Some(text.into())
}

/// 企画の、種類ごとの決まり。`go_ahead` は「使っていいよ」が切れる時刻。
fn ops_of(
    state: &StoredState,
    project: &ProjectId,
    go_ahead: Option<Timestamp>,
    enqueue: &Enqueue,
) -> Vec<OpDelegation> {
    let of = |op| {
        let projects = Some(std::slice::from_ref(project));
        let on = || go_ahead.is_some();
        let basis = charter::unasked(gate_of(op, enqueue), projects, state, on);
        OpDelegation {
            op,
            reach: charter::reach(op),
            asks: basis.is_none(),
            basis,
            until: go_ahead.filter(|_| basis == Some(ActBasis::GoAhead)),
            still_asks: still_asks(op, enqueue).filter(|_| basis.is_some()),
        }
    };
    BotOp::ALL.into_iter().map(of).collect()
}

impl Service {
    fn enqueue_of(&self, project: &ProjectId) -> Enqueue {
        let mut found = Enqueue::default();
        let repos = self.merge_queue.get().map(|queue| &queue.repos);
        let own = |repo: &&QueueRepo| &repo.project == project;
        for QueueRepo {
            repo,
            dot_enqueue_auto,
            ..
        } in repos.into_iter().flatten().filter(own)
        {
            match dot_enqueue_auto {
                true => found.auto = true,
                false => found.asks.push(format!("{}/{}", repo.owner, repo.name)),
            }
        }
        found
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
                ops: ops_of(&state, id, go_ahead, &self.enqueue_of(id)),
                work_autonomy: self
                    .work_autonomy
                    .get()
                    .is_some_and(|settings| settings.of(id).is_some()),
            })
            .collect();
        let waits = self.shown_waits(&state, only);
        // 記録を読めなくても、決まりは見せる。
        let (acts, acts_error) = match self.delegated_acts(&state, only) {
            Ok(acts) => (acts, None),
            Err(error) => (Vec::new(), Some(error.message)),
        };
        Ok(Delegation {
            at: self.clock.now(),
            go_ahead_until: go_ahead,
            overnight_until: self.overnight().active.map(|night| night.until),
            bot_paused: !self.bot_running(),
            projects,
            waits_unpermitted: waits.iter().filter(|wait| wait.unpermitted).count(),
            waits,
            acts,
            acts_error,
        })
    }
}
