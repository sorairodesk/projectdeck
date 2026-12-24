//! 独立レビューを通らないまま Deck が止めている PR のうち、待っていても進まないもの（#901）。
//!
//! 今の head がレビューを通るまで merge させない（[`super::withdraw::withheld`]）ので、レビューの方が止まると、
//! PR は黙って止まる。止まりの見張り（`service/stall_watch.rs`）が、ここの一覧を利用者に知らせる。差し戻しは
//! 作業セッションに、決まりの見送りはカードに出ているので、ここには入れない。
//!
//! 1. 読み始めてから [`STUCK_SECS`] 秒たっても結果が出ない head（読めないので読み直している、順番待ち）。
//! 2. 止めたあとで、Deck が読まない PR に変わったもの（[`super::gate`]。Track を Done にした、しまった、など）。
//!    読まないので、レビューは進まない。

use std::collections::HashMap;

use deck_api::PrReviewState;
use deck_sources::QueuePr;
use deck_store::StoredState;

use super::withdraw::{held, withheld};
use super::*;

/// 知らせるまでの長さ（1時間）。レビューに失敗したら10分おきに読み直すので、5回ほど続けて読めなかったころ。
pub(crate) const STUCK_SECS: i64 = 60 * 60;

/// 進まない PR の1件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stuck {
    pub(crate) project: ProjectId,
    pub(crate) pr: GitHubItem,
    pub(crate) title: String,
    pub(crate) since: Timestamp,
    /// 進まない理由。
    pub(crate) why: String,
}

/// 読まない PR に変わったのに止めている PR（リポジトリと番号）の覚え。再起動したら数え直す。
pub(super) type Orphans = HashMap<(String, u32), Stuck>;

impl Service {
    /// `open`（この回に読んだ開いている PR）のうち、止めているのに読まない PR を覚え直す。
    pub(super) fn note_orphans(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        state: &StoredState,
        open: &[QueuePr],
    ) {
        let name = super::conflicts::repo_name(config);
        let now = self.clock.now();
        let mut orphans = lock(&queue.orphans);
        let mut before: Orphans = orphans.extract_if(|(repo, _), _| *repo == name).collect();
        for pr in open {
            if !held(pr) || !withheld(queue, state, config, pr) {
                continue;
            }
            let Err(why) = (queue.pr_gate)(state, &config.repo, pr) else {
                continue;
            };
            let id = (name.clone(), pr.number);
            let since = before.remove(&id).map_or(now, |stuck| stuck.since);
            let stuck = Stuck {
                project: config.project.clone(),
                pr: GitHubItem::new(config.repo.clone(), IssueNumber(pr.number)),
                title: pr.title.clone(),
                since,
                why: format!("Deck が読まない PR になった（{why}）"),
            };
            orphans.insert(id, stuck);
        }
    }

    /// [`STUCK_SECS`] 秒より長く進まない PR。独立レビューを使うリポジトリだけを見る。
    pub(in crate::service) fn stuck_reviews(
        &self,
        state: &StoredState,
        now: Timestamp,
    ) -> Vec<Stuck> {
        let Some(queue) = self.merge_queue.get() else {
            return Vec::new();
        };
        let mut stuck: Vec<Stuck> = lock(&queue.orphans).values().cloned().collect();
        stuck.sort_by_key(|s| s.pr.number());
        let reads = |review: &PrReview| {
            queue.repos.iter().any(|config| {
                config.auto_enqueue
                    && config.agent_review
                    && config.base == review.base
                    && same_repo(&config.repo, review.pr.repo())
            })
        };
        for review in super::review::latest_reviews(state.pr_reviews.clone()) {
            if review.state != PrReviewState::Reviewing
                || !reads(&review)
                || stuck.iter().any(|s| s.pr == review.pr)
            {
                continue;
            }
            let why = review.message.unwrap_or_else(|| "レビュー中".into());
            stuck.push(Stuck {
                project: review.project,
                pr: review.pr,
                title: review.title,
                since: review.started_at,
                why,
            });
        }
        stuck.retain(|s| s.since.secs_until(now) >= STUCK_SECS);
        stuck
    }
}
