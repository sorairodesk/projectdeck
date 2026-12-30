//! 差し戻した PR の、題か本文だけの直し（#786）。
//!
//! レビューの記録は head ごとに持つので、push がなければ読み直さなかった。ところが、完了の条件の結果
//! （[`super::done_checks`]）や書きかけの印（[`super::prechecks`]）の差し戻しは、題か本文を直せば済む。
//! そこで、読んだ題と本文の指紋を記録に残し、変わっていたら同じ head でも読み直す。AI を呼ばない検査から
//! 先に通すので、まだ足りなければ費用はかからない。
//!
//! 指紋は開いている PR の一覧の題と本文から、読み始めるときに取る。レビュー担当が読むのはその少しあとの
//! 本文なので、あいだに直されると1回多く読み直すことがある（直しを見落とすことはない）。
//!
//! 同じ head を AI が [`AI_READS`] 回差し戻したら、題か本文だけの直しではもう読み直さず、利用者に聞く（#892）。
//! 差分を変えずに本文だけで言い返すたびに AI を呼び続けないため。聞くのは、差し戻しの記録ごとに1回。
//! 「もう1度」で読むのも1回だけで、また差し戻されて本文が変われば、また聞く。差分が変わる push は今までどおり読む。
//! 覚えは持たず、判断待ちの ID を差し戻しの記録から決めるので、再起動をまたいでも2つ開かない。

use deck_api::*;
use deck_sources::QueuePr;
use deck_store::{StoreError, StoredState};
use sha2::{Digest, Sha256};

use super::super::attention_stale::unneeded;
use super::super::{Service, lock};
use super::test_ideas::{attention_of, chose_first, question};
use super::{MergeQueue, QueueRepo};

/// 題か本文だけの直しで読み直すのは、同じ head を AI が差し戻した回数がこれより少ない間だけ。
pub(super) const AI_READS: usize = 3;

/// 読み直すかを聞く判断待ちの ID の頭。後ろは `{owner}:{repo}:{番号}:{差し戻しの記録の ID}`。
const ASK_PREFIX: &str = "review-text:";

/// 選択肢。先頭が「読み直す」。
const OPTIONS: [&str; 2] = ["もう1度だけ読み直す", "読み直さない（新しい push を待つ）"];

/// 判断待ちに出す、差し戻しの理由の長さ（文字数）。
const REASON_CHARS: usize = 600;

/// AI を呼ばずに差し戻した理由に入れる断り。
pub(super) const NO_AI: &str = "（AI のレビューは呼んでいない）";

/// 題と本文の指紋（16進16桁）。保存して版をまたいで比べるので、Rust の版で変わらない SHA-256 で取る。
pub(super) fn text_print(pr: &QueuePr) -> String {
    let mut hasher = Sha256::new();
    hasher.update(pr.title.trim());
    hasher.update([0]);
    hasher.update(pr.body.trim());
    hasher.finalize()[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 今の head の記録が差し戻しで、読んだあとに題か本文が変わったか。指紋のない記録（前の版のもの）は、
/// 変わったか分からないので、AI を呼ばずに差し戻した件だけを1回読み直す。AI が差し戻した件には、初めて
/// 見た回に今の指紋を書き（`review.rs`）、そのあとの直しから読み直す。
pub(super) fn wanted(review: &PrReview, pr: &QueuePr) -> bool {
    if review.state != PrReviewState::Declined {
        return false;
    }
    match &review.text_print {
        Some(print) => *print != text_print(pr),
        None => review.review.as_deref().is_some_and(|r| r.contains(NO_AI)),
    }
}

/// AI の判断か（決まった検査の差し戻しではないか）。
fn by_ai(review: &PrReview) -> bool {
    match &review.basis {
        Some(basis) => basis.source == ReviewSource::Ai,
        // 出どころを残す前の版の記録。
        None => {
            let reason = review.review.as_deref();
            reason.is_some_and(|reason| !reason.contains(NO_AI))
        }
    }
}

/// 差し戻しの `review` と同じ head を、AI が差し戻した回数。AI を呼ばない検査の差し戻しは数えない。
fn ai_declines(reviews: &[PrReview], review: &PrReview) -> usize {
    let count = reviews.iter().filter(|r| {
        // 記録は全部残るので、ほとんどが外れる head から比べる。
        r.head_sha == review.head_sha
            && r.state == PrReviewState::Declined
            && r.pr == review.pr
            && r.base == review.base
            && by_ai(r)
    });
    count.count()
}

/// 差し戻しの `review` のあと、題か本文だけの直しでは読み直さないか（利用者に聞く）。`review` が検査の
/// 差し戻しなら、直せば読む。上限のあとにそうなるのは利用者が許した回だけで、まだ AI が読んでいないため。
pub(super) fn text_is_not_enough(reviews: &[PrReview], review: &PrReview) -> bool {
    review.state == PrReviewState::Declined
        && by_ai(review)
        && ai_declines(reviews, review) >= AI_READS
}

/// 読み直すかを聞いた様子。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TextAsk {
    /// まだ聞いていない。
    New,
    /// 答えを待っている。
    Waiting,
    /// 「もう1度」と答えた。題と本文を元に戻していても、1回読む。
    Allowed,
    /// 答えの前に Deck が閉じた（push のあと前の head に戻した、など）。題か本文が変わっていれば、1回読む。
    Closed,
    /// 読まない：「読み直さない」と答えたか、利用者が答えずに閉じた。
    Stop,
}

/// 差し戻しの知らせに書く、題か本文だけの直しの扱い。
pub(super) fn text_note(reviews: &[PrReview], review: &PrReview) -> &'static str {
    match text_is_not_enough(reviews, review) {
        true => {
            "同じ変更を何度も差し戻しているので、題か本文だけの直しでは、利用者が許すまで読み直しません"
        }
        false => {
            "題か本文だけを直せばよいものなら、push は要りません（Deck が同じ head を読み直します）"
        }
    }
}

