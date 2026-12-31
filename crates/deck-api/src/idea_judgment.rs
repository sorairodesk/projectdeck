//! Idea の一括の判定（#163 の続き）。企画の Idea の列を AI がまとめて読み、Todo に上げるかの勧めを
//! 1件に1つ出す。
//!
//! - 判定は勧めだけ。列・ラベル・Issue には何も書かない。上げる（採用）・見送る・保留は、利用者が
//!   今までどおりの操作（`POST /v2/tracks/{track}`、[`crate::TriageTrackRequest`]）で決める。
//! - 頼まれたときだけ動く。読むのは、まだ判定していない Idea と、前の判定のあとに中身（題・本文・
//!   Deck の名義のコメント・つながった PR のマージ）が変わった Idea だけ。保留中の Idea は読まない。
//! - 判定は手元のファイルに残す。Issue のコメントに書く1件ずつの精査（[`crate::IdeaReview`]）とは別。
//!
//! 今は Web 版だけが使うので、型は Swift に書き出さず（typeshare なし）、ルートも [`crate::Route`] に
//! 入れない。パスは [`idea_judgment_paths`] に置く。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{GitHubItem, IdempotencyKey, ProjectId, Timestamp, TrackId};

/// パス。
pub mod idea_judgment_paths {
    /// 企画の判定の一覧（`GET`、`?project=…`）と、判定を始める（`POST`、本文は
    /// [`super::StartIdeaJudgmentRequest`]）。応答はどちらも [`super::IdeaJudgmentList`]。
    pub const IDEA_JUDGMENTS: &str = "/v2/idea-judgments";
    /// 要相談に答える（`POST`、本文は [`super::AnswerIdeaRequest`]、応答は [`super::IdeaAnswer`]）。
    pub const IDEA_JUDGMENT_ANSWERS: &str = "/v2/idea-judgments/answers";
}

/// `GET /v2/idea-judgments` の問い合わせ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdeaJudgmentQuery {
    pub project: ProjectId,
}

/// `POST /v2/idea-judgments` の本文。判定は裏で進むので、応答は始めた時点の一覧。もう進んでいれば
/// `Conflict`、判定するものがなければ始めずに今の一覧を返す。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StartIdeaJudgmentRequest {
    pub project: ProjectId,
}

/// 要相談への答えの長さの上限（文字数）。
pub const IDEA_ANSWER_MAX_CHARS: usize = 2000;

/// `POST /v2/idea-judgments/answers` の本文。利用者の答えを、問いを添えて Issue のコメントに書く。
/// 要相談でない Idea、もう答えた Idea、保留中の Idea、もう Idea の列にない Track と、問いが替わっていた
/// ときは `Conflict`。列は変えない。答えは次の判定の材料になる。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AnswerIdeaRequest {
    pub track: TrackId,
    /// 利用者が見て答えた問い（[`IdeaJudgment::asked`]）。今の問いと違えば書かない（読み直しで替わった問いに、
    /// 前の問いへの答えを付けないため）。
    pub question: String,
    /// 選んだ選択肢の文か、自由に書いた文。両方なら続けて入れる。
    pub answer: String,
    pub idempotency_key: IdempotencyKey,
}

/// 要相談への答え。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdeaAnswer {
    pub text: String,
    pub at: Timestamp,
    /// 書いたコメントの URL。
    pub url: String,
}

/// 勧め。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum IdeaVerdict {
    /// Todo に上げる。
    Adopt,
    /// 利用者に決めてもらうことがある（[`IdeaJudgment::question`]）。
    Ask,
    /// 見送る（もう要らない・済んでいる・ほかと重なる）。
    Decline,
    /// 今は上げない。Idea のまま置く。
    Later,
}

impl IdeaVerdict {
    /// 画面に出す順。
    pub const ALL: [Self; 4] = [Self::Adopt, Self::Ask, Self::Decline, Self::Later];

    /// 画面に出す名前。
    pub fn label(self) -> &'static str {
        match self {
            Self::Adopt => "上げる",
            Self::Ask => "要相談",
            Self::Decline => "見送る",
            Self::Later => "今は上げない",
        }
    }
}

