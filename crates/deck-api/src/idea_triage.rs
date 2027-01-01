//! Idea の精査と判断（#163）。
//!
//! 正本は Issue のコメントにする。AI（Muse・bot）が精査を、Deck が利用者の保留・見送りを、目印つきの
//! コメントで書き、Deck は Deck の GitHub の名義が書いた目印つきのコメントだけを読む（外の人の
//! コメントは読まない。`docs/security.md`）。Deck の記録は読み直せる写しにとどめる。目印の書式は
//! このモジュールの定数と関数で書き手と読み手が共有する。
//!
//! - 採用（Idea → Todo）は今までどおり Track の更新（`POST /v2/tracks/{track}`）で、利用者だけが行う。
//! - 保留は日付まで寝かせる。日付が来るか、保留のあとに Deck の名義の目印のないコメントか見送りが
//!   付けば戻る。AI の精査の書き直しでは戻らない（保留を決めるのは利用者だけ。精査は新しいものに
//!   変わる）。外の人のコメントでも戻らない。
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
    /// 最後の保留。保留のあとに Deck の名義の目印のないコメントか見送りが付いていれば、もう続いていない
    /// ので省く（AI の精査では省かない）。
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
    /// 精査の本文（Markdown。良い点、悪い点、手間、注意、勧めの理由）。目印の行は除いてある。確度のある
    /// 精査では、これが確度の根拠にもなる（提案にするときは [`crate::IdeaSuggestion::rationale_markdown`] に
    /// 入れる）。
    pub text_markdown: String,
    /// 書いたエージェントの名前（目印に書いたもの。`muse`、`dot` など）。書いていなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// コメントを書いた時刻。
    pub at: Timestamp,
    /// コメントの URL。
    pub url: String,
    /// 確度（0〜100、エージェントの自己申告）。目安であって、権限の境界ではない。自動で進めるのは
    /// 「精査済み」の印（[`CardIdea::vetted`]）までで、採用は利用者だけが決める。この欄のない精査（前の版を
    /// 含む）は「確度なし」として省き、自動で進めない。コメントでの書き方は [`idea_review_comment_scored`]。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<u8>,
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum TriageDecision {
    /// 日付まで寝かせる。つないだ Issue に、日付と理由を書いた保留のコメントを書く。
    Hold(TriageHold),
    /// 見送る。つないだ Issue に理由のコメントを書き、「見送り」ラベルを付けて、Track をしまう。
    /// Issue は閉じない。
    Decline(TriageDecline),
}
crate::adjacent::adjacent_deserialize!(TriageDecision, content = "data", {
    "hold" => Hold(TriageHold),
    "decline" => Decline(TriageDecline),
});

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
    /// いちばん新しい精査の確度（[`IdeaReview::confidence`]）。確度がなければ省く。権限の境界ではない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<u8>,
    /// 精査済みの印。確度が企画のしきい値（[`crate::IdeaConfidenceSetting`]）以上のときに付ける。確度か
    /// しきい値がなければ付けない。看板の列は増やさない。自動で進めるのはこの印までで、採用（Idea → Todo）は
    /// 利用者だけが決める。確度は目安で、この印を権限の判断に使わない。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub vetted: bool,
}

/// 保留と見送りの理由の長さの上限（文字数）。サービスはこれを超える理由を `Invalid` で断る。
pub const TRIAGE_REASON_MAX_CHARS: usize = 2000;

/// 見送った Idea の Issue に付けるラベル。このラベルの Issue は看板に足さない。
pub const IDEA_DECLINED_LABEL: &str = "見送り";

const MARK_OPEN: &str = "<!-- ";
const MARK_CLOSE: &str = " -->";
const REVIEW_TAG: &str = "deck-idea-review:";
const HOLD_TAG: &str = "deck-idea-hold:";
const DECLINE_TAG: &str = "deck-idea-decline";
const CONFIDENCE_TAG: &str = "deck-idea-confidence:";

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
        let body = marker_body(comment.lines().next()?)?;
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

