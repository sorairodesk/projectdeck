//! 独立レビューが終わらないために止まっている PR（#901）。
//!
//! 今の head がレビューを通るまで merge させない（[`super::withdraw::withheld`]）ので、レビューの方が止まると、
//! PR は黙って止まる。定期の処理のたびに、待っていても進まないかもしれない PR をここに書き出す。続いた長さは
//! 止まりの見張り（`service/stall_watch.rs`）が数え、1時間続いたら利用者に知らせる。
//!
//! - 今の head をまだ読み終えていない：順番待ち、読んでいる途中、読めないので読み直している。
//! - `merge:held` が付いたまま、Deck が読まない PR に変わった（[`super::gate`]。Track を Done にした、など）。
//! - レビューは通ったのに、キューから外れて `merge:held` だけが残っている。
//!
//! 差し戻しは作業セッションに知らせ、決まりの見送りはカードに出ているので、入れない。Draft はまだ merge する
//! ものではないので、入れない。

use std::collections::HashMap;

use deck_api::PrReviewState;
use deck_sources::QueuePr;
use deck_store::StoredState;

use super::withdraw::{held, latest_review, not_ours};
use super::*;

/// 進まないかもしれない PR の1件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stuck {
    pub(crate) project: ProjectId,
    pub(crate) pr: GitHubItem,
    pub(crate) title: String,
    /// 進まない理由。
    pub(crate) why: String,
}

/// リポジトリごとの、最後の定期の処理で見た一覧。起動してからと、停止を解いてから、まだ見ていなければ入れない。
pub(super) type StuckLists = HashMap<String, Vec<Stuck>>;

/// `pr` が進まない理由。進むか、ほかで知らせていれば `None`。
fn why(
    queue: &MergeQueue,
    state: &StoredState,
    config: &QueueRepo,
    pr: &QueuePr,
) -> Option<String> {
    if pr.state != PrState::Open || not_ours(state, config, pr) {
        return None;
    }
    if !config.auto_enqueue {
        return held(pr).then(|| "自動でキューに入れない設定に変わった".into());
    }
    if let Err(why) = (queue.pr_gate)(state, &config.repo, pr) {
        return held(pr).then(|| format!("Deck が読まない PR になった（{why}）"));
    }
    let review = latest_review(state, config, pr)
        .filter(|r| r.head_sha == pr.head_sha && r.state != PrReviewState::Closed);
    match review.map(|r| (r.state, r.message.as_deref())) {
        None => Some("レビューの順番を待っている".into()),
        Some((PrReviewState::Reviewing, message)) => Some(message.unwrap_or("レビュー中").into()),
        Some((PrReviewState::Enqueued, _)) if held(pr) => {
            Some("レビューは通ったが、キューから外れて `merge:held` が残っている".into())
        }
        Some(_) => None,
    }
}

impl Service {
    /// `open`（この回に読んだ開いている PR）から、進まないかもしれない PR を書き出す。
    pub(super) fn note_stuck(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        state: &StoredState,
        open: &[QueuePr],
    ) {
        let list = open
            .iter()
            .filter_map(|pr| {
                Some(Stuck {
                    project: config.project.clone(),
                    pr: GitHubItem::new(config.repo.clone(), IssueNumber(pr.number)),
                    title: pr.title.clone(),
                    why: why(queue, state, config, pr)?,
                })
            })
            .collect();
        lock(&queue.stuck).insert(super::conflicts::repo_name(config), list);
    }

    /// 停止中と保護中は、レビューを通しても入れない。止まりには数えず、再開したあとに見直す。
    pub(super) fn forget_stuck(&self, queue: &MergeQueue, config: &QueueRepo) {
        lock(&queue.stuck).remove(&super::conflicts::repo_name(config));
    }

    /// 進まないかもしれない PR。独立レビューを使うリポジトリのどれかをまだ見ていなければ `None`。
    pub(in crate::service) fn stuck_prs(&self) -> Option<Vec<Stuck>> {
        let Some(queue) = self.merge_queue.get() else {
            return Some(Vec::new());
        };
        let lists = lock(&queue.stuck);
        let mut all = Vec::new();
        for config in queue.repos.iter().filter(|config| config.agent_review) {
            all.extend_from_slice(lists.get(&super::conflicts::repo_name(config))?);
        }
        Some(all)
    }
}
