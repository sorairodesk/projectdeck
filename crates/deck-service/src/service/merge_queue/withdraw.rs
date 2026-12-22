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
//! 3. **Draft に戻した**：Ready に戻るまで見送る。そのあと push があっても、Deck は Ready にしない。
//!
//! 引き戻すときは [`HELD_LABEL`] を付け、自動マージとキューのラベルを外す。`auto-merge.yml` は、この
//! ラベルのある PR の自動マージを有効にしない（動く直前にも見る）ので、遅れて動いたときも、だれかが
//! Ready にしたり題を直したりしたときも、merge されない。入れ直すときは、キューのラベルを付けてから
//! [`HELD_LABEL`] を外す（[`Service::release_returned`]）。外したことで `auto-merge.yml` が有効にする。
//! 初めて入れる Draft も、[`HELD_LABEL`] を付けてから Ready にし、件を記録したあとで外す。
//!
//! 1 と 2 は、レビューを通して Deck が入れた件だけにする。利用者がカードから入れた件は、利用者の承認なので
//! 決まりでは外さない。GitHub の操作に失敗したら、件を残して次の回にやり直す。

use deck_api::PrReviewState;
use deck_sources::{BranchState, QueuePr};

use super::*;

/// 引き戻した PR と、入れかけの PR に付けるラベル。付いているあいだ、`auto-merge.yml` は自動マージを有効にしない。
pub(crate) const HELD_LABEL: &str = "merge:held";

/// Draft に戻った PR を見送る理由。
const DRAFT_REASON: &str = "Draft に戻されたので見送った。Ready にすれば入れる";

/// 引き戻しの途中で止まり、もう理由がなくなっていたとき。外し終えれば、次の判断で入れ直す。
const UNFINISHED_REASON: &str = "引き戻しの途中だったので、外し終えてから決め直す";

/// 印を外してから、`auto-merge.yml` が自動マージを有効にするのを待つ時間。過ぎたら Deck が有効にする。
const RELEASE_WAIT_SECS: i64 = 120;

/// 有効にするのを断られ続けたときに、間隔を延ばす上限。
const REFUSED_MAX_SECS: i64 = 3600;

/// 自動マージが有効になるのを待つ PR の覚え。[`RELEASE_WAIT_SECS`] ごとに PR を読み直すが、有効にするのを
/// 断られたら、もう一度頼むまでの間隔は断られるたびに倍に延ばす（[`REFUSED_MAX_SECS`] まで）。自動マージを
/// 許していないリポジトリでは何度頼んでも断られ、同じ失敗とログを繰り返すため。読むのは続けるので、検査が
/// 通って merge できるようになれば、すぐ次の手（[`turn_on`]）に進む。
#[derive(Debug, Clone, Copy)]
pub(super) struct Retry {
    /// 最後に PR を読んだ（待ち始めた）時刻。
    read_at: Timestamp,
    /// 最後に断られた時刻と、続けて断られた回数。
    refused: Option<(Timestamp, u32)>,
}

impl Retry {
    pub(super) fn new(now: Timestamp) -> Self {
        Self {
            read_at: now,
            refused: None,
        }
    }

    /// `before` のあと `now` に読んだが、有効にするのは頼んでいない。
    pub(super) fn read(before: Option<Self>, now: Timestamp) -> Self {
        Self {
            read_at: now,
            refused: before.and_then(|b| b.refused),
        }
    }

    /// `before` のあと `now` に、有効にするのを断られた。
    pub(super) fn refused(before: Option<Self>, now: Timestamp) -> Self {
        let times = before.and_then(|b| b.refused).map_or(0, |(_, times)| times);
        Self {
            read_at: now,
            refused: Some((now, times.saturating_add(1))),
        }
    }

    /// PR を読み直してよいか。
    pub(super) fn due(self, now: Timestamp) -> bool {
        now.unix_secs() - self.read_at.unix_secs() >= RELEASE_WAIT_SECS
    }

    /// 自動マージを有効にするのを、また頼んでよいか。
    pub(super) fn may_ask(self, now: Timestamp) -> bool {
        self.refused
            .is_none_or(|(at, times)| now.unix_secs() - at.unix_secs() >= refused_wait(times))
    }
}

