//! 独立レビューが終わらないために止まっている PR（#901）。
//!
//! 今の head がレビューを通るまで merge させない（[`super::withdraw::withheld`]）ので、レビューの方が止まると、
//! PR は黙って止まる。定期の処理のたびに、待っていても進まないかもしれない PR をここに書き出す。続いた長さは
//! 止まりの見張り（`service/stall_watch.rs`）が数え、1時間続いたら利用者に知らせる。
//!
//! - 今の head をまだ読み終えていないか、通したあとキューに入れられずにいる：順番待ち（差し戻しのあと題か本文を
//!   直したものも）、読んでいる途中、読めないので読み直している、判断中。
//! - `merge:held` が付いたまま、Deck が読まない PR に変わった（[`super::gate`]。Track を Done にした、など）。
//! - レビューは通ったのに、キューから外れて `merge:held` だけが残っている。
//! - キューで待っているのに、自動マージが無効のまま（[`not_turned_on`]、#2207）。GitHub Actions が動かないとき、
//!   リポジトリで自動マージを許していないとき、人が外したとき、`merge:held` を外せないとき。
//!
//! 差し戻しは作業セッションに知らせ、決まりの見送りはカードに出ているので、入れない。ただし、前の head に戻した PR
//! では、カードに別の head の記録が出るので、どちらも入れる。Draft はまだ merge する
//! ものではないので、入れない。

use std::collections::{HashMap, HashSet};

use deck_api::PrReviewState;
use deck_sources::QueuePr;
use deck_store::StoredState;

use super::conflicts::{CONFLICT_LABEL, has_label};
use super::reread::TextAsk;
use super::rules::declared_hold;
use super::withdraw::{entered_by, entries_of_head, held, last_entry, latest_review, not_ours};
use super::*;

/// 進まないかもしれない PR の1件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stuck {
    pub(crate) project: ProjectId,
    pub(crate) pr: GitHubItem,
    pub(crate) title: String,
    /// レビューは済み、キューで自動マージを待っている。レビューを待つ止まりとは別に数える。
    pub(crate) in_queue: bool,
    /// 進まない理由。
    pub(crate) why: String,
}

/// 今の一覧（[`Service::stuck_prs`]）。
#[derive(Debug, Clone, Default)]
pub(crate) struct StuckPrs {
    pub(crate) prs: Vec<Stuck>,
    /// 起動してからか停止・保護を解いてから、まだ見ていないリポジトリ（`owner/name`、小文字）。
    pub(crate) unseen: HashSet<String>,
}

/// リポジトリごとの、最後の定期の処理で見た一覧。起動してからと、停止を解いてから、まだ見ていなければ入れない。
pub(super) type StuckLists = HashMap<String, Vec<Stuck>>;

/// キューで待つ件の PR なのに、自動マージが無効で、検査が通っても merge されないか。止めてある PR（`hold`・`WIP:`・
/// `merge:conflict`・Draft）は、わけがほかに出ているので `false`。待つ件に残る `merge:held` は Deck の付け外しの
/// 途中で、ほかには出ないので数える（引き戻しの途中の PR は、呼ぶ側が除く）。独立レビューのないリポジトリでは、
/// 自動マージを見届けないので `false`。
pub(super) fn not_turned_on(config: &QueueRepo, pr: &QueuePr) -> bool {
    config.agent_review
        && pr.state == PrState::Open
        && !pr.auto_merge
        && pr.labels.contains(&config.label)
        && !has_label(pr, CONFLICT_LABEL)
        && declared_hold(pr).is_none()
}

/// キューで待つ件 `entry` の `pr` が進まない理由。進むか、ほかで知らせていれば `None`。
fn why_in_queue(
    state: &StoredState,
    config: &QueueRepo,
    pr: &QueuePr,
    entry: &MergeQueueEntry,
) -> Option<String> {
    let passed = match entered_by(state, entry) {
        Some(_) => "レビューは通って",
        None => "",
    };
    let left = match held(pr) {
        true => {
            "`merge:held` も外せていない（merge 先との衝突、GitHub の障害、ラベルを変える権限を確かめる）。"
        }
        false => "",
    };
    not_turned_on(config, pr).then(|| {
        format!(
            "{passed}キューにあるが、自動マージが有効になっていない。{left}GitHub Actions が動いているか（支払い・\
             利用上限）、PR の作者が `auto-merge.yml` の許可リストにあるか、リポジトリの設定で自動マージを許しているかを\
             確かめる。急ぐなら GitHub で merge する。止めておくなら `hold` ラベルを付ける"
        )
    })
}