fn ask_prefix(repo: &RepoRef) -> String {
    let clean = |text: &str| text.to_lowercase().replace([':', '/', '#'], "_");
    format!("{ASK_PREFIX}{}:{}:", clean(&repo.owner), clean(&repo.name))
}

fn ask_id(review: &PrReview) -> AttentionId {
    AttentionId(format!(
        "{}{}:{}",
        ask_prefix(review.pr.repo()),
        review.pr.number().0,
        review.id
    ))
}

fn ask(reviews: &[PrReview], review: &PrReview, title: &str) -> String {
    let title: String = title
        .chars()
        .take(120)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let reason = review.review.as_deref().unwrap_or_default();
    let head = &review.head_sha;
    format!(
        "PR #{}「{title}」の同じ変更（head {}）を、独立レビューが {} 回差し戻しました。そのあと題か本文だけが\
         直されましたが、変更は同じなので、読み直しを止めています。もう1度読み直しますか？\n\
         差分が変わる push があれば、答えなくても読みます。\n\n最後の差し戻しの理由:\n{}",
        review.pr.number().0,
        head.get(..7).unwrap_or(head),
        ai_declines(reviews, review),
        super::notices::clip(super::test_map::without_table(reason), REASON_CHARS),
    )
}

impl Service {
    /// `review` のあと読み直すかを、利用者に聞いたか。
    pub(super) fn text_ask(&self, review: &PrReview) -> Result<TextAsk, StoreError> {
        let known = attention_of(lock(&self.inner).store.as_ref(), &ask_id(review).0)?;
        Ok(match known {
            None => TextAsk::New,
            Some(item) if item.status == AttentionStatus::Open => TextAsk::Waiting,
            Some(item) if chose_first(&item) => TextAsk::Allowed,
            Some(item) if item.resolution == Some(AttentionResolution::Superseded) => {
                TextAsk::Closed
            }
            Some(_) => TextAsk::Stop,
        })
    }

    /// [`text_is_not_enough`] の件を、読み直してよいか。まだ聞いていなければ聞く。停止中と保護中は聞かない
    /// （再開後の回が聞く）。
    pub(super) fn may_read_text_again(
        &self,
        config: &QueueRepo,
        review: &PrReview,
        pr: &QueuePr,
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        match self.text_ask(review)? {
            TextAsk::New => {}
            asked => return Ok(matches!(asked, TextAsk::Allowed | TextAsk::Closed)),
        }
        let state = lock(&self.inner).store.state()?;
        let work = super::notices::works_of_pr(&state, &review.pr)
            .next()
            .cloned();
        let text = ask(&state.pr_reviews, review, &pr.title);
        self.bot_open_attention(
            &config.repo,
            question(ask_id(review), text, OPTIONS, work, now),
            |_| Ok(true),
        )?;
        Ok(false)
    }

    /// 読み直すかを聞いているうちに、答えの要らなくなった判断待ちを閉じる：新しい push があった、PR が閉じた、
    /// Deck が読まない PR になった、利用者がキューに入れた。
    pub(super) fn close_text_asks(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        state: &StoredState,
        open: &[QueuePr],
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let prefix = ask_prefix(&config.repo);
        let asked =
            |a: &&AttentionItem| a.status == AttentionStatus::Open && a.id.0.starts_with(&prefix);
        for item in state.open_attention.iter().filter(asked) {
            let review = state.pr_reviews.iter().find(|r| ask_id(r) == item.id);
            let pr = review.and_then(|r| open.iter().find(|pr| pr.number == r.pr.number().0));
            let reason = match (review, pr) {
                (Some(review), Some(pr)) if pr.head_sha != review.head_sha => {
                    "新しい push があったので、この head の問いは閉じる"
                }
                (Some(_), Some(pr)) if (queue.pr_gate)(state, &config.repo, pr).is_err() => {
                    "Deck が読まない PR になった"
                }
                (Some(review), Some(_)) => {
                    let queued = |e: &MergeQueueEntry| e.pr == review.pr && self.queue_active(e);
                    if !state.merge_queue.iter().any(queued) {
                        continue;
                    }
                    "PR がキューに入った"
                }
                _ => "PR が閉じた",
            };
            let mut inner = lock(&self.inner);
            // 読んだあとに利用者が答えていれば、その答えを残す。
            let still = attention_of(inner.store.as_ref(), &item.id.0)?;
            if still.is_some_and(|item| item.status == AttentionStatus::Open) {
                self.record(&mut inner, now, unneeded(&item.id, reason, now))?;
            }
        }
        Ok(())
    }
}