/// 判定1つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdeaJudgment {
    pub verdict: IdeaVerdict,
    /// 理由（1〜2文）。Markdown ではなく、そのままの文として出す。
    pub reason: String,
    /// 利用者に決めてもらうこと。[`IdeaVerdict::Ask`] のときだけ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    /// 問いの答えの選択肢。先頭がおすすめ。選べる形にならない問いでは空。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// 判定した時刻。
    pub at: Timestamp,
    /// 判定したモデル。読めなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 確度（0〜100、AI の自己申告）。目安であって、権限の境界ではない。自動で進めるのは「精査済み」の印
    /// （[`crate::CardIdea::vetted`]）までで、採用は利用者だけが決める。この欄のない判定は省き、自動で進めない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<u8>,
}

impl IdeaJudgment {
    /// 利用者に答えてもらう問い。要相談なのに問いがなければ、理由を問いとして出す。要相談でなければ `None`。
    pub fn asked(&self) -> Option<&str> {
        (self.verdict == IdeaVerdict::Ask).then(|| self.question.as_deref().unwrap_or(&self.reason))
    }
}

/// Idea の列の Track 1つと、その判定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdeaJudgmentRow {
    pub track: TrackId,
    pub title: String,
    /// つないだ最初の Issue。
    pub issue: GitHubItem,
    /// まだ判定していなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judgment: Option<IdeaJudgment>,
    /// 要相談への利用者の答え。次に判定すると、答えを読んだ新しい判定に替わって消える。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<IdeaAnswer>,
    /// 判定のあとに Issue か題が動いた。中身が変わったかは、次に判定するときに確かめる。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub moved: bool,
}

/// 判定の1回の進み具合。サービスを起動し直すと消える（判定そのものは残る）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdeaJudgmentRun {
    pub started_at: Timestamp,
    /// 終わった時刻。進んでいる間は省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Timestamp>,
    /// AI に読ませる Idea の数。材料を集め終わるまでは 0。
    pub total: u32,
    /// 判定が付いた Idea の数。
    pub done: u32,
    /// 中身が前と同じなので読ませなかった Idea の数。
    pub unchanged: u32,
    /// 使った費用の目安（100万分の1ドル）。
    pub cost_micro_usd: i64,
    /// 時間切れなどで、使った費用が分からない回の数（`cost_micro_usd` に入っていない）。
    #[serde(default, skip_serializing_if = "is_zero")]
    pub uncosted: u32,
    /// 途中で止まった理由。付いた判定は残り、もう一度始めると残りだけを読む。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl IdeaJudgmentRun {
    pub fn running(&self) -> bool {
        self.finished_at.is_none()
    }
}

/// 企画の判定の一覧。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdeaJudgmentList {
    pub project: ProjectId,
    /// Idea の列の Track（看板の順）。保留中のものと、Issue のないもの（読むものがない）は入れない。
    pub rows: Vec<IdeaJudgmentRow>,
    /// まだ判定していないか、判定のあとに答えたか動いた Idea の数。
    pub waiting: u32,
    /// この企画でいちばん新しい（進んでいるものも含む）判定。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<IdeaJudgmentRun>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_judgment_without_confidence_still_reads() {
        let judgment: IdeaJudgment = serde_json::from_value(serde_json::json!({
            "verdict": "adopt", "reason": "理由", "at": "2026-12-01T08:00:00Z",
        }))
        .unwrap();
        assert_eq!(judgment.confidence, None);
    }

    #[test]
    fn a_row_without_a_judgment_is_written_short() {
        let row = IdeaJudgmentRow {
            track: TrackId("t".into()),
            title: "案".into(),
            issue: GitHubItem::new(
                crate::RepoRef {
                    owner: "o".into(),
                    name: "r".into(),
                },
                crate::IssueNumber(1),
            ),
            judgment: None,
            answer: None,
            moved: false,
        };
        let short = serde_json::json!({
            "track": "t", "title": "案",
            "issue": {"repo": {"owner": "o", "name": "r"}, "number": 1},
        });
        assert_eq!(serde_json::to_value(&row).unwrap(), short);
        assert_eq!(
            serde_json::from_value::<IdeaJudgmentRow>(short).unwrap(),
            row
        );
    }
}