/// キューにない `pr` が進まない理由。進むか、ほかで知らせていれば `None`。`text_ask` は、本文だけの直しを読み直すかを
/// 聞いた様子。
fn why(
    queue: &MergeQueue,
    state: &StoredState,
    config: &QueueRepo,
    pr: &QueuePr,
    text_ask: &dyn Fn(&PrReview) -> TextAsk,
) -> Option<String> {
    if pr.state != PrState::Open || not_ours(state, config, pr) {
        return None;
    }
    let of_head = |r: &&PrReview| {
        same_repo(r.pr.repo(), &config.repo)
            && r.pr.number().0 == pr.number
            && r.base == config.base
            && r.head_sha == pr.head_sha
            && r.state != PrReviewState::Closed
    };
    let here = state.pr_reviews.iter().rev().find(of_head);
    // 利用者がこの head をカードから外した件は `Removed` で、レビューの記録は「入れた」のまま。自分で外したので
    // 知らせない。
    if here.is_some_and(|r| {
        r.state == PrReviewState::Enqueued
            && entries_of_head(state, config, pr, r).any(|e| e.state == MergeQueueState::Removed)
    }) {
        return None;
    }
    if !config.auto_enqueue {
        return held(pr)
            .then(|| "自動でキューに入れない設定なのに、`merge:held` が残っている".into());
    }
    if let Err(why) = (queue.pr_gate)(state, &config.repo, pr) {
        return held(pr).then(|| format!("Deck が読まない PR になった（{why}）"));
    }
    const WAITS: &str = "レビューの順番を待っている";
    let Some(review) = here else {
        return Some(WAITS.into());
    };
    let message = || review.message.clone().unwrap_or("レビュー中".into());
    // 前の head に戻した PR のカードには、あとから読んだ別の head の記録が出る。差し戻しや見送りも、ここで知らせる。
    let returned = latest_review(state, config, pr).is_some_and(|latest| latest.id != review.id);
    match review.state {
        PrReviewState::Reviewing | PrReviewState::Judging => Some(message()),
        PrReviewState::Declined => {
            // 何度も差し戻した変更は、読み直すかを利用者に聞く（[`super::reread`]）。聞いている間は知らせない。
            let limited = super::reread::text_is_not_enough(&state.pr_reviews, review);
            let waits = match limited.then(|| text_ask(review)) {
                Some(TextAsk::Waiting) => return None,
                Some(TextAsk::Allowed) => true,
                Some(TextAsk::Stop) => false,
                Some(TextAsk::New | TextAsk::Closed) | None => super::reread::wanted(review, pr),
            };
            match waits {
                true => Some(WAITS.into()),
                false => returned.then(|| "前にレビューで差し戻した変更に戻っている".into()),
            }
        }
        PrReviewState::Held if returned => Some(review.judgment.clone().unwrap_or_else(message)),
        PrReviewState::Enqueued if returned && !pr.auto_merge => {
            Some("前にレビューを通した変更に戻ったが、キューに入れ直せていない".into())
        }
        PrReviewState::Enqueued if held(pr) => {
            Some("レビューは通ったが、キューから外れて `merge:held` が残っている".into())
        }
        _ => None,
    }
}

impl Service {
    /// `open`（この回に読んだ開いている PR）から、進まないかもしれない PR を書き出す。`unfinished` は、この回に
    /// 引き戻しか入れ直しを終えられなかった PR で、キューで待つものには数えない。
    pub(super) fn note_stuck(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        state: &StoredState,
        open: &[QueuePr],
        unfinished: &[u32],
    ) {
        // 読めなければ、待っているものとして出す。
        let text_ask = |review: &PrReview| self.text_ask(review).unwrap_or(TextAsk::New);
        let list = open
            .iter()
            .filter_map(|pr| {
                let waiting = last_entry(state, config, pr)
                    .filter(|entry| entry.state == MergeQueueState::Waiting);
                let why = match waiting {
                    Some(_) if unfinished.contains(&pr.number) => return None,
                    Some(entry) => why_in_queue(state, config, pr, entry)?,
                    None => why(queue, state, config, pr, &text_ask)?,
                };
                Some(Stuck {
                    project: config.project.clone(),
                    pr: GitHubItem::new(config.repo.clone(), IssueNumber(pr.number)),
                    title: pr.title.clone(),
                    in_queue: waiting.is_some(),
                    why,
                })
            })
            .collect();
        lock(&queue.stuck).insert(super::conflicts::repo_name(config), list);
    }

    /// 停止中と保護中は、レビューを通しても入れない。止まりには数えず、再開したあとに見直す。
    pub(super) fn forget_stuck(&self, queue: &MergeQueue, config: &QueueRepo) {
        lock(&queue.stuck).remove(&super::conflicts::repo_name(config));
    }

    /// 独立レビューを使うリポジトリの、進まないかもしれない PR。
    pub(in crate::service) fn stuck_prs(&self) -> StuckPrs {
        let mut found = StuckPrs::default();
        let Some(queue) = self.merge_queue.get() else {
            return found;
        };
        let lists = lock(&queue.stuck);
        for config in queue.repos.iter().filter(|config| config.agent_review) {
            let name = super::conflicts::repo_name(config);
            match lists.get(&name) {
                Some(list) => found.prs.extend_from_slice(list),
                None => {
                    found.unseen.insert(name);
                }
            }
        }
        found
    }
}
