//! レビューを通してキューに入れた PR を、merge される前に引き戻す。
//!
//! 待つ決まり（[`super::rules`]）と独立レビューは、キューに入れる前に確かめる。入れるときに PR は Ready に
//! なり、GitHub の自動マージ（`.github/workflows/auto-merge.yml`）が有効になるので、そのあとで事情が
//! 変わっても、必須のチェックが通れば merge される。GitHub は書き込み権のある人の push では自動マージを
//! 外さない。そこで、キューにある件を定期の処理のたびに見直し、次のどれかなら自動マージを外し、キューの
//! ラベルを外して、件を「外した」にする。
//!
//! 1. **待たせた**：前の Track か本文の `前: #123` がまだ終わっていない、`hold` ラベルか `WIP:` の題が
//!    付いた。レビューは「見送り」に戻し、理由がなくなれば読み直さずに入れ直す。
//! 2. **中身が変わる push**：変えた行か題・本文が、レビューを通したものと違う。新しい head を読み直し、
//!    通れば入れ直す。develop を取り込んだだけの push では外さない。
//! 3. **Draft に戻した**：Ready に戻るまで見送る。Deck が Ready にはしない。
//!
//! 入れ直すときは PR がもう Ready なので `ready_for_review` は起きない。`auto-merge.yml` が、キューの
//! ラベルが付いたときにも自動マージを有効にする。
//!
//! 1 と 2 は、レビューを通して Deck が入れた件だけにする。利用者がカードから入れた件は、利用者の承認なので
//! 決まりでは外さない。自動マージを先に外し、外せなければ件を残して次の回にやり直す。

use deck_api::PrReviewState;
use deck_sources::QueuePr;

use super::*;

/// Draft に戻した PR を見送る理由。
const DRAFT_REASON: &str = "Draft に戻されたので見送った。Ready にすれば入れる";

/// キューから引き戻す理由。
enum Why {
    /// 今は入れない。理由がなくなれば、同じレビューのまま入れ直す。
    Hold(String),
    /// レビューしていない変更が push された。
    Changed,
    /// 利用者か dot が入れた PR が Draft に戻った。
    Draft,
}

/// Deck が一度キューに入れた（Ready だった）PR を、だれかが Draft に戻したか。Deck はこれを Ready に
/// 戻さない。
pub(super) fn returned_to_draft(pr: &QueuePr, review: &PrReview) -> Option<String> {
    (pr.state == PrState::Draft && review.entry.is_some()).then(|| DRAFT_REASON.to_string())
}

/// `pr` の、一番新しいレビューの記録。
fn latest_review<'a>(
    state: &'a StoredState,
    item: &GitHubItem,
    base: &str,
) -> Option<&'a PrReview> {
    let mut reviews = state.pr_reviews.iter().rev();
    reviews.find(|r| &r.pr == item && r.base == base)
}

/// Deck が merge を止めている PR か：今の記録が見送りか、一度キューから外れていて、今の head がまだ
/// レビューを通っていない。キューにある件と、Deck が入れたことのない PR は止めていない。
pub(super) fn withheld(state: &StoredState, config: &QueueRepo, pr: &QueuePr) -> bool {
    if !config.agent_review {
        return false;
    }
    let item = GitHubItem::new(config.repo.clone(), IssueNumber(pr.number));
    let entries: Vec<&MergeQueueEntry> = in_repo(&state.merge_queue, config)
        .filter(|e| e.pr == item)
        .collect();
    if entries.iter().any(|e| e.state == MergeQueueState::Waiting) {
        return false;
    }
    let Some(review) = latest_review(state, &item, &config.base) else {
        return false;
    };
    let passed = review.state == PrReviewState::Enqueued && review.head_sha == pr.head_sha;
    review.state == PrReviewState::Held || (!entries.is_empty() && !passed)
}