/// 続けて `times` 回断られたあと、もう一度頼むまでの秒。
fn refused_wait(times: u32) -> i64 {
    // 5回で上限を超えるので、それより先は数えない（あふれさせない）。
    (RELEASE_WAIT_SECS << times.min(5)).min(REFUSED_MAX_SECS)
}

/// キューから引き戻す理由。
enum Why {
    /// 今は入れない。理由がなくなれば、同じレビューのまま入れ直す。
    Hold(String),
    /// レビューしていない変更が push された。
    Changed,
    /// 利用者か dot が入れた PR が Draft に戻った。
    Draft,
}

pub(super) fn held(pr: &QueuePr) -> bool {
    pr.labels.iter().any(|l| l.eq_ignore_ascii_case(HELD_LABEL))
}

/// 一度キューに入った（Ready だった）PR が Draft に戻ったか。戻したあとの push でも変わらない。Deck は
/// Draft にしないので、戻したのは人か作業セッション。
pub(super) fn returned_to_draft(
    state: &StoredState,
    config: &QueueRepo,
    pr: &QueuePr,
) -> Option<String> {
    let returned = pr.state == PrState::Draft && last_entry(state, config, pr).is_some();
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

/// 引き戻して、そのあと別の head になったレビューの記録か。同じ head に戻ったら、もう一度読む。
pub(super) fn withdrawn(review: &PrReview) -> bool {
    review.state == PrReviewState::Closed && review.entry.is_some()
}

/// Deck が merge を止めている PR か。Deck がキューに入れたか入れかけた（[`HELD_LABEL`] がある）PR では、今の
/// head がまだレビューを通っていないとき。入れたことのない PR では、待つ決まりで見送っているときだけ
/// （二重の見送りと差し戻しでは止めない）。キューにある件と、最後に利用者か dot が入れた PR は止めていない。
fn withheld(state: &StoredState, config: &QueueRepo, pr: &QueuePr, open: &[QueuePr]) -> bool {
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
        match last.is_some() || held(pr) {
            true => !passed,
            false => {
                review.state == PrReviewState::Held
                    && super::rules::wait_reason(state, &config.repo, pr, open).is_some()
            }
        }
    })
}

/// PR を merge されないようにする：[`HELD_LABEL`] を付け、自動マージとキューのラベルを外す。
pub(super) fn try_stop_merge(
    queue: &MergeQueue,
    config: &QueueRepo,
    pr: &mut QueuePr,
) -> Result<(), SourceError> {
    let github = &queue.github;
    // 衝突の解けた PR に付け外ししている途中の印でも、ここからは止めるための印になる。
    super::conflicts::keep_held(queue, config, pr.number);
    // 印を先に付ける。逆だと、外したすぐあとにワークフローが有効にし直しうる。
    if !held(pr) {
        github.add_label(&config.repo, pr.number, HELD_LABEL)?;
        pr.labels.push(HELD_LABEL.into());
    }
    if pr.auto_merge {
        github.set_auto_merge(&config.repo, pr.number, false)?;
    }
    if pr.labels.contains(&config.label) {
        github.remove_label(&config.repo, pr.number, &config.label)?;
        pr.labels.retain(|label| label != &config.label);
    }
    Ok(())
}

/// 自動マージを有効にする。もう merge できる PR には GitHub の自動マージを付けられない見込みなので、
/// [`HELD_LABEL`] を付け外しして `auto-merge.yml` に任せる（`gh` はその場で merge する）。
pub(super) fn turn_on(
    queue: &MergeQueue,
    config: &QueueRepo,
    pr: &QueuePr,
    branch: BranchState,
) -> Result<(), SourceError> {
    let (github, repo) = (&queue.github, &config.repo);
    if branch == BranchState::Mergeable {
        github.add_label(repo, pr.number, HELD_LABEL)?;
        return github.remove_label(repo, pr.number, HELD_LABEL);
    }
    github.set_auto_merge(repo, pr.number, true)
}

/// 自動マージを有効にするのを断られたことを、ログに出す。
pub(super) fn log_refused(config: &QueueRepo, pr: &QueuePr, error: &SourceError) {
    eprintln!(
        "deck-service: {}#{} の自動マージを有効にできない（間隔を延ばしてやり直す）: {error}",
        super::conflicts::repo_name(config),
        pr.number
    );
}

