//! 差し戻した PR の、題か本文だけの直し（#786）。
//!
//! レビューの記録は head ごとに持つので、push がなければ読み直さなかった。ところが、完了の条件の結果
//! （[`super::done_checks`]）や書きかけの印（[`super::prechecks`]）の差し戻しは、題か本文を直せば済む。
//! そこで、読んだ題と本文の指紋を記録に残し、変わっていたら同じ head でも読み直す。AI を呼ばない検査から
//! 先に通すので、まだ足りなければ費用はかからない。
//!
//! 指紋は開いている PR の一覧の題と本文から、読み始めるときに取る。レビュー担当が読むのはその少しあとの
//! 本文なので、あいだに直されると1回多く読み直すことがある（直しを見落とすことはない）。

use deck_api::{PrReview, PrReviewState};
use deck_sources::QueuePr;
use sha2::{Digest, Sha256};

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
/// 変わったか分からないので、AI を呼ばずに差し戻した件だけを1回読み直す。
pub(super) fn wanted(review: &PrReview, pr: &QueuePr) -> bool {
    if review.state != PrReviewState::Declined {
        return false;
    }
    match &review.text_print {
        Some(print) => *print != text_print(pr),
        None => review.review.as_deref().is_some_and(|r| r.contains(NO_AI)),
    }
}
