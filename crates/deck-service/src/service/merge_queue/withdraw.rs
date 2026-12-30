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
//!    読み直し、通れば入れ直す。develop を取り込んだだけの push では外さない。位置だけが動いた取り込みは、Deck が
//!    頼んだもの（[`super::catch_up`]）だけ外さない。
//! 3. **Draft に戻した**：Ready に戻るまで見送る。そのあと push があっても、Deck は Ready にしない。
//!
//! 引き戻すときは [`HELD_LABEL`] を付け、自動マージとキューのラベルを外す。`auto-merge.yml` は、この
//! ラベルのある PR の自動マージを有効にしない（動く直前にも見る）ので、遅れて動いたときも、だれかが
//! Ready にしたり題を直したりしたときも、merge されない。入れ直すときは、キューのラベルを付けてから
//! [`HELD_LABEL`] を外す（[`Service::release_returned`]）。外したことで `auto-merge.yml` が有効にする。
//! 初めて入れる Draft も、[`HELD_LABEL`] を付けてから Ready にし、件を記録したあとで外す。
//! Ready で開いた PR も、今の head がレビューを通るまで同じように止める（[`withheld`]）。
//!
//! 1 と 2 は、レビューを通して Deck が入れた件だけにする。利用者がカードから入れた件は、利用者の承認なので
//! 決まりでは外さない。GitHub の操作に失敗したら、件を残して次の回にやり直す。
//!
//! bot の停止（#773）との関係：
//!
//! - 書き込みは全部、外部発行の台帳を通し、送る直前に停止と保護を確かめる。結果の分からない書き込みは、台帳の
//!   間隔（5分）があくまで送り直さない。断られたと分かっている有効化と、ワークフローが動かない印の付け外しだけを、
//!   [`Retry`] が間隔を延ばして頼み直す。
//! - 停止中と保護中に引き戻す理由ができた PR からは、自動マージとキューのラベルだけを外す
//!   （[`Service::take_off_unfit`]）。印は付けず、件の記録も変えない。
//! - 外す前に、続きがあることを台帳の行に書く（[`FollowUp::Withdraw`]）。再開したあとの
//!   [`Service::withdraw_unfit`] は、それを見て、理由が残っていれば印を付けて引き戻しを終え、なくなっていれば
//!   入れ直す。途中で止まったときも、再起動したときも同じ。

use deck_api::PrReviewState;
use deck_sources::{AutoMerge, BranchState, QueuePr};

use super::super::bot_control::{FollowUp, Tracked, Withdraw, WriteOp, WriteTarget};
use super::take_off::log_write;
use super::*;

/// 引き戻した PR と、入れかけの PR に付けるラベル。付いているあいだ、`auto-merge.yml` は自動マージを有効にしない。
pub(crate) const HELD_LABEL: &str = "merge:held";

/// Draft に戻った PR を見送る理由。
const DRAFT_REASON: &str = "Draft に戻されたので見送った。Ready にすれば入れる";

/// 引き戻しの途中で止まり、もう理由がなくなっていたとき。外し終えれば、次の判断で入れ直す。
const UNFINISHED_REASON: &str = "引き戻しの途中だったので、外し終えてから決め直す";

/// 印を外してから、`auto-merge.yml` が自動マージを有効にするのを待つ時間。過ぎたら Deck が有効にする。
const RELEASE_WAIT_SECS: i64 = 120;

/// 有効にするのを断られ続けたときと、ワークフローが動かないままのときに、間隔を延ばす上限。
const REFUSED_MAX_SECS: i64 = 3600;

/// 自動マージが有効になるのを待つ PR の覚え。[`RELEASE_WAIT_SECS`] ごとに PR を読み直すが、有効にするのを
/// 断られたら、もう一度頼むまでの間隔は断られるたびに倍に延ばす（[`REFUSED_MAX_SECS`] まで）。自動マージを
/// 許していないリポジトリでは何度頼んでも断られ、同じ失敗とログを繰り返すため。読むのは続けるので、検査が
/// 通って merge できるようになれば、すぐ次の手（[`turn_on`]）に進む。
///
/// もう merge できる PR では、ワークフローに頼む印の付け外しを、同じように間隔を延ばしながら繰り返す（#2207）。
/// GitHub Actions が動かない（支払いや利用の上限、障害）と、付け外しができても何も起きず、戻っても次の出来事が
/// なければ動かないため。断られた回数とは別に数え、検査が通ったらすぐ付け外しする。
#[derive(Debug, Clone, Copy)]
pub(super) struct Retry {
    /// 最後に PR を読んだ（待ち始めた）時刻。すぐ読み直すなら `None`。
    read_at: Option<Timestamp>,
    /// 最後に断られた時刻と、続けて断られた回数。
    refused: Option<(Timestamp, u32)>,
    /// 最後に印を付け外しした時刻と、続けて付け外しした回数。
    nudged: Option<(Timestamp, u32)>,
}