fn clear_held(queue: &MergeQueue, config: &QueueRepo, pr: &mut QueuePr) -> Result<(), SourceError> {
    if held(pr) {
        queue
            .github
            .remove_label(&config.repo, pr.number, HELD_LABEL)?;
        pr.labels.retain(|l| !l.eq_ignore_ascii_case(HELD_LABEL));
    }
    Ok(())
}

impl Service {
    /// キューにある件を見直し、入れたままにできないものを引き戻す。`open` はこの回に読んだ開いている PR で、
    /// 引き戻した PR（途中で失敗したものも）は自動マージのない PR に直し、この回の残りの処理が扱わない
    /// ようにする。引き戻しを終えられなかった PR の番号を返す。
    pub(super) fn withdraw_unfit(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: &mut [QueuePr],
    ) -> Result<Vec<u32>, StoreError> {
        let mut unfinished = Vec::new();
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
            let labeled = open[at].labels.contains(&config.label);
            if !labeled && !held(&open[at]) {
                continue;
            }
            let review = entered_by(&state, entry).filter(|_| config.agent_review);
            let why = self
                .unfit(queue, config, &state, review, &open[at], open)?
                .or_else(|| (!labeled).then(|| Why::Hold(UNFINISHED_REASON.into())));
            let Some(why) = why else {
                continue;
            };
            let done = self.stop_merge(queue, config, &mut open[at]);
            open[at].auto_merge = false;
            if !done {
                unfinished.push(number);
                continue;
            }
            let (message, review_state) = match &why {
                Why::Hold(reason) => (
                    format!("キューから外した：{reason}"),
                    Some((
                        PrReviewState::Held,
                        "決まりに当たるので、キューから外した。外れたら入れ直す",
                    )),
                ),
                Why::Changed => (
                    "レビューしていない変更が push されたので、キューから外した。読み直して、通れば入れ直す"
                        .into(),
                    Some((
                        PrReviewState::Closed,
                        "新しい push があったので、新しい head を読み直す",
                    )),
                ),
                Why::Draft => (
                    "Draft に戻されたので、キューから外した。入れるときは、Ready にしてからもう一度キューに\
                     入れる"
                        .into(),
                    None,
                ),
            };
            let mut entry = entry.clone();
            if let (Some(review), Some((next, text))) = (review, review_state) {
                // 失敗した回に [`Service::follow`] が進めた head を、レビューを通した head に戻す。新しい head を
                // 「入れたことがある」とみなして読まずに済ませないように。
                entry.head_sha = review.head_sha.clone();
                let mut review = review.clone();
                review.state = next;
                review.updated_at = self.clock.now();
                review.message = Some(text.into());
                if let Why::Hold(reason) = why {
                    review.judgment = Some(reason);
                }
                self.save_review(&review)?;
            }
            self.finish(entry, MergeQueueState::Removed, message)?;
        }
        Ok(unfinished)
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
        // 待たせるのと push が重なったときは、読み直すほうを先にする（読み直したあとに待たせる）。
        if review.head_sha != pr.head_sha {
            if !queue.same_as_passed(&config.repo, pr) {
                return Ok(Some(Why::Changed));
            }
            let mut review = review.clone();
            review.head_sha = pr.head_sha.clone();
            review.updated_at = self.clock.now();
            self.save_review(&review)?;
        }
        Ok(returned_to_draft(state, config, pr)
            .or_else(|| super::rules::wait_reason(state, &config.repo, pr, open))
            .map(Why::Hold))
    }

    /// [`try_stop_merge`]。できなければログに出して `false`（次の回にやり直す）。
    fn stop_merge(&self, queue: &MergeQueue, config: &QueueRepo, pr: &mut QueuePr) -> bool {
        match try_stop_merge(queue, config, pr) {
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

    /// キューに入れた PR の [`HELD_LABEL`] を外し、自動マージが有効になるのを見届ける。
    ///
    /// 衝突している PR では `pull_request` のワークフローが動かないので、印を外しても有効にならない。追いつかせ
    /// と同じく衝突として知らせ、直ったら Deck が付ける（[`super::conflicts`]）。追いつかせを止めている
    /// リポジトリでは、衝突が直るまで印を外さない。印を外しても [`RELEASE_WAIT_SECS`] のあいだ有効に
    /// ならなければ（ワークフローの失敗など）、Deck が有効にする。それも断られたら、間隔を延ばしながら
    /// やり直す（[`Retry`]）。GitHub の失敗はログに出すだけにする。
    pub(super) fn release_returned(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: &mut [QueuePr],
        unfinished: &[u32],
    ) -> Result<(), StoreError> {
        let entries = self.queue_entries()?;
        // 引き戻しを終えられなかった PR も「印あり・待っている」に見えるので、ここで印を外さない。
        for pr in open
            .iter_mut()
            .filter(|pr| !unfinished.contains(&pr.number))
        {
            let id = (super::conflicts::repo_name(config), pr.number);
            let waiting = in_repo(&entries, config)
                .any(|e| e.state == MergeQueueState::Waiting && e.pr.number().0 == pr.number);
            let released = lock(&queue.released).get(&id).copied();
            if !waiting
                || pr.state != PrState::Open
                || !pr.labels.contains(&config.label)
                || super::rules::declared_hold(pr).is_some()
                || (!held(pr) && pr.auto_merge)
            {
                lock(&queue.released).remove(&id);
                continue;
            }
            let now = self.clock.now();
            let due = held(pr) || released.is_some_and(|retry| retry.due(now));
            if !due {
                continue;
            }
            match self.release_one(queue, config, pr, (released, now)) {
                Ok(Some(retry)) => {
                    lock(&queue.released).insert(id, retry);
                }
                Ok(None) => {
                    lock(&queue.released).remove(&id);
                }
                Err(error) => {
                    eprintln!(
                        "deck-service: キューに戻した {}#{} の自動マージを有効にできない: {error}",
                        id.0, pr.number
                    );
                    // 失敗と返っても印は外れていて、その出来事ではワークフローが動かなかったかもしれない。
                    lock(&queue.released).insert(id, Retry::read(released, now));
                }
            }
        }
        Ok(())
    }

    /// 1つの PR を [`Self::release_returned`] のとおりに進め、有効になるのを待つ覚え（待たなくてよければ
    /// `None`）を返す。
    ///
    /// 今の head が、この回に確かめた一覧の head と違えば、何もしない。`auto-merge.yml` が入れるのは印を
    /// 外した時点の head なので、確かめていない push を通してしまう。次の回に、その head を確かめてから外す。
    fn release_one(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        pr: &mut QueuePr,
        (released, now): (Option<Retry>, Timestamp),
    ) -> Result<Option<Retry>, SourceError> {
        let branch = queue.github.branch(&config.repo, pr.number)?;
        if branch.head_sha != pr.head_sha {
            return Ok(released);
        }
        if pr.auto_merge {
            clear_held(queue, config, pr)?;
            return Ok(None);
        }
        match branch.state {
            BranchState::Unknown => Ok(released),
            BranchState::Conflicted if !config.catch_up => Ok(released.map(|_| Retry::new(now))),
            BranchState::Conflicted => {
                self.withdraw_conflicted(queue, config, pr, &branch.head_sha)?;
                pr.labels.push(super::conflicts::CONFLICT_LABEL.into());
                clear_held(queue, config, pr)?;
                Ok(None)
            }
            _ if held(pr) => {
                clear_held(queue, config, pr)?;
                Ok(Some(Retry::new(now)))
            }
            BranchState::Mergeable => {
                turn_on(queue, config, pr, branch.state)?;
                Ok(None)
            }
            _ if released.is_some_and(|retry| !retry.may_ask(now)) => {
                Ok(Some(Retry::read(released, now)))
            }
            _ => match turn_on(queue, config, pr, branch.state) {
                Ok(()) => Ok(None),
                Err(error) => {
                    log_refused(config, pr, &error);
                    Ok(Some(Retry::refused(released, now)))
                }
            },
        }
    }

    /// Deck が止めている PR（[`withheld`]）で自動マージが有効なら外し、[`HELD_LABEL`] がなければ付ける。
    /// だれかがラベルを外したときや、手で有効にしたときのため、定期の処理のたびに見る。
    pub(super) fn keep_withheld(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: &[QueuePr],
    ) -> Result<(), StoreError> {
        if !config.agent_review || !open.iter().any(|pr| pr.auto_merge) {
            return Ok(());
        }
        let state = lock(&self.inner).store.state()?;
        for pr in open
            .iter()
            .filter(|pr| pr.auto_merge && withheld(&state, config, pr, open))
        {
            self.stop_merge(queue, config, &mut pr.clone());
        }
        Ok(())
    }
}