impl Service {
    /// キューにある件を見直し、入れたままにできないものを引き戻す。`open` はこの回に読んだ開いている PR で、
    /// 引き戻した PR のラベルと自動マージの欄も、この回の残りの処理のために直す。
    pub(super) fn withdraw_unfit(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: &mut [QueuePr],
    ) -> Result<(), StoreError> {
        let state = lock(&self.inner).store.state()?;
        for entry in in_repo(&state.merge_queue, config) {
            if entry.state != MergeQueueState::Waiting {
                continue;
            }
            let number = entry.pr.number().0;
            let Some(at) = open.iter().position(|pr| pr.number == number) else {
                continue;
            };
            // ラベルのない件は、だれかが外したものとして [`Service::follow`] が終わらせる。
            if !open[at].labels.contains(&config.label) {
                continue;
            }
            let review = latest_review(&state, &entry.pr, &entry.base)
                .filter(|r| config.agent_review && r.entry.as_ref() == Some(&entry.id));
            let Some(why) = self.unfit(queue, config, &state, (entry, review), &open[at], open)
            else {
                continue;
            };
            if !self.stop_merge(queue, config, &mut open[at]) {
                continue;
            }
            let message = match why {
                Why::Hold(reason) => {
                    if let Some(review) = review {
                        let mut review = review.clone();
                        review.state = PrReviewState::Held;
                        review.updated_at = self.clock.now();
                        review.judgment = Some(reason.clone());
                        review.message =
                            Some("決まりに当たるので、キューから外した。外れたら入れ直す".into());
                        self.save_review(&review)?;
                    }
                    format!("キューから外した：{reason}")
                }
                Why::Changed => {
                    "レビューしていない変更が push されたので、キューから外した。読み直して、通れば入れ直す"
                        .into()
                }
                Why::Draft => "Draft に戻されたので、キューから外した。入れるときは、Ready にしてから\
                               もう一度キューに入れる"
                    .into(),
            };
            self.finish(entry.clone(), MergeQueueState::Removed, message)?;
        }
        Ok(())
    }

    /// キューに入れたままにできない理由。`review` は、この件を入れたレビューの記録（利用者か dot が入れた件
    /// では `None`）。
    fn unfit(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        state: &StoredState,
        (entry, review): (&MergeQueueEntry, Option<&PrReview>),
        pr: &QueuePr,
        open: &[QueuePr],
    ) -> Option<Why> {
        let Some(review) = review else {
            return (pr.state == PrState::Draft).then_some(Why::Draft);
        };
        if let Some(reason) = returned_to_draft(pr, review)
            .or_else(|| super::rules::wait_reason(state, &config.repo, pr, open))
        {
            return Some(Why::Hold(reason));
        }
        // 件の head は [`Service::follow`] が追うので、同じ head の差分は1度しか読まない。
        (entry.head_sha != pr.head_sha && !queue.same_as_passed(&config.repo, pr))
            .then_some(Why::Changed)
    }

    /// PR の自動マージとキューのラベルを外す。できなければログに出して `false`（次の回にやり直す）。
    fn stop_merge(&self, queue: &MergeQueue, config: &QueueRepo, pr: &mut QueuePr) -> bool {
        if !self.stop_auto_merge(queue, config, pr) {
            return false;
        }
        pr.auto_merge = false;
        if let Err(error) = queue
            .github
            .remove_label(&config.repo, pr.number, &config.label)
        {
            eprintln!(
                "deck-service: マージキュー {}/{} の #{} のラベルを外せない（次の回にやり直す）: {error}",
                config.repo.owner, config.repo.name, pr.number
            );
            return false;
        }
        pr.labels.retain(|label| label != &config.label);
        true
    }

    fn stop_auto_merge(&self, queue: &MergeQueue, config: &QueueRepo, pr: &QueuePr) -> bool {
        if !pr.auto_merge {
            return true;
        }
        let result = queue.github.set_auto_merge(&config.repo, pr.number, false);
        if let Err(error) = &result {
            eprintln!(
                "deck-service: マージキュー {}/{} の #{} の自動マージを外せない（次の回にやり直す）: {error}",
                config.repo.owner, config.repo.name, pr.number
            );
        }
        result.is_ok()
    }

    /// Deck が止めている PR（[`withheld`]）で有効になっている自動マージを外す。ワークフローが遅れて有効に
    /// したとき、題の変更や `ready_for_review` で有効にし直したときのため、定期の処理のたびに見る。
    pub(super) fn keep_withheld(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: &[QueuePr],
    ) -> Result<(), StoreError> {
        if !open.iter().any(|pr| pr.auto_merge) {
            return Ok(());
        }
        let state = lock(&self.inner).store.state()?;
        for pr in open.iter().filter(|pr| withheld(&state, config, pr)) {
            self.stop_auto_merge(queue, config, pr);
        }
        Ok(())
    }
}
