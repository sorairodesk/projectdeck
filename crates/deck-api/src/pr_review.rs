//! マージキューの前の、PR のレビューと判断。マージキューとは別の段で、キューの中には入らない。
//!
//! 1. 独立レビュー：PR を書いたセッションとも統括 bot とも別の、使い捨てのレビュー担当のエージェントが
//!    本文と差分を読む。CI を待たずに、開いている PR を並列で読む。通さなければ「差し戻し」で止まる。
//! 2. キューに入れるかの判断：レビューを通した PR を、決まり（`hold` ラベル、前の Track、本文の
//!    `前: #123`、二重）で確かめる。当たらなければマージキューに入れ、当たれば外れるまで見送る。
//! 3. マージキュー（[`crate::MergeQueueEntry`]）：入った順に、CI が通り次第 merge する。
//!
//! 1件は PR の1つの head についての記録で、新しい push があれば新しい件として読み直す（差し戻した件は、
//! 題か本文を直しても読み直す）。状態は保存し（出来事は [`crate::DeckEvent::PrReviewUpdated`]）、画面はマージキューとは別の欄に出す。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{GitHubItem, MergeQueueEntryId, ProjectId, Timestamp};

/// レビューの1件の ID。サービスが `rv{始めた時刻の秒の16進}-{乱数16桁の16進}` の形で作る。
#[typeshare]
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct PrReviewId(pub String);

impl std::fmt::Display for PrReviewId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// レビューの1件の状態。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PrReviewState {
    /// 独立したレビュー担当が読んでいる（読めなかったときの読み直し待ちも含む）。
    Reviewing,
    /// レビュー担当が通さなかった。直す点は `review` にある。新しい push か、題・本文の直しで読み直す。
    Declined,
    /// レビューを通した。決まり（`hold` ラベル、前の Track、本文の `前: #123`、二重）で、今キューに
    /// 入れてよいかを確かめている。
    Judging,
    /// 決まりに当たるので今は入れない。理由は `judgment` にあり、外れたら入れる。
    Held,
    /// マージキューに入れた。ここから先はマージキューの件（`entry`）。
    Enqueued,
    /// 読み終わる前に PR が閉じられたか、Draft に戻った。
    Closed,
}

impl PrReviewState {
    /// レビューか判断が続いている状態。
    pub fn is_active(self) -> bool {
        matches!(
            self,
            PrReviewState::Reviewing | PrReviewState::Judging | PrReviewState::Held
        )
    }
}

/// レビューの判断を出したもの。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewSource {
    /// レビュー担当（AI）が読んだ。
    Ai,
    /// 決まった検査。AI は呼んでいない。
    Check,
    /// 変更が前に通した head と同じなので、その判断を引き継いだ。
    Inherited,
}

/// レビューの判断の出どころ（#302）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewBasis {
    pub source: ReviewSource,
    /// 読んだ担当（ハーネス・モデル・指示の版、足した AI の構成）。先頭が、判断を決めた担当。引き継いだときは、
    /// 前に読んだ担当。決まった検査では空。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reviewers: Vec<String>,
    /// 根拠の場所：当たった検査の名前か、記録のファイルとレビューの ID。
    pub evidence: String,
}

/// PR の1つの head のレビューと判断。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PrReview {
    pub id: PrReviewId,
    pub project: ProjectId,
    pub pr: GitHubItem,
    /// PR の題（読み始めたときの値）。
    pub title: String,
    /// PR のページ。
    pub url: String,
    /// merge する先のブランチ（マージキューの `base`）。
    pub base: String,
    /// 読んだ head。
    pub head_sha: String,
    pub state: PrReviewState,
    /// レビュー担当の判断の理由。通さなかったときは直す点。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review: Option<String>,
    /// その判断の出どころ。判断の前と、この欄を足す前の版の記録では省く。Swift には書き出さない。
    #[typeshare(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub basis: Option<ReviewBasis>,
    /// キューに入れるかの判断の理由（どの決まりに当たったか、当たらなかったか）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub judgment: Option<String>,
    /// 入れたマージキューの件。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry: Option<MergeQueueEntryId>,
    /// 最後の動き（読めなかった理由など）。画面にそのまま出す1行。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// 読んだ題と本文の指紋。差し戻しのあと、題か本文だけを直した PR を読み直すのに使う（#786）。
    /// この欄を足す前の版の記録では省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_print: Option<String>,
    pub started_at: Timestamp,
    pub updated_at: Timestamp,
}

impl PrReview {
    /// 画面に出す状態の名前。
    pub fn state_label(&self) -> &'static str {
        match self.state {
            PrReviewState::Reviewing => "独立レビュー中",
            PrReviewState::Declined => "レビューで差し戻し",
            PrReviewState::Judging => "キューに入れるか確認中",
            PrReviewState::Held => "キュー入りを見送り中",
            PrReviewState::Enqueued => "キューに入れた",
            PrReviewState::Closed => "PR が閉じた",
        }
    }
}

/// [`crate::StateSnapshot::pr_reviews`] に入れる、merge・close 済みの PR の終わった件の数（企画ごと）。
pub const PR_REVIEW_RECENT: usize = 10;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_basis_keeps_its_shape_and_leaves_out_empty_reviewers() {
        let ai = r#"{"source":"ai","reviewers":["claude opus 指示 9f86d081"],"evidence":"e"}"#;
        let check = r#"{"source":"check","evidence":"決まった検査：fork からの PR"}"#;
        for json in [ai, check] {
            let basis: ReviewBasis = serde_json::from_str(json).unwrap();
            assert_eq!(serde_json::to_string(&basis).unwrap(), json);
        }
    }
}