impl Retry {
    pub(super) fn new(now: Timestamp) -> Self {
        Self {
            read_at: Some(now),
            refused: None,
            nudged: None,
        }
    }

    /// `before` のあと `now` に読んだが、有効にするのは頼んでいない。
    pub(super) fn read(before: Option<Self>, now: Timestamp) -> Self {
        Self {
            read_at: Some(now),
            refused: before.and_then(|b| b.refused),
            nudged: before.and_then(|b| b.nudged),
        }
    }

    /// `before` のあと `now` に、有効にするのを断られた。
    pub(super) fn refused(before: Option<Self>, now: Timestamp) -> Self {
        let times = before.and_then(|b| b.refused).map_or(0, |(_, times)| times);
        Self {
            refused: Some((now, times.saturating_add(1))),
            ..Self::read(before, now)
        }
    }

    /// `before` のあと `now` に、印を付け外しした。
    fn nudged(before: Option<Self>, now: Timestamp) -> Self {
        let times = before.and_then(|b| b.nudged).map_or(0, |(_, times)| times);
        Self {
            nudged: Some((now, times.saturating_add(1))),
            ..Self::read(before, now)
        }
    }

    /// 新しい head が push されたので、断られた回数と付け外しした回数を数え直す。
    fn pushed(self) -> Self {
        Self {
            refused: None,
            nudged: None,
            ..self
        }
    }

    /// 次に読むのを待たない。断られた回数と付け外しした回数は残す。
    pub(super) fn read_now(self) -> Self {
        Self {
            read_at: None,
            ..self
        }
    }

    /// PR を読み直してよいか。
    pub(super) fn due(self, now: Timestamp) -> bool {
        self.read_at
            .is_none_or(|at| now.unix_secs() - at.unix_secs() >= RELEASE_WAIT_SECS)
    }

    /// 自動マージを有効にするのを、また頼んでよいか。
    pub(super) fn may_ask(self, now: Timestamp) -> bool {
        self.next_ask().is_none_or(|next| now >= next)
    }

    /// 断られたあと、また頼んでよくなる時刻。断られていなければ `None`。
    pub(super) fn next_ask(self) -> Option<Timestamp> {
        let (at, times) = self.refused?;
        Timestamp::from_unix_secs(at.unix_secs() + refused_wait(times))
    }

    /// 印を、また付け外ししてよいか。
    fn may_nudge(self, now: Timestamp) -> bool {
        self.nudged
            .is_none_or(|(at, times)| now.unix_secs() - at.unix_secs() >= refused_wait(times))
    }
}

/// 続けて `times` 回断られた（か、付け外ししても有効にならなかった）あと、もう一度頼むまでの秒。
pub(super) fn refused_wait(times: u32) -> i64 {
    // 5回で上限を超えるので、それより先は数えない（あふれさせない）。
    (RELEASE_WAIT_SECS << times.min(5)).min(REFUSED_MAX_SECS)
}

/// キューから引き戻す理由。
pub(super) enum Why {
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
pub(super) fn last_entry<'a>(
    state: &'a StoredState,
    config: &'a QueueRepo,
    pr: &QueuePr,
) -> Option<&'a MergeQueueEntry> {
    in_repo(&state.merge_queue, config)
        .filter(|e| e.pr.number().0 == pr.number)
        .max_by_key(|e| e.enqueued_at)
}

/// この件を入れたレビューの記録。利用者か dot が入れた件では `None`。
pub(super) fn entered_by<'a>(
    state: &'a StoredState,
    entry: &MergeQueueEntry,
) -> Option<&'a PrReview> {
    let mut reviews = state.pr_reviews.iter().rev();
    reviews.find(|r| r.entry.as_ref() == Some(&entry.id))
}

/// 引き戻して、そのあと別の head になったレビューの記録か。同じ head に戻ったら、もう一度読む。
pub(super) fn withdrawn(review: &PrReview) -> bool {
    review.state == PrReviewState::Closed && review.entry.is_some()
}

/// 待つ決まりと読み直しで Deck が止めない PR か：キューで待つ件（[`Service::withdraw_unfit`] が見る）と、最後に
/// 利用者か dot が入れた PR。
pub(super) fn not_ours(state: &StoredState, config: &QueueRepo, pr: &QueuePr) -> bool {
    last_entry(state, config, pr)
        .is_some_and(|e| e.state == MergeQueueState::Waiting || entered_by(state, e).is_none())
}