/// 目印の行の中身（`<!--` と `-->` の間を、空白と幅のない文字を落としたもの）。HTML のコメントの形で
/// なければ `None`。書き手と読み手は、どちらもこれで目印を見分ける。
fn marker_body(line: &str) -> Option<&str> {
    let invisible = |c: char| {
        c.is_whitespace() || matches!(c, '\u{feff}' | '\u{200b}'..='\u{200d}' | '\u{2060}')
    };
    let line = line.trim_matches(invisible);
    let body = line
        .strip_prefix(MARK_OPEN.trim_end())?
        .strip_suffix(MARK_CLOSE.trim_start())?;
    Some(body.trim_matches(invisible))
}

/// コメントが、Deck の Idea の目印（`deck-idea…`）を持っていそうか。読めない形でも、空でない最初の行が
/// 目印に似ているか、本文のどこかに保留・見送りの目印の名前があれば `true`。AI のふつうのコメントの
/// 道具は、これに当たる本文を断る（保留や見送りを AI が書けないように。精査は専用の道具で書き、目印は
/// Deck が作る）。
pub fn looks_like_idea_marker(comment: &str) -> bool {
    let lower = comment.to_lowercase();
    if lower.contains(HOLD_TAG.trim_end_matches(':')) || lower.contains(DECLINE_TAG) {
        return true;
    }
    lower
        .lines()
        .find(|line| !line.trim().is_empty())
        .and_then(|line| {
            let line = line.trim();
            line.strip_prefix("<!--")
                .map(|rest| rest.trim_start().to_string())
        })
        .is_some_and(|body| body.starts_with("deck-idea"))
}

/// AI の精査のコメントの本文。1行目に Deck が作った目印、空行のあとに精査の本文。
pub fn idea_review_comment(recommend: IdeaRecommendation, by: &str, text: &str) -> String {
    let marker = IdeaMarker::Review {
        recommend,
        by: Some(by.to_string()),
    };
    format!("{}\n\n{}", marker.to_line(), text.trim())
}

/// 確度と根拠のある精査のコメントの本文。[`idea_review_comment`] の目印の次の行に、確度の行
/// （`<!-- deck-idea-confidence: 80 -->`）を足す。`text` は確度の根拠を含む精査の本文。
///
/// 目印の行には足さない。前の版は目印の行に知らない語があると精査そのものを読まないが、2行目は本文の中の
/// HTML のコメントとして読み飛ばせる。
///
/// `confidence` は 0〜100。呼ぶ側が確かめる（範囲の外の値は、読むときに「確度なし」になる）。確度は
/// エージェントの自己申告の目安で、権限の境界ではない。
pub fn idea_review_comment_scored(
    recommend: IdeaRecommendation,
    by: &str,
    confidence: u8,
    text: &str,
) -> String {
    let marker = IdeaMarker::Review {
        recommend,
        by: Some(by.to_string()),
    };
    format!(
        "{}\n{MARK_OPEN}{CONFIDENCE_TAG} {confidence}{MARK_CLOSE}\n\n{}",
        marker.to_line(),
        text.trim()
    )
}

/// 精査のコメントの確度。精査の目印の次の行だけを読む（本文に書いた確度の行は読まない）。確度の行がないか、
/// 0〜100 の整数でなければ `None`。
pub fn idea_review_confidence(comment: &str) -> Option<u8> {
    let Some(IdeaMarker::Review { .. }) = IdeaMarker::parse(comment) else {
        return None;
    };
    let body = marker_body(comment.lines().nth(1)?)?;
    let value: u8 = body.strip_prefix(CONFIDENCE_TAG)?.trim().parse().ok()?;
    (value <= 100).then_some(value)
}

