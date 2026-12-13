//! Idea の精査と判断（#163）。
//!
//! 正本は Issue のコメントにする。AI（Muse・bot）が精査を、Deck が利用者の保留・見送りを、目印つきの
//! コメントで書き、Deck は Deck の GitHub の名義が書いた目印つきのコメントだけを読む（外の人の
//! コメントは読まない。`docs/trust-model.md`）。Deck の記録は読み直せる写しにとどめる。目印の書式は
//! このモジュールの定数と関数で書き手と読み手が共有する。
//!
//! - 採用（Idea → Todo）は今までどおり Track の更新（`POST /v2/tracks/{track}`）で、利用者だけが行う。
//! - 保留は日付まで寝かせる。日付が来るか、保留のあとに Deck の名義の新しいコメント（AI の精査の
//!   書き直しを含み、保留の目印は除く）が付けば戻る。外の人のコメントでは戻らない。
//! - 見送りは Issue を閉じず、[`IDEA_DECLINED_LABEL`] を付けて Track をしまう。
//! - Track に Issue が複数つながっているときは、保留と見送りのコメントをつないだ Issue すべてに書き、
//!   精査と保留はつないだ Issue のうちいちばん新しいものを読む。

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
    /// 最後の保留。保留のあとに Deck の名義の新しいコメントが付いていれば、もう続いていないので省く。
    /// 日付が過ぎたかはサービスが [`IdeaHold::is_active`] で見て、[`crate::CardDisplay::idea`] に出す。
    /// 画面はこの欄で保留中かを決め直さない。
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
    /// 保留の理由。書いていなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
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
///
/// 応答は更新した [`crate::Track`]。サービスはコメントを書いたあと、つないだ作業の
/// [`crate::WorkSummary::triage`] を次の取得を待たずに書き換え、`WorkUpdated` を出す。Idea の列に
/// ない Track には `Conflict` を返す。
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
    /// この時刻まで寝かせる。画面は日付を選ばせ、利用者の地域でのその日の 0 時を UTC にして送る。
    /// 今より前なら `Invalid` を返す。
    pub until: Timestamp,
    /// 理由（1〜2行）。なければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// [`TriageDecision::Decline`] の値。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TriageDecline {
    /// 理由（1〜2行）。なければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// 看板のカードに出す Idea の精査と保留（[`crate::CardDisplay::idea`]）。サービスが表示の時点で決める。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardIdea {
    /// いちばん新しい精査の勧め。精査がなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommend: Option<IdeaRecommendation>,
    /// 保留中なら、寝かせる期限。保留がないか、日付が過ぎたか、保留のあとに動きがあれば省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_until: Option<Timestamp>,
}

/// 見送った Idea の Issue に付けるラベル。このラベルの Issue は看板に足さない。
pub const IDEA_DECLINED_LABEL: &str = "見送り";

const MARK_OPEN: &str = "<!-- ";
const MARK_CLOSE: &str = " -->";
const REVIEW_TAG: &str = "deck-idea-review:";
const HOLD_TAG: &str = "deck-idea-hold:";
const DECLINE_TAG: &str = "deck-idea-decline";

/// コメントの目印1つ。目印は1行で、コメントの最初の行に書く。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdeaMarker {
    /// `<!-- deck-idea-review: adopt by=muse -->`。`by=` は省ける。
    Review {
        recommend: IdeaRecommendation,
        by: Option<String>,
    },
    /// `<!-- deck-idea-hold: until=2027-01-15T00:00:00Z -->`。
    Hold { until: Timestamp },
    /// `<!-- deck-idea-decline -->`。
    Decline,
}

impl IdeaRecommendation {
    fn as_str(self) -> &'static str {
        match self {
            Self::Adopt => "adopt",
            Self::Hold => "hold",
            Self::Decline => "decline",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "adopt" => Some(Self::Adopt),
            "hold" => Some(Self::Hold),
            "decline" => Some(Self::Decline),
            _ => None,
        }
    }
}

impl IdeaMarker {
    /// 目印の行を作る。
    pub fn to_line(&self) -> String {
        let body = match self {
            Self::Review { recommend, by } => match by {
                Some(by) => format!("{REVIEW_TAG} {} by={by}", recommend.as_str()),
                None => format!("{REVIEW_TAG} {}", recommend.as_str()),
            },
            Self::Hold { until } => format!("{HOLD_TAG} until={until}"),
            Self::Decline => DECLINE_TAG.to_string(),
        };
        format!("{MARK_OPEN}{body}{MARK_CLOSE}")
    }