/// Deck が merge を止めている PR か：今の head がまだレビューを通っていない（順番待ち、レビュー中、読めなかった、
/// 差し戻し、見送り）か、通って入れたあと件だけが終わり（[`left_behind`]）、待つ決まりに当たる。キューにある件と、
/// 最後に利用者か dot が入れた PR は止めない。
///
/// 入れたことのない Ready の PR も、開いたときに `auto-merge.yml` が自動マージを有効にするので、ここで止めないと、
/// 検査だけで入る。止めるのは、Deck が読んで入れる PR だけにする。印を外すのは入れたときなので、読まない PR
/// （[`super::gate`]）に付けると入らなくなる。もう入れたか入れかけた（[`HELD_LABEL`] がある）PR は、あとから読まない
/// PR に変わっても止めておく。
pub(super) fn withheld(
    queue: &MergeQueue,
    state: &StoredState,
    config: &QueueRepo,
    pr: &QueuePr,
    open: &[QueuePr],
) -> bool {
    if not_ours(state, config, pr) {
        return false;
    }
    // 今の head は通っているので、別の head をあとから差し戻していても、待つ決まりだけを見る。
    if left_behind(queue, state, config, pr).is_some() {
        return super::rules::wait_reason(state, &config.repo, pr, open).is_some();
    }
    let read = latest_review(state, config, pr).map(|review| entered_as_read(review, pr));
    match read {
        Some(true) => false,
        Some(false) if held(pr) || last_entry(state, config, pr).is_some() => true,
        _ => config.auto_enqueue && (queue.pr_gate)(state, &config.repo, pr).is_ok(),
    }
}

/// 衝突で自動マージを外した PR が、衝突が解けても、まだ入れてはいけないか（[`super::conflicts`]）。Deck が止めて
/// いる PR（[`withheld`]）と、待つ決まりに当たる PR。
///
/// 直した push を読む前にここを通るので、レビューの記録が見送りになるのは待たない。レビューを挟まないリポジトリ
/// では、待つ決まりを使わない。キューにある件は [`Service::withdraw_unfit`] が見る。最後に利用者か dot が入れた
/// PR は止めない。
pub(super) fn not_yet(
    queue: &MergeQueue,
    state: &StoredState,
    config: &QueueRepo,
    pr: &QueuePr,
    open: &[QueuePr],
) -> bool {
    config.agent_review
        && !not_ours(state, config, pr)
        && (withheld(queue, state, config, pr, open)
            || super::rules::wait_reason(state, &config.repo, pr, open).is_some())
}

/// `pr` の、一番新しいレビューの記録。
pub(super) fn latest_review<'a>(
    state: &'a StoredState,
    config: &QueueRepo,
    pr: &QueuePr,
) -> Option<&'a PrReview> {
    state.pr_reviews.iter().rev().find(|r| {
        same_repo(r.pr.repo(), &config.repo)
            && r.pr.number().0 == pr.number
            && r.base == config.base
    })
}

/// 今の head がレビューを通り、キューに入れたか。
fn entered_as_read(review: &PrReview, pr: &QueuePr) -> bool {
    review.state == PrReviewState::Enqueued && review.head_sha == pr.head_sha
}

/// 今の head がレビューを通って入ったのに、merge されないまま件だけが終わった PR なら、その head のレビューの記録：
/// `queue` ラベルだけが外れた PR、merge 先を変えて戻した PR、そのあと別の head から前の head へ戻した PR。
///
/// 記録は「入れた」のままなので、件だけを見ると、有効なまま残った自動マージにも、残った [`HELD_LABEL`] にも気づけ
/// ない。利用者がカードから外した PR と、Deck が入れ直せない PR（[`super::gate`] と設定）では `None`。
fn left_behind<'a>(
    queue: &MergeQueue,
    state: &'a StoredState,
    config: &QueueRepo,
    pr: &QueuePr,
) -> Option<&'a PrReview> {
    if !config.agent_review || !config.auto_enqueue || not_ours(state, config, pr) {
        return None;
    }
    let review = state.pr_reviews.iter().rev().find(|r| {
        same_repo(r.pr.repo(), &config.repo)
            && r.pr.number().0 == pr.number
            && r.base == config.base
            && entered_as_read(r, pr)
    })?;
    // Deck が引き戻したときは、件と一緒にレビューの記録も「入れた」でなくなる。
    let removed_by_user = |entry: &MergeQueueEntry| {
        entry.state == MergeQueueState::Removed
            && entered_by(state, entry).is_some_and(|r| r.state == PrReviewState::Enqueued)
    };
    // 利用者がこの head を入れるか外すかしていれば、そのあと別の head を入れていても、入れ直さない。
    let kept_out = last_entry(state, config, pr).is_none_or(removed_by_user)
        || entries_of_head(state, config, pr, review)
            .any(|e| entered_by(state, e).is_none() || removed_by_user(e));
    (!kept_out && (queue.pr_gate)(state, &config.repo, pr).is_ok()).then_some(review)
}

