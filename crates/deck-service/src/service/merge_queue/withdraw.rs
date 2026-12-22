//! レビューを通してキューに入れた PR を、merge される前に引き戻す。
//!
//! 待つ決まり（[`super::rules`]）と独立レビューは、キューに入れる前に確かめる。入れるときに PR は Ready に
//! なり、GitHub の自動マージ（`.github/workflows/auto-merge.yml`）が有効になるので、そのあとで事情が
//! 変わっても、必須のチェックが通れば merge される。GitHub は書き込み権のある人の push では自動マージを
//! 外さない。そこで、キューにある件を定期の処理のたびに見直し、次のどれかなら引き戻す。
//!
//! 1. **待たせた**：前の Track か本文の `前: #123` がまだ終わっていない、`hold` ラベルか `WIP:` の題が
//!    付いた。レビューは「見送り」に戻し、理由がなくなれば読み直さずに入れ直す。
//! 2. **中身が変わる push**：レビューを通したものと違う（[`super::prechecks::change_print`]）。新しい head を
//!    読み直し、通れば入れ直す。develop を取り込んだだけの push では外さない。
//! 3. **人が Draft に戻した**：人が Ready に戻すまで見送る。そのあと push があっても、Deck は Ready に
//!    しない。
//!
//! 引き戻すときは PR を Draft に下げ、[`HELD_LABEL`] を付ける。自動マージを外すだけでは、遅れて動いた
//! ワークフローがまた有効にすると merge されうるが、Draft の PR は GitHub が merge しない。入れ直すときは
//! 最初に入れるときと同じく Ready にするので、`ready_for_review` で自動マージが有効になる。ラベルは
//! 「Deck が下げた」印で、人が戻した Draft と見分け、再起動のあとも残る。
//!
//! 1 と 2 は、レビューを通して Deck が入れた件だけにする。利用者がカードから入れた件は、利用者の承認なので
//! 決まりでは外さない。GitHub の操作に失敗したら、件を残して次の回にやり直す。

use deck_api::PrReviewState;
use deck_sources::QueuePr;

use super::*;

/// Deck が Draft に下げた PR に付けるラベル。
pub(crate) const HELD_LABEL: &str = "merge:held";

/// 人が Draft に戻した PR を見送る理由。
const DRAFT_REASON: &str = "Draft に戻されたので見送った。Ready にすれば入れる";

/// 引き戻しの途中で止まり、もう理由がなくなっていたとき。外し終えれば、次の判断で入れ直す。
const UNFINISHED_REASON: &str = "引き戻しの途中だったので、外し終えてから決め直す";

/// キューから引き戻す理由。
enum Why {
    /// 今は入れない。理由がなくなれば、同じレビューのまま入れ直す。
    Hold(String),
    /// レビューしていない変更が push された。
    Changed,
    /// 利用者か dot が入れた PR が Draft に戻った。
    Draft,
}

fn held(pr: &QueuePr) -> bool {
    pr.labels.iter().any(|l| l.eq_ignore_ascii_case(HELD_LABEL))
}

/// Deck が引き戻して Draft に下げた PR か。下げる前は Ready だったので、Draft でもレビューと判断を続ける。
pub(super) fn parked(pr: &QueuePr) -> bool {
    pr.state == PrState::Draft && held(pr)
}

/// 一度キューに入った（Ready だった）PR を、人が Draft に戻したか。戻したあとの push でも変わらない。
pub(super) fn returned_to_draft(
    state: &StoredState,
    config: &QueueRepo,
    pr: &QueuePr,
) -> Option<String> {
    let returned =
        pr.state == PrState::Draft && !held(pr) && last_entry(state, config, pr).is_some();
    returned.then(|| DRAFT_REASON.to_string())
}

/// `pr` の、一番新しいキューの件。
fn last_entry<'a>(
    state: &'a StoredState,
    config: &'a QueueRepo,
    pr: &QueuePr,
) -> Option<&'a MergeQueueEntry> {
    in_repo(&state.merge_queue, config)
        .filter(|e| e.pr.number().0 == pr.number)
        .max_by_key(|e| e.enqueued_at)
}

