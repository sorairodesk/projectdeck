//! Idea の精査と判断（#163）。
//!
//! 正本は Issue のコメントにする。AI（Muse・bot）が精査を、Deck が利用者の保留・見送りを、目印つきの
//! コメントで書き、Deck は Deck の GitHub の名義が書いた目印つきのコメントだけを読む（外の人の
//! コメントは読まない。`docs/trust-model.md`）。Deck の記録は読み直せる写しにとどめる。
//!
//! - 採用（Idea → Todo）は今までどおり Track の更新（`POST /v2/tracks/{track}`）で、利用者だけが行う。
//! - 保留は日付まで寝かせる。日付が来るか、保留のあとに新しいコメントが付けば戻る。
//! - 見送りは Issue を閉じず、「見送り」ラベルを付けて Track をしまう。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{IdempotencyKey, Timestamp};

/// Idea の作業（Issue）の精査と判断の写し（[`crate::WorkSummary::triage`]）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdeaTriage {
    /// いちばん新しい精査。なければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<IdeaReview>,
    /// 続いている保留。最後の保留のあとに新しいコメントが付いていれば、もう続いていないので省く。
    /// 日付が過ぎたかは読む側が [`IdeaHold::is_active`] で見る。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<IdeaHold>,
}

/// AI が書いた精査1つ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdeaReview {
    /// 勧め。
    pub recommend: IdeaRecommendation,
    /// 精査の本文（Markdown。良い点、悪い点、手間、注意、勧めの理由）。目印の行は除いてある。
    pub text_markdown: String,
    /// 書いたエージェントの名前（目印に書いたもの。`muse`、`dot` など）。書いていなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// コメントを書いた時刻。
    pub at: Timestamp,
    /// コメントの URL。
    pub url: String,
}

/// 精査の勧め。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum IdeaRecommendation {
    Adopt,
    Hold,
    Decline,
}

/// 利用者が決めた保留1つ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdeaHold {
    /// この時刻まで寝かせる。
    pub until: Timestamp,
    /// 保留の理由。
    pub reason: String,
    /// 保留を書いた時刻。
    pub at: Timestamp,
    /// コメントの URL。
    pub url: String,
}

impl IdeaHold {
    /// `now` の時点で、まだ寝かせておく保留か。
    pub fn is_active(&self, now: Timestamp) -> bool {
        now < self.until
    }
}

/// `POST /v2/tracks/{track}/triage` の本文。Idea の列の Track を保留か見送りにする。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TriageTrackRequest {
    pub decision: TriageDecision,
    pub idempotency_key: IdempotencyKey,
}

/// 利用者の判断。採用は Track の更新で行うので、ここには入れない。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum TriageDecision {
    /// 日付まで寝かせる。つないだ Issue に、日付と理由を書いた保留のコメントを書く。
    Hold(TriageHold),
    /// 見送る。つないだ Issue に理由のコメントを書き、「見送り」ラベルを付けて、Track をしまう。
    /// Issue は閉じない。
    Decline(TriageDecline),
}

/// [`TriageDecision::Hold`] の値。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TriageHold {
    /// この時刻まで寝かせる。今より後にする。
    pub until: Timestamp,
    /// 理由（1〜2行）。空でもよい。
    #[serde(default)]
    pub reason: String,
}

/// [`TriageDecision::Decline`] の値。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TriageDecline {
    /// 理由（1〜2行）。空でもよい。
    #[serde(default)]
    pub reason: String,
}
