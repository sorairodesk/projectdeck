//! レビュー担当ごとの採点表（#249 の次の段）。
//!
//! 独立レビューの当たり外れの記録（サービスの `review-findings.jsonl`）を、レビュー担当（モデル・指示の版・
//! 足した AI の構成）ごとに数える。指摘を採ったかは、差し戻しのあとに差分の変えた行が変わったかで
//! 見る（BitsAI-CR の Outdated Rate と同じ考え方）。見落としは、通したあとで戻された PR を数える。
//!
//! 今は CLI（`deck-cli review-scores`）だけが使うので、型は Swift に書き出さず（typeshare なし）、
//! ルートも [`crate::Route`] に入れない。パスは [`review_score_paths`] に置く。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{ProjectId, Timestamp};

/// 数える日数の既定。
pub const REVIEW_SCORES_DAYS: u32 = 30;
/// 数える日数の上限。
pub const REVIEW_SCORES_MAX_DAYS: u32 = 365;

/// [`review_score_paths::REVIEW_SCORES`] の問い合わせ。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewScoresQuery {
    /// この企画だけ。ないときは全部の企画。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    /// 今からさかのぼる日数（既定 [`REVIEW_SCORES_DAYS`]、上限 [`REVIEW_SCORES_MAX_DAYS`]）。判断の
    /// 時刻で絞る。結果（採用・棄却など）は、判断が期間の中なら期間の後のものも数える。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days: Option<u32>,
}

/// レビュー担当ごとの採点表（`GET /v2/review-scores`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewScores {
    /// 数えた期間の始まり。
    pub since: Timestamp,
    /// 数えた期間の終わり（集めた時刻）。
    pub until: Timestamp,
    /// 絞った企画。全部の企画なら省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    /// レビュー担当ごとの数。判断の多い順。
    pub reviewers: Vec<ReviewerScore>,
    /// 記録を読めなかったときの理由。記録がまだないだけなら省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// レビュー担当1人の数。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewerScore {
    /// レビュー担当（モデルと指示の版、足した AI の構成）。
    pub reviewer: String,
    /// 判断の数。
    pub verdicts: u32,
    /// 差し戻した数。
    pub declined: u32,
    /// 差し戻しのあと、次の head で差分が変わった（指摘を採った）数。
    pub adopted: u32,
    /// 差し戻しのあと、差分を変えずに押し返された数。
    pub rejected: u32,
    /// 差し戻しのまま PR が閉じた数。
    pub pr_closed: u32,
    /// 差し戻しの結果がまだ出ていない数。
    pub open: u32,
    /// 差し戻しに再現が添えてあった数。
    pub with_repro: u32,
    /// 通した PR の数（同じ PR を何度通しても1つ）。
    pub passed_prs: u32,
    /// 通したあとで、戻す PR が merge された PR の数（見落とし）。
    pub reverted_after_pass: u32,
    /// 的中率（%、採用 ÷（採用＋棄却））。分母が 0 なら省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hit_rate: Option<u32>,
    /// 見落とし率（%、見落とし ÷ 通した PR）。分母が 0 なら省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub miss_rate: Option<u32>,
    /// 差し戻しの当たった項目（`kind`）ごとの数。多い順。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<ReviewKindScore>,
    /// 書いた側ごとの数（#851）。判断の多い順。前の版のサービスは返さない。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authors: Vec<ReviewAuthorScore>,
}

/// 1人のレビュー担当が、1つの書いた側（実行役とモデル）の PR を読んだ分の数（#851）。各数の意味は
/// [`ReviewerScore`] と同じ。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewAuthorScore {
    /// PR を書いた作業の実行役とモデル（`claude_code claude-opus-5`）。違うものが2つ以上あれば「 と 」でつなぐ。分からなければ
    /// （起動の記録がない、この欄を残す前の版の判断）省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub verdicts: u32,
    pub declined: u32,
    pub adopted: u32,
    pub rejected: u32,
    pub passed_prs: u32,
    pub reverted_after_pass: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hit_rate: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub miss_rate: Option<u32>,
}

/// 当たった項目1つの数。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewKindScore {
    pub kind: String,
    pub declined: u32,
    pub adopted: u32,
    pub rejected: u32,
}

/// 割合（%、四捨五入）。分母が 0 なら `None`。
pub fn review_rate(part: u32, whole: u32) -> Option<u32> {
    (whole > 0)
        .then(|| ((u64::from(part) * 200 + u64::from(whole)) / (u64::from(whole) * 2)) as u32)
}

/// 採点表のパス。
pub mod review_score_paths {
    /// サービスの router に書くひな形。問い合わせは [`super::ReviewScoresQuery`]。
    pub const REVIEW_SCORES: &str = "/v2/review-scores";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_round_and_skip_an_empty_denominator() {
        assert_eq!(review_rate(0, 0), None);
        assert_eq!(review_rate(1, 3), Some(33));
        assert_eq!(review_rate(2, 3), Some(67));
        assert_eq!(review_rate(1, 2), Some(50));
        assert_eq!(review_rate(5, 5), Some(100));
    }
}