/// 今の head の件：head が同じ中で一番新しい件と、今の head を通したレビューの記録 `review` が指す件。停止中は、
/// develop を取り込んだ push で記録の head だけが進み、件の head は前のままなので、両方を見る。
pub(super) fn entries_of_head<'a>(
    state: &'a StoredState,
    config: &'a QueueRepo,
    pr: &'a QueuePr,
    review: &'a PrReview,
) -> impl Iterator<Item = &'a MergeQueueEntry> {
    let of_pr = || in_repo(&state.merge_queue, config).filter(|e| e.pr.number().0 == pr.number);
    let newest = of_pr()
        .filter(|e| e.head_sha == pr.head_sha)
        .max_by_key(|e| e.enqueued_at);
    let entered = of_pr().find(|e| review.entry.as_ref() == Some(&e.id));
    newest.into_iter().chain(entered)
}

/// 利用者がカードから外した PR を、merge されないようにする：[`HELD_LABEL`] を付け、自動マージとキューの
/// ラベルを外す。利用者の操作は停止中も行うので、bot の台帳は通さない（bot の書き込みは
/// [`Service::stop_merge`]）。
pub(super) fn stop_for_user(
    queue: &MergeQueue,
    config: &QueueRepo,
    pr: &QueuePr,
) -> Result<(), SourceError> {
    let github = &queue.github;
    // 印を先に付ける。逆だと、外したすぐあとにワークフローが有効にし直しうる。
    if !held(pr) {
        github.add_label(&config.repo, pr.number, HELD_LABEL)?;
    }
    if pr.auto_merge {
        github.set_auto_merge(&config.repo, pr.number, AutoMerge::Off)?;
    }
    if pr.labels.contains(&config.label) {
        github.remove_label(&config.repo, pr.number, &config.label)?;
    }
    Ok(())
}

/// 自動マージを有効にするのを断られたことを、ログに出す。
pub(super) fn log_refused(config: &QueueRepo, pr: &QueuePr, error: &str) {
    eprintln!(
        "deck-service: {}#{} の自動マージを有効にできない（間隔を延ばしてやり直す）: {error}",
        super::conflicts::repo_name(config),
        pr.number
    );
}

impl Service {
    /// 台帳に残る続き。読めなければ、この回はこのリポジトリを進めない（続きを忘れた扱いにしないため）。
    fn follow_ups(&self, config: &QueueRepo, which: FollowUp) -> Result<HashSet<u32>, QueueError> {
        self.bot_follow_ups(&config.repo, which).map_err(|error| {
            QueueError::Source(SourceError::Failed(format!(
                "外部発行台帳を読めない: {}",
                error.message
            )))
        })
    }

    /// キューにある件を見直し、入れたままにできないものを引き戻す。`open` はこの回に読んだ開いている PR で、
    /// 引き戻した PR（途中で失敗したものも）は自動マージのない PR に直し、この回の残りの処理が扱わない
    /// ようにする。引き戻し（か、入れ直し）を終えられなかった PR の番号を返す。
    pub(super) fn withdraw_unfit(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: &mut [QueuePr],
    ) -> Result<Vec<u32>, QueueError> {
        let mut unfinished = Vec::new();
        let mut left = self.follow_ups(config, FollowUp::Withdraw)?;
        let state = lock(&self.inner).store.state()?;
        for entry in in_repo(&state.merge_queue, config) {
            if entry.state != MergeQueueState::Waiting {
                continue;
            }
            let number = entry.pr.number().0;
            let Some(at) = open.iter().position(|pr| pr.number == number) else {
                continue;
            };
            let left = left.remove(&number);
            // ラベルのない件は、だれかが外したものとして [`Service::follow`] が終わらせる（引き戻しの途中を
            // 除く）。
            let labeled = open[at].labels.contains(&config.label);
            if !labeled && !held(&open[at]) && !left {
                continue;
            }
            let review = entered_by(&state, entry).filter(|_| config.agent_review);
            let why = match self.unfit(queue, config, &state, review, &open[at], open)? {
                Some(why) => why,
                None if left && (labeled || review.is_none()) => {
                    if !self.put_back(queue, config, entry, &mut open[at])? {
                        unfinished.push(number);
                    }
                    continue;
                }
                None if labeled => continue,
                None => Why::Hold(UNFINISHED_REASON.into()),
            };
            let done = self.stop_merge(queue, config, &mut open[at], Some(&entry.id));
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
            self.bot_follow_up_done(&config.repo, number, FollowUp::Withdraw);
        }
        // 待っている件のない PR（一度も入れていない PR や、件を終わらせたあとに止まったもの）。印があれば、
        // 次に入れるときに [`Service::release_returned`] が自動マージを戻す。
        for number in left {
            if let Some(pr) = open.iter_mut().find(|pr| pr.number == number)
                && match pr.auto_merge {
                    // 前の「外す」が遅れて届き得る間は、続きを残して待つ。
                    true => self.auto_merge_off_may_land(config, number),
                    false => !self.mark_held(queue, config, pr),
                }
            {
                continue;
            }
            self.bot_follow_up_done(&config.repo, number, FollowUp::Withdraw);
        }
        Ok(unfinished)
    }

