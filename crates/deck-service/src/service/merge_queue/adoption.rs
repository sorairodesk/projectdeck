//! Track を Todo に上げれば、Deck が読み始める PR（#2209）。
//!
//! 採用していない（Idea の）Track で始めた作業の PR は、[`super::gate`] が通さず、独立レビューもキューも始まらない。
//! 「Todo に上げると始まる」と利用者に言ってよいのは、上げれば本当に始まる PR だけなので、その判定をここ1か所に置く。
//! 止まりの見張り（`service/stall_watch.rs`）と「外部 PR」の一覧（[`super::external`]）が使う。
//!
//! 上げたつもりの状態で [`super::gate`] を通るかを見るので、Deck の作業がつながらない PR、別のブランチから出た PR、
//! ほかに Done の Track がつながる PR は入らない。自動の流れのない設定、merge 先の違う PR、もうキューにあるか今の head を
//! 入れたことのある PR、止めてある（`hold`・`WIP:`）PR も、上げるだけでは始まらないので入れない。
//!
//! いちど採用して読ませ、今の head を差し戻したか見送った PR も入れない。本文を直したか、見送りのわけが解けていれば、
//! 上げると始まることもあるが、ここでは決められない（知らせないだけで、誤った案内はしない）。

use std::collections::{HashMap, HashSet};

use deck_api::TrackId;

use super::notices::works_of_pr;
use super::*;

/// 上げれば読み始める PR の1件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Unadopted {
    /// PR がつながる Track（採用したものも含む）。
    pub(crate) tracks: Vec<TrackId>,
    /// Draft を読まない設定なので、Ready にもする。
    pub(crate) needs_ready: bool,
}

impl Unadopted {
    /// 次の一手。
    pub(crate) fn next_step(&self) -> &'static str {
        match self.needs_ready {
            true => "Todo に上げて、PR を Ready にすると始まる",
            false => "Todo に上げると始まる",
        }
    }
}

/// 今の一覧（[`Service::unadopted_prs`]）。
#[derive(Debug, Clone, Default)]
pub(crate) struct UnadoptedPrs {
    /// [`notices::repo_key`] ごと。
    pub(crate) prs: HashMap<String, Unadopted>,
    /// 起動してからか停止・保護を解いてから、まだ見ていないリポジトリ（`owner/name`、小文字）。
    pub(crate) unseen: HashSet<String>,
}

/// リポジトリと merge 先ごとの、最後の定期の処理で見た一覧。
pub(super) type UnadoptedLists = HashMap<(String, String), Vec<(String, Unadopted)>>;

/// Idea の Track を、どれも Todo に上げたつもりの状態。
pub(super) fn all_adopted(state: &StoredState) -> StoredState {
    let mut adopted = state.clone();
    for track in &mut adopted.tracks {
        if track.column == Column::Idea {
            track.column = Column::Todo;
        }
    }
    adopted
}

/// `pr` が、つながる Track が Idea にあるせいで読まれず、上げれば読み始めるものか。`adopted` は `state` の
/// [`all_adopted`]。
pub(super) fn starts_once_adopted(
    gate: &dyn Fn(&StoredState, &RepoRef, &QueuePr) -> Result<(), String>,
    state: &StoredState,
    adopted: &StoredState,
    config: &QueueRepo,
    pr: &QueuePr,
) -> Option<Unadopted> {
    if !config.auto_enqueue
        || pr.base != config.base
        || !matches!(pr.state, PrState::Open | PrState::Draft)
        || rules::declared_hold(pr).is_some()
    {
        return None;
    }
    let item = GitHubItem::new(config.repo.clone(), IssueNumber(pr.number));
    let works: Vec<&WorkRef> = works_of_pr(state, &item).collect();
    let tracks = gate::tracks_of_pr(state, &item, &works);
    if !tracks.iter().any(|t| t.column == Column::Idea) {
        return None;
    }
    let same = |other: &GitHubItem| {
        same_repo(other.repo(), item.repo()) && other.number() == item.number()
    };
    let entered = state
        .merge_queue
        .iter()
        .any(|e| same(&e.pr) && (e.state == MergeQueueState::Waiting || e.head_sha == pr.head_sha));
    let refused = state.pr_reviews.iter().any(|r| {
        same(&r.pr)
            && r.head_sha == pr.head_sha
            && matches!(r.state, PrReviewState::Declined | PrReviewState::Held)
    });
    if entered || refused || gate(adopted, &config.repo, pr).is_err() {
        return None;
    }
    Some(Unadopted {
        tracks: tracks.iter().map(|t| t.id.clone()).collect(),
        needs_ready: pr.state == PrState::Draft && !(config.agent_review && config.review_drafts),
    })
}

impl Service {
    /// `open`（この回に読んだ開いている PR）から、上げれば読み始める PR を書き出す。
    pub(super) fn note_unadopted(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: &[QueuePr],
    ) -> Result<(), StoreError> {
        if !config.auto_enqueue {
            return Ok(());
        }
        let state = lock(&self.inner).store.state()?;
        let adopted = all_adopted(&state);
        let found = |pr: &QueuePr| {
            let waits = starts_once_adopted(&*queue.pr_gate, &state, &adopted, config, pr)?;
            let item = GitHubItem::new(config.repo.clone(), IssueNumber(pr.number));
            Some((notices::repo_key(&item), waits))
        };
        let list = open.iter().filter_map(found).collect();
        lock(&queue.unadopted).insert(list_key(config), list);
        Ok(())
    }

    /// 停止中と保護中は読み始めないので、忘れる。再開したあとに見直す。
    pub(super) fn forget_unadopted(&self, queue: &MergeQueue, config: &QueueRepo) {
        lock(&queue.unadopted).remove(&list_key(config));
    }

    /// 上げれば読み始める PR。
    pub(in crate::service) fn unadopted_prs(&self) -> UnadoptedPrs {
        let mut found = UnadoptedPrs::default();
        let Some(queue) = self.merge_queue.get() else {
            return found;
        };
        let lists = lock(&queue.unadopted);
        for config in queue.repos.iter().filter(|config| config.auto_enqueue) {
            match lists.get(&list_key(config)) {
                Some(list) => found.prs.extend(list.iter().cloned()),
                None => {
                    found.unseen.insert(conflicts::repo_name(config));
                }
            }
        }
        found
    }

    /// 企画のリポジトリに、独立レビューか自動のキューがあるか（採用した Track の PR を Deck が読むか）。
    pub(in crate::service) fn reads_adopted(&self, project: &ProjectId, repo: &RepoRef) -> bool {
        self.merge_queue.get().is_some_and(|queue| {
            queue
                .repos
                .iter()
                .any(|c| c.auto_enqueue && &c.project == project && same_repo(&c.repo, repo))
        })
    }
}

fn list_key(config: &QueueRepo) -> (String, String) {
    (conflicts::repo_name(config), config.base.clone())
}