/// 目印の行と、読めた確度の行を除いた本文。
pub fn idea_comment_text(comment: &str) -> &str {
    if IdeaMarker::parse(comment).is_none() {
        return comment;
    }
    let after_first_line = |text| str::split_once(text, '\n').map_or("", |(_, rest)| rest);
    let mut rest = after_first_line(comment);
    if idea_review_confidence(comment).is_some() {
        rest = after_first_line(rest);
    }
    rest.trim_start_matches('\n')
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 確度と精査済みの欄がない前の版の JSON は、確度なし・印なしで読む。
    #[test]
    fn old_json_without_confidence_reads_as_unscored() {
        let review: IdeaReview = serde_json::from_value(serde_json::json!({
            "recommend": "adopt", "text_markdown": "本文",
            "at": "2026-12-01T08:00:00Z", "url": "u",
        }))
        .unwrap();
        assert_eq!(review.confidence, None);
        let card: CardIdea =
            serde_json::from_value(serde_json::json!({"recommend": "adopt"})).unwrap();
        assert_eq!((card.confidence, card.vetted), (None, false));
    }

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
    fn a_scored_review_comment_carries_its_confidence_apart_from_the_marker() {
        let body = idea_review_comment_scored(IdeaRecommendation::Adopt, "dot", 80, " 根拠 ");
        assert_eq!(
            body,
            "<!-- deck-idea-review: adopt by=dot -->\n<!-- deck-idea-confidence: 80 -->\n\n根拠"
        );
        // 目印の行は確度のない精査と同じなので、前の版も精査として読める。
        assert_eq!(
            IdeaMarker::parse(&body),
            Some(IdeaMarker::Review {
                recommend: IdeaRecommendation::Adopt,
                by: Some("dot".into()),
            })
        );
        assert_eq!(idea_review_confidence(&body), Some(80));
        assert_eq!(idea_comment_text(&body), "根拠");
        let edited = body.replace('\n', "\r\n");
        assert_eq!(idea_review_confidence(&edited), Some(80));
        assert_eq!(idea_comment_text(&edited).trim(), "根拠");
    }

    #[test]
    fn a_review_without_a_readable_confidence_line_is_unscored() {
        let unscored = idea_review_comment(
            IdeaRecommendation::Adopt,
            "dot",
            "<!-- deck-idea-confidence: 99 -->",
        );
        assert_eq!(idea_review_confidence(&unscored), None);
        assert_eq!(
            idea_comment_text(&unscored),
            "<!-- deck-idea-confidence: 99 -->"
        );
        for line in ["101", "-1", "80.5", "高い", ""] {
            let body = format!(
                "<!-- deck-idea-review: adopt -->\n<!-- deck-idea-confidence: {line} -->\n本文"
            );
            assert_eq!(idea_review_confidence(&body), None, "{line}");
        }
        let hold = "<!-- deck-idea-hold: until=2027-01-15T00:00:00Z -->\n<!-- deck-idea-confidence: 80 -->";
        assert_eq!(idea_review_confidence(hold), None);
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
        assert!(looks_like_idea_marker(
            "ふつうのコメント\n<!-- deck-idea-decline -->"
        ));
        assert!(!looks_like_idea_marker("ふつうのコメント"));
        // 読み手が目印として読む形は、どれも断る。
        for lookalike in [
            "<!--  deck-idea-hold: until=2099-01-01T00:00:00Z -->",
            "<!-- \tdeck-idea-decline -->",
            "<!-- \u{3000}deck-idea-hold: until=2099-01-01T00:00:00Z -->",
            "\u{feff}<!-- deck-idea-hold: until=2099-01-01T00:00:00Z -->",
            "\n\n<!-- DECK-IDEA-review: adopt -->",
            "<!--deck-idea-review: adopt-->",
        ] {
            assert!(looks_like_idea_marker(lookalike), "{lookalike:?}");
        }
        assert_eq!(
            IdeaMarker::parse("<!--  deck-idea-hold: until=2099-01-01T00:00:00Z -->"),
            Some(IdeaMarker::Hold {
                until: at("2099-01-01T00:00:00Z")
            })
        );
    }
}