    /// 件だけが終わった PR（[`left_behind`]）が、待つ決まりに当たるのに自動マージが有効か、[`HELD_LABEL`] が残って
    /// いれば、レビューの記録を見送りに戻す。止めるのは [`Self::keep_withheld`] が、理由がなくなったあとに入れ直すのは
    /// 見送りの見直しが行う。どちらでもなければ、GitHub の自動マージに任せたままにする。
    pub(super) fn hold_left_behind(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: &[QueuePr],
    ) -> Result<(), StoreError> {
        let state = lock(&self.inner).store.state()?;
        for pr in open.iter().filter(|pr| pr.auto_merge || held(pr)) {
            let Some(review) = left_behind(queue, &state, config, pr) else {
                continue;
            };
            let wait = super::rules::wait_reason(&state, &config.repo, pr, open);
            if wait.is_none() && !held(pr) {
                continue;
            }
            let mut review = review.clone();
            review.state = PrReviewState::Held;
            review.updated_at = self.clock.now();
            review.judgment = Some(wait.unwrap_or_else(|| UNFINISHED_REASON.into()));
            review.message = Some("キューの件が先に終わっていたので、止めて入れ直す".into());
            self.save_review(&review)?;
        }
        Ok(())
    }

    /// 閉じられた PR の件を入れたレビューの記録を閉じる。「入れた」のままだと、開き直しても、入れ直すことも
    /// 待たせることもできない。件より先に記録する（間で止まっても、次の回に件を終わらせられるように）。
    pub(super) fn close_entered_review(
        &self,
        entry: &mut MergeQueueEntry,
    ) -> Result<(), StoreError> {
        let state = lock(&self.inner).store.state()?;
        let entered = entered_by(&state, entry).filter(|r| r.state == PrReviewState::Enqueued);
        if let Some(review) = entered {
            entry.head_sha = review.head_sha.clone();
            let mut review = review.clone();
            review.state = PrReviewState::Closed;
            review.updated_at = self.clock.now();
            review.message = Some("PR が閉じられた。開き直したら、もう一度読む".into());
            self.save_review(&review)?;
        }
        Ok(())
    }

    /// 引き戻しのために外したが、もう理由のない件を、キューに戻す：印とキューのラベルを付ける。印は、このあと
    /// [`Self::release_returned`] が外し、自動マージが有効になるのを見届ける。やり終えたら `true`。
    fn put_back(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        entry: &MergeQueueEntry,
        pr: &mut QueuePr,
    ) -> Result<bool, StoreError> {
        // 引き戻しの続きを残したまま待つので、遅れて外れても、次の回に印を付けて戻せる。
        if !self.auto_merge_off_over(config, pr) {
            return Ok(false);
        }
        if !pr.auto_merge && !self.mark_held(queue, config, pr) {
            return Ok(false);
        }
        if !pr.labels.contains(&config.label) {
            let mut entry = entry.clone();
            let ticket = match self.hand_over_tracked(&mut entry) {
                Ok(ticket) => ticket,
                Err(error) => {
                    eprintln!(
                        "deck-service: 外した件 {} をまだキューに戻せない: {}",
                        entry.pr, error.message
                    );
                    return Ok(false);
                }
            };
            pr.labels.push(config.label.clone());
            entry.updated_at = self.clock.now();
            self.save_entry(&entry)?;
            self.bot_issue_settle(&ticket);
        }
        self.bot_follow_up_done(&config.repo, pr.number, FollowUp::Withdraw);
        Ok(true)
    }