/// この件を入れたレビューの記録。利用者か dot が入れた件では `None`。
fn entered_by<'a>(state: &'a StoredState, entry: &MergeQueueEntry) -> Option<&'a PrReview> {
    let mut reviews = state.pr_reviews.iter().rev();
    reviews.find(|r| r.entry.as_ref() == Some(&entry.id))
}

/// Deck が merge を止めている PR か：今の記録が見送りか、Deck が入れたキューの件が終わっていて、今の head が
/// まだレビューを通っていない。キューにある件と、最後に利用者か dot が入れた PR は止めていない。
fn withheld(state: &StoredState, config: &QueueRepo, pr: &QueuePr) -> bool {
    let last = last_entry(state, config, pr);
    if last.is_some_and(|e| e.state == MergeQueueState::Waiting || entered_by(state, e).is_none()) {
        return false;
    }
    let mut reviews = state.pr_reviews.iter().rev();
    let latest = reviews.find(|r| {
        same_repo(r.pr.repo(), &config.repo)
            && r.pr.number().0 == pr.number
            && r.base == config.base
    });
    latest.is_some_and(|review| {
        let passed = review.state == PrReviewState::Enqueued && review.head_sha == pr.head_sha;
        review.state == PrReviewState::Held || (last.is_some() && !passed)
    })
}