    /// コメントの最初の行から目印を読む。目印でなければ `None`。
    pub fn parse(comment: &str) -> Option<Self> {
        let line = comment.lines().next()?.trim();
        let body = line
            .strip_prefix(MARK_OPEN)?
            .strip_suffix(MARK_CLOSE)?
            .trim();
        if body == DECLINE_TAG {
            return Some(Self::Decline);
        }
        if let Some(rest) = body.strip_prefix(HOLD_TAG) {
            let until = rest.trim().strip_prefix("until=")?;
            return Timestamp::parse_rfc3339(until)
                .ok()
                .map(|until| Self::Hold { until });
        }
        let rest = body.strip_prefix(REVIEW_TAG)?;
        let mut words = rest.split_whitespace();
        let recommend = IdeaRecommendation::parse(words.next()?)?;
        let by = match words.next() {
            Some(word) => Some(word.strip_prefix("by=")?.to_string()).filter(|by| !by.is_empty()),
            None => None,
        };
        if words.next().is_some() {
            return None;
        }
        Some(Self::Review { recommend, by })
    }
}

/// コメントの最初の行が、Deck の Idea の目印（`<!-- deck-idea…`）に見えるか。読めない形でも、目印に
/// 似ていれば `true`。精査を書く AI のふつうのコメントの道具は、これに当たる本文を断る（保留や見送りを
/// AI が書けないように。精査は専用の道具で書き、目印は Deck が作る）。
pub fn looks_like_idea_marker(comment: &str) -> bool {
    comment
        .lines()
        .next()
        .is_some_and(|line| line.trim().starts_with("<!-- deck-idea"))
}

/// AI の精査のコメントの本文。1行目に Deck が作った目印、空行のあとに精査の本文。
pub fn idea_review_comment(recommend: IdeaRecommendation, by: &str, text: &str) -> String {
    let marker = IdeaMarker::Review {
        recommend,
        by: Some(by.to_string()),
    };
    format!("{}\n\n{}", marker.to_line(), text.trim())
}

/// 目印の行を除いた本文。
pub fn idea_comment_text(comment: &str) -> &str {
    match comment.split_once('\n') {
        Some((first, rest)) if IdeaMarker::parse(first).is_some() => rest.trim_start_matches('\n'),
        _ if IdeaMarker::parse(comment).is_some() => "",
        _ => comment,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Timestamp {
        Timestamp::parse_rfc3339(text).unwrap()
    }

    #[test]
    fn markers_round_trip() {
        let markers = [
            IdeaMarker::Review {
                recommend: IdeaRecommendation::Adopt,
                by: Some("muse".into()),
            },
            IdeaMarker::Review {
                recommend: IdeaRecommendation::Decline,
                by: None,
            },
            IdeaMarker::Hold {
                until: at("2027-01-15T00:00:00Z"),
            },
            IdeaMarker::Decline,
        ];
        for marker in markers {
            let comment = format!("{}\n本文", marker.to_line());
            assert_eq!(IdeaMarker::parse(&comment), Some(marker));
            assert_eq!(idea_comment_text(&comment), "本文");
        }
        assert_eq!(
            IdeaMarker::Hold {
                until: at("2027-01-15T00:00:00Z")
            }
            .to_line(),
            "<!-- deck-idea-hold: until=2027-01-15T00:00:00Z -->"
        );
    }

    #[test]
    fn other_comments_are_not_markers() {
        for comment in [
            "ふつうのコメント",
            "<!-- deck-idea-review: maybe -->",
            "<!-- deck-idea-review: adopt muse -->",
            "<!-- deck-idea-hold: until=あした -->",
            "本文\n<!-- deck-idea-decline -->",
            "",
        ] {
            assert_eq!(IdeaMarker::parse(comment), None, "{comment}");
            assert_eq!(idea_comment_text(comment), comment);
        }
    }

    #[test]
    fn a_hold_is_active_until_its_date() {
        let hold = IdeaHold {
            until: at("2027-01-15T00:00:00Z"),
            reason: None,
            at: at("2026-12-13T00:00:00Z"),
            url: String::new(),
        };
        assert!(hold.is_active(at("2027-01-14T23:59:59Z")));
        assert!(!hold.is_active(at("2027-01-15T00:00:00Z")));
    }

    #[test]
    fn a_review_comment_reads_back_and_lookalikes_are_caught() {
        let body = idea_review_comment(IdeaRecommendation::Hold, "muse", " 良い点\n悪い点 ");
        assert_eq!(
            IdeaMarker::parse(&body),
            Some(IdeaMarker::Review {
                recommend: IdeaRecommendation::Hold,
                by: Some("muse".into()),
            })
        );
        assert_eq!(idea_comment_text(&body), "良い点\n悪い点");
        assert!(looks_like_idea_marker(
            "  <!-- deck-idea-hold: until=x -->\n理由"
        ));
        assert!(looks_like_idea_marker("<!-- deck-idea-decline -->"));
        assert!(!looks_like_idea_marker(
            "ふつうのコメント\n<!-- deck-idea-decline -->"
        ));
    }
}