    /// 停止中と保護中の見直し。引き戻す理由のある PR から、自動マージとキューのラベルだけを外す。続き（印を
    /// 付けて引き戻しを終えるか、入れ直す）は、再開したあとの [`Self::withdraw_unfit`] が行う。
    ///
    /// 印がないので、題を直すなどで `auto-merge.yml` が有効にし直すことがある。自動マージは、理由がある間は
    /// 見るたびに外す。キューのラベルを付けるのは人だけなので、同じ head について外すのは1度だけにする。
    ///
    /// 自動マージが有効になった PR は、[`Self::release_returned`] と同じく見届けを終える（変えるのは台帳の続きだけ）。
    /// 残すと、そのあとで人が外した自動マージを、再開したあとに付け直す。
    pub(super) fn take_off_unfit(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: &[QueuePr],
    ) -> Result<(), QueueError> {
        let state = lock(&self.inner).store.state()?;
        for entry in in_repo(&state.merge_queue, config) {
            let number = entry.pr.number().0;
            let waiting = entry.state == MergeQueueState::Waiting;
            let Some(pr) = open.iter().find(|pr| waiting && pr.number == number) else {
                continue;
            };
            let mut pr = pr.clone();
            if pr.labels.contains(&config.label)
                && self
                    .bot_label_taken_off(&config.repo, number, &entry.id.0, &pr.head_sha)
                    .unwrap_or(true)
            {
                pr.labels.retain(|label| label != &config.label);
            }
            if !pr.auto_merge && !pr.labels.contains(&config.label) {
                continue;
            }
            let review = entered_by(&state, entry).filter(|_| config.agent_review);
            if self
                .unfit(queue, config, &state, review, &pr, open)?
                .is_some()
            {
                self.stop_merge(queue, config, &mut pr, Some(&entry.id));
            }
        }
        for pr in open {
            if config.agent_review && pr.auto_merge && withheld(queue, &state, config, pr, open) {
                self.stop_merge(queue, config, &mut pr.clone(), None);
            }
        }
        let watched = self.follow_ups(config, FollowUp::Release)?;
        for pr in open.iter().filter(|pr| pr.auto_merge && !held(pr)) {
            lock(&queue.released).remove(&(super::conflicts::repo_name(config), pr.number));
            if watched.contains(&pr.number) {
                self.bot_follow_up_done(&config.repo, pr.number, FollowUp::Release);
            }
        }
        Ok(())
    }