impl Service {
    /// キューにある件を見直し、入れたままにできないものを引き戻す。`open` はこの回に読んだ開いている PR で、
    /// 引き戻した PR（途中で失敗したものも）は Draft に直し、この回の残りの処理が自動マージを扱わない
    /// ようにする。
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
            // ラベルのない件は、だれかが外したものとして [`Service::follow`] が終わらせる（引き戻しの途中を
            // 除く）。
            if !open[at].labels.contains(&config.label) && !parked(&open[at]) {
                continue;
            }
            let review = entered_by(&state, entry).filter(|_| config.agent_review);
            let Some(why) = self.unfit(queue, config, &state, review, &open[at], open)? else {
                self.clear_held(queue, config, &mut open[at]);
                continue;
            };
            let done = self.lower(queue, config, &mut open[at]);
            open[at].state = PrState::Draft;
            if !done {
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
            let mut entry = entry.clone();
            // 件に残すのはレビューを通した head にする。新しい head を「入れたことがある」とみなして
            // 読まずに済ませないように。
            if let Some(review) = review {
                entry.head_sha = review.head_sha.clone();
            }
            self.finish(entry, MergeQueueState::Removed, message)?;
        }
        Ok(())
    }

    /// キューに入れたままにできない理由。`review` は、この件を入れたレビューの記録（利用者か dot が入れた件
    /// では `None`）。develop を取り込んだだけの head なら、記録の head をそれに進める。
    fn unfit(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        state: &StoredState,
        review: Option<&PrReview>,
        pr: &QueuePr,
        open: &[QueuePr],
    ) -> Result<Option<Why>, StoreError> {
        let Some(review) = review else {
            return Ok((pr.state == PrState::Draft).then_some(Why::Draft));
        };
        if let Some(reason) = returned_to_draft(state, config, pr)
            .or_else(|| super::rules::wait_reason(state, &config.repo, pr, open))
        {
            return Ok(Some(Why::Hold(reason)));
        }
        if review.head_sha != pr.head_sha {
            if !queue.same_as_passed(&config.repo, pr) {
                return Ok(Some(Why::Changed));
            }
            let mut review = review.clone();
            review.head_sha = pr.head_sha.clone();
            review.updated_at = self.clock.now();
            self.save_review(&review)?;
        }
        Ok(parked(pr).then(|| Why::Hold(UNFINISHED_REASON.into())))
    }

    /// PR を merge されないようにする：Ready なら [`HELD_LABEL`] を付けて Draft に下げ、キューのラベルを
    /// 外す。できなければログに出して `false`（次の回に続きからやり直す）。
    fn lower(&self, queue: &MergeQueue, config: &QueueRepo, pr: &mut QueuePr) -> bool {
        match self.try_lower(queue, config, pr) {
            Ok(()) => true,
            Err(error) => {
                eprintln!(
                    "deck-service: マージキュー {}/{} の #{} を引き戻せない（次の回にやり直す）: {error}",
                    config.repo.owner, config.repo.name, pr.number
                );
                false
            }
        }
    }

    fn try_lower(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        pr: &mut QueuePr,
    ) -> Result<(), SourceError> {
        let github = &queue.github;
        if pr.state == PrState::Open {
            // 印を先に付ける。逆だと、あいだで止まったときに人が戻した Draft と見分けられない。
            if !held(pr) {
                github.add_label(&config.repo, pr.number, HELD_LABEL)?;
                pr.labels.push(HELD_LABEL.into());
            }
            github.convert_to_draft(&config.repo, pr.number)?;
            pr.state = PrState::Draft;
        }
        // Draft なら merge はされないので、残った自動マージを外せなくても引き戻しは済んでいる。
        if pr.auto_merge
            && let Err(error) = github.set_auto_merge(&config.repo, pr.number, false)
        {
            eprintln!(
                "deck-service: Draft に下げた #{} の自動マージを外せない: {error}",
                pr.number
            );
        }
        pr.auto_merge = false;
        if pr.labels.contains(&config.label) {
            github.remove_label(&config.repo, pr.number, &config.label)?;
            pr.labels.retain(|label| label != &config.label);
        }
        Ok(())
    }

    /// Ready にした PR の [`HELD_LABEL`] を外す。外せなければ、キューにあるあいだ次の回にやり直す。
    pub(super) fn clear_held(&self, queue: &MergeQueue, config: &QueueRepo, pr: &mut QueuePr) {
        if !held(pr) {
            return;
        }
        match queue
            .github
            .remove_label(&config.repo, pr.number, HELD_LABEL)
        {
            Ok(()) => pr.labels.retain(|l| !l.eq_ignore_ascii_case(HELD_LABEL)),
            Err(error) => eprintln!(
                "deck-service: #{} の {HELD_LABEL} ラベルを外せない: {error}",
                pr.number
            ),
        }
    }

    /// Deck が下げた PR を、利用者がキューに入れたときに Ready へ戻す。
    pub(super) fn raise_for_user(&self, entry: &MergeQueueEntry) -> Result<(), ApiError> {
        let config = self.queue_config(&entry.project, &entry.pr)?;
        let queue = self.queue()?;
        let mut pr = queue
            .github
            .pr(&config.repo, entry.pr.number().0)
            .map_err(upstream)?;
        if parked(&pr) {
            queue
                .github
                .mark_ready(&config.repo, pr.number)
                .map_err(upstream)?;
            self.clear_held(queue, config, &mut pr);
        }
        Ok(())
    }

    /// Ready にしたのにキューに入れられなかった PR を、また Draft に下げる（入れる直前に push されたときに、
    /// 読んでいない head の自動マージが残らないように）。
    pub(super) fn put_back(&self, queue: &MergeQueue, config: &QueueRepo, pr: &QueuePr) {
        let mut pr = QueuePr {
            state: PrState::Open,
            ..pr.clone()
        };
        self.lower(queue, config, &mut pr);
    }

    /// Deck が止めている PR（[`withheld`]）で自動マージが有効なら引き戻す。人が Ready にしたときや、題の
    /// 変更でワークフローが有効にし直したときのため、定期の処理のたびに見る。
    pub(super) fn keep_withheld(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: &[QueuePr],
    ) -> Result<(), StoreError> {
        let live = |pr: &&QueuePr| pr.auto_merge && pr.state == PrState::Open;
        if !config.agent_review || !open.iter().any(|pr| live(&pr)) {
            return Ok(());
        }
        let state = lock(&self.inner).store.state()?;
        for pr in open
            .iter()
            .filter(live)
            .filter(|pr| withheld(&state, config, pr))
        {
            self.lower(queue, config, &mut pr.clone());
        }
        Ok(())
    }
}