    /// キューに入れたままにできない理由。`review` は、この件を入れたレビューの記録（利用者か dot が入れた件
    /// では `None`）。develop を取り込んだだけの head なら、記録の head をそれに進める。
    pub(super) fn unfit(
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
            if !queue.same_as_passed(config, pr, &review.head_sha) {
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

    /// PR を merge されないようにする：[`HELD_LABEL`] を付け、自動マージとキューのラベルを外す。全部できたら
    /// `true`。できなければ、次の回に足りない分だけを行う。
    ///
    /// 印を付けられないとき（停止中と保護中、失敗したとき）も、merge されない向きの2つは外す。続きがあることは
    /// 外す前に台帳へ書くので、呼ぶ側は、引き戻しを記録し終えてから消す。`entry` は、キューで待っている件。
    fn stop_merge(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        pr: &mut QueuePr,
        entry: Option<&MergeQueueEntryId>,
    ) -> bool {
        // 衝突の解けた PR に付け外ししている途中の印でも、ここからは止めるための印になる。
        self.keep_held(queue, config, pr.number);
        // 印を先に付ける。逆だと、外したすぐあとにワークフローが有効にし直しうる。
        let mut done = self.mark_held(queue, config, pr);
        if pr.auto_merge {
            let result = self.bot_withdraw_write(queue, config, Withdraw::AutoMergeOff, pr, true);
            pr.auto_merge = result != Tracked::Applied;
            done &= !pr.auto_merge;
            // 印が付いていれば merge は止まっているので、続きは次の回に行う。
            if pr.auto_merge && held(pr) {
                return false;
            }
        } else {
            self.auto_merge_seen_off(config, pr.number);
        }
        if pr.labels.contains(&config.label) {
            let base = pr.base.clone();
            let what = Withdraw::QueueLabelOff {
                entry: entry.map_or("", |id| &id.0),
                base: &base,
            };
            match self.bot_withdraw_write(queue, config, what, pr, true) {
                Tracked::Applied => pr.labels.retain(|label| label != &config.label),
                _ => done = false,
            }
        }
        done
    }

    /// [`HELD_LABEL`] がなければ付け、付いていれば `true`。
    fn mark_held(&self, queue: &MergeQueue, config: &QueueRepo, pr: &mut QueuePr) -> bool {
        if !held(pr) {
            if self.write_held(queue, config, pr, true, false) != Tracked::Applied {
                return false;
            }
            pr.labels.push(HELD_LABEL.into());
        }
        true
    }

    /// [`HELD_LABEL`] があれば外し、なければ `true`。`watch` なら、自動マージが有効になるのを見届ける
    /// （[`FollowUp::Release`]）。
    fn clear_held(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        pr: &mut QueuePr,
        watch: bool,
    ) -> bool {
        if held(pr) {
            if self.write_held(queue, config, pr, false, watch) != Tracked::Applied {
                return false;
            }
            pr.labels.retain(|l| !l.eq_ignore_ascii_case(HELD_LABEL));
            // 止めているあいだに衝突を読んだ間隔で、付け直すのを待たせない。
            queue.check_conflict_now(config, pr.number);
        }
        true
    }

    /// [`HELD_LABEL`] を、台帳を通して付け外しする。`follow_up` は [`FollowUp`]。
    pub(super) fn write_held(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        pr: &QueuePr,
        add: bool,
        follow_up: bool,
    ) -> Tracked {
        let target = WriteTarget {
            follow_up,
            ..queue.write_target(config, pr.number, &pr.head_sha)
        };
        let result = self.bot_tracked_write(WriteOp::HeldLabel { add }, &target, || {
            let github = &queue.github;
            match add {
                true => github.add_label(&config.repo, pr.number, HELD_LABEL),
                false => github.remove_label(&config.repo, pr.number, HELD_LABEL),
            }
        });
        log_write(config, pr.number, "引き戻しの印", &result);
        if !add && result == Tracked::Applied && self.entered_as_reviewed(config, pr) {
            self.hold_if_moved(queue, config, pr);
        }
        result
    }

    /// `pr` の一番新しい件が、独立レビューを通して入れたものか。利用者か bot が入れた PR は、入れたあとの push も
    /// 止めないので `false`。
    fn entered_as_reviewed(&self, config: &QueueRepo, pr: &QueuePr) -> bool {
        config.agent_review
            && lock(&self.inner).store.state().is_ok_and(|state| {
                last_entry(&state, config, pr).is_some_and(|e| entered_by(&state, e).is_some())
            })
    }

    /// `pr` を進める書き込み（印を外す、キューのラベルを付ける）のすぐあとに head を読み直し、確かめた head から
    /// 動いていれば [`HELD_LABEL`] を付け直す（#1186）。
    ///
    /// 書き込みの直前に push があると、`auto-merge.yml` は新しい head の自動マージを有効にする。次の回の見直し
    /// でも引き戻すが、それまでに Deck が止まると、読んでいない head が入る。ワークフローは走り出してから今の様子を
    /// 読むので、すぐ付け直せば有効にしない。読めなければ、次の回の見直しに任せる。
    pub(super) fn hold_if_moved(&self, queue: &MergeQueue, config: &QueueRepo, pr: &QueuePr) {
        let Ok(now) = queue.github.pr(&config.repo, pr.number) else {
            return;
        };
        if now.head_sha == pr.head_sha || held(&now) || now.state != PrState::Open {
            return;
        }
        self.write_held(queue, config, &now, true, false);
    }

    /// 自動マージを有効にする。もう merge できる PR には GitHub の自動マージを付けられない見込みなので、
    /// [`HELD_LABEL`] を付け外しして `auto-merge.yml` に任せる（`gh` はその場で merge する）。印がもう付いて
    /// いれば、外すだけにする。`let_go` なら、付けた印をあとで外すことを台帳に残す（[`FollowUp::LetGo`]）。
    /// 外したあとは、独立レビューのあるリポジトリのキューの件なら、[`Self::release_returned`] が見届ける
    /// （[`FollowUp::Release`]）。
    pub(super) fn turn_on(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        pr: &QueuePr,
        branch: BranchState,
        let_go: bool,
    ) -> Tracked {
        if branch == BranchState::Mergeable {
            let added = match held(pr) {
                true => Tracked::Applied,
                false => self.write_held(queue, config, pr, true, let_go),
            };
            return match added {
                Tracked::Applied => self.write_held(queue, config, pr, false, config.agent_review),
                other => other,
            };
        }
        let to = AutoMerge::On {
            expected_head: &pr.head_sha,
        };
        let target = queue.write_target(config, pr.number, &pr.head_sha);
        self.bot_tracked_write(WriteOp::AutoMergeOn, &target, || {
            queue.github.set_auto_merge(&config.repo, pr.number, to)
        })
    }

    /// キューに入れた PR の [`HELD_LABEL`] を外し、自動マージが有効になるのを見届ける。
    ///
    /// 衝突している PR では `pull_request` のワークフローが動かないので、印を外しても有効にならない。追いつかせ
    /// と同じく衝突として知らせ、直ったら Deck が付ける（[`super::conflicts`]）。追いつかせを止めている
    /// リポジトリでは、衝突が直るまで印を外さない。印を外しても [`RELEASE_WAIT_SECS`] のあいだ有効に
    /// ならなければ（ワークフローの失敗など）、Deck が有効にする。それも断られたら、間隔を延ばしながら
    /// やり直す（[`Retry`]）。もう merge できる PR では、有効になるか merge されるまで、間隔を延ばしながら印を
    /// 付け外しする（独立レビューのないリポジトリでは1度だけ）。GitHub の失敗はログに出すだけにする。見届けて
    /// いる途中であることは台帳にも残し、再起動したら待ち始めからやり直す。
    pub(super) fn release_returned(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: &mut [QueuePr],
        unfinished: &[u32],
    ) -> Result<(), QueueError> {
        let entries = self.queue_entries()?;
        let watched = self.follow_ups(config, FollowUp::Release)?;
        let forget = |number: u32| {
            if watched.contains(&number) {
                self.bot_follow_up_done(&config.repo, number, FollowUp::Release);
            }
        };
        watched
            .iter()
            .filter(|number| !open.iter().any(|pr| pr.number == **number))
            .for_each(|number| forget(*number));
        // 引き戻しを終えられなかった PR も「印あり・待っている」に見えるので、ここで印を外さない。
        for pr in open
            .iter_mut()
            .filter(|pr| !unfinished.contains(&pr.number))
        {
            let id = (super::conflicts::repo_name(config), pr.number);
            let waiting = in_repo(&entries, config)
                .any(|e| e.state == MergeQueueState::Waiting && e.pr.number().0 == pr.number);
            let head = pr.head_sha.clone();
            let released =
                lock(&queue.released)
                    .get(&id)
                    .map(|(seen, retry)| match *seen == head {
                        true => *retry,
                        false => retry.pushed(),
                    });
            if !waiting
                || pr.state != PrState::Open
                || !pr.labels.contains(&config.label)
                || super::rules::declared_hold(pr).is_some()
                || (!held(pr) && pr.auto_merge)
            {
                lock(&queue.released).remove(&id);
                forget(pr.number);
                continue;
            }
            let now = self.clock.now();
            let released = released.or_else(|| {
                let restarted = watched.contains(&pr.number).then(|| Retry::new(now))?;
                lock(&queue.released).insert(id.clone(), (head.clone(), restarted));
                Some(restarted)
            });
            let due = held(pr) || released.is_some_and(|retry| retry.due(now));
            if !due {
                continue;
            }
            match self.release_one(queue, config, pr, (released, now)) {
                Ok(Some(retry)) => {
                    lock(&queue.released).insert(id, (head, retry));
                }
                Ok(None) => {
                    lock(&queue.released).remove(&id);
                    forget(pr.number);
                }
                Err(error) => {
                    eprintln!(
                        "deck-service: キューに戻した {}#{} の自動マージを有効にできない: {error}",
                        id.0, pr.number
                    );
                    // 失敗と返っても印は外れていて、その出来事ではワークフローが動かなかったかもしれない。
                    lock(&queue.released).insert(id, (head, Retry::read(released, now)));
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
        // できなかった書き込みは、台帳の間隔を守って、次に読むときにやり直す。
        let again = Ok(Some(Retry::read(released, now)));
        if !self.auto_merge_off_over(config, pr) {
            return again;
        }
        if pr.auto_merge {
            return match self.clear_held(queue, config, pr, false) {
                true => Ok(None),
                false => again,
            };
        }
        match branch.state {
            BranchState::Unknown => Ok(released),
            BranchState::Conflicted if !config.catch_up => Ok(released.map(|_| Retry::new(now))),
            BranchState::Conflicted => {
                if !self.withdraw_conflicted(queue, config, pr, &branch.head_sha) {
                    return again;
                }
                pr.labels.push(super::conflicts::CONFLICT_LABEL.into());
                match self.clear_held(queue, config, pr, false) {
                    true => Ok(None),
                    false => again,
                }
            }
            // 見届けているあいだの印は、付け外しの途中で残ったもの。外せたら、付け外しに数える。
            _ if held(pr) => match self.clear_held(queue, config, pr, true) {
                true if released.is_some() => Ok(Some(Retry {
                    refused: None,
                    ..Retry::nudged(released, now)
                })),
                true => Ok(Some(Retry::new(now))),
                false => again,
            },
            BranchState::Blocked | BranchState::Behind
                if released.is_some_and(|retry| !retry.may_ask(now)) =>
            {
                again
            }
            BranchState::Mergeable if released.is_some_and(|retry| !retry.may_nudge(now)) => again,
            _ => match self.turn_on(queue, config, pr, branch.state, false) {
                // 頼めただけで、ワークフローが動いたかは分からない。
                Tracked::Applied
                    if config.agent_review && branch.state == BranchState::Mergeable =>
                {
                    Ok(Some(Retry::nudged(released, now)))
                }
                Tracked::Applied => Ok(None),
                // 断られたと分かったときだけ、頼む間隔を延ばす。
                Tracked::NotSent(why) if branch.state != BranchState::Mergeable => {
                    log_refused(config, pr, &why);
                    Ok(Some(Retry::refused(released, now)))
                }
                _ => again,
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
        unfinished: &[u32],
    ) -> Result<(), StoreError> {
        if !config.agent_review {
            return Ok(());
        }
        let state = lock(&self.inner).store.state()?;
        self.note_stuck(queue, config, &state, open, unfinished);
        for pr in open
            .iter()
            .filter(|pr| pr.auto_merge && withheld(queue, &state, config, pr, open))
        {
            if self.stop_merge(queue, config, &mut pr.clone(), None) {
                self.bot_follow_up_done(&config.repo, pr.number, FollowUp::Withdraw);
            }
        }
        Ok(())
    }
}
