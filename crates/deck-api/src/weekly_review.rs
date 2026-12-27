//! 週ごとの振り返り（#230 の最初の段）。
//!
//! 1週間の判断（閉じた判断待ち）、終わった Track と止まった Track、作業の PR の失敗（#150 の記録）、
//! Claude の使った量（#526 の金額の目安）、まだ答えていない判断待ち、Track ごとの時間の使い方（#254）を、
//! 1つの応答にまとめる。
//! サービスが呼ばれたときに今の記録から集める。集めた週の写し（答えていない判断待ち・止まった Track・
//! 失敗の ID と題だけ）を残し、翌週の振り返りで、それぞれが今どうなったかを [`WeeklyFollowUp`] に出す
//! （#230 の次の段）。頼まれたときだけ、来週の判断に効く材料を AI が根拠つきで選び（[`WeeklyPicks`]）、
//! その週の写しに残す。
//!
//! Swift のアプリは使わない（使うのは Web 版と CLI の `deck-cli weekly`）ので、型は Swift に書き出さず
//! （typeshare なし）、ルートも [`crate::Route`] に入れない。パスは [`weekly_review_paths`] に置く。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    AttentionId, ClaudeUsageBreakdown, Column, IssueNumber, ProjectId, RepoRef, SessionId,
    Timestamp, TrackId,
};

/// 振り返る日数の既定。
pub const WEEKLY_REVIEW_DAYS: u32 = 7;
/// 振り返る日数の上限。
pub const WEEKLY_REVIEW_MAX_DAYS: u32 = 31;
/// 作業中・Preview のまま、この日数より長く動いていない Track を「止まった」とする。
pub const WEEKLY_REVIEW_STALL_DAYS: u32 = 2;

/// [`weekly_review_paths::WEEKLY_REVIEW`] の問い合わせ。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WeeklyReviewQuery {
    /// この企画だけ。ないときは全部の企画。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    /// 今からさかのぼる日数（既定 [`WEEKLY_REVIEW_DAYS`]、上限 [`WEEKLY_REVIEW_MAX_DAYS`]）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days: Option<u32>,
}

/// 週ごとの振り返り（`GET /v2/weekly-review`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WeeklyReview {
    /// 振り返った期間の始まり。
    pub since: Timestamp,
    /// 振り返った期間の終わり（集めた時刻）。
    pub until: Timestamp,
    /// 絞った企画。全部の企画なら省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    /// 期間の中で閉じた判断待ち（権限の確認を除く）。新しい順。
    pub decisions: Vec<WeeklyDecision>,
    /// まだ答えていない判断待ち（権限の確認を除く）。古い順。
    pub pending: Vec<WeeklyDecision>,
    /// 期間の中で Done の列に入った Track。新しい順。
    pub tracks_done: Vec<WeeklyTrack>,
    /// 作業中・Preview のまま [`WEEKLY_REVIEW_STALL_DAYS`] 日より長く動いていない Track。古い順。
    pub tracks_stalled: Vec<WeeklyTrack>,
    /// 期間の中で記録した、作業の PR の失敗。新しい順。
    pub incidents: Vec<WeeklyIncident>,
    /// 失敗の記録を読めなかったときの理由。記録がまだないだけなら省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incidents_error: Option<String>,
    /// Claude の使った量（金額の目安）。数えられなかったときは省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<WeeklyCost>,
    /// Track ごとの時間の使い方（#254）。期間の中で列にいたか判断待ちが開いていた Track だけ。列にいた
    /// 時間の長い順。仕組み（判断の流れ・委任の範囲・確認の待ち）を見直すためのもので、人の評価には
    /// 使わない。前の版のサービスは送らないので、ないときは空。
    #[serde(default)]
    pub time_use: Vec<WeeklyTimeUse>,
    /// 前の週の振り返りに残っていたもの（答えていない判断待ち・止まった Track・失敗）の、今の状態。
    /// 前の週の写しがないとき（初めての週・前の版のサービス）は省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_up: Option<WeeklyFollowUp>,
    /// AI が選んだ来週の材料（[`weekly_review_paths::WEEKLY_PICKS`] で頼んだときだけ）。この週にまだ
    /// 頼んでいないとき（前の版のサービスも）は省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picks: Option<WeeklyPicks>,
}

/// [`weekly_review_paths::WEEKLY_PICKS`] で送る本文。期間と企画は [`WeeklyReviewQuery`] と同じ。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WeeklyPicksRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days: Option<u32>,
    /// この週にもう選んだ材料があっても、選び直す。省けば残っているものを返す。
    #[serde(default)]
    pub redo: bool,
}

/// AI（Claude）が振り返りから選んだ、来週の判断が変わりそうな材料。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WeeklyPicks {
    /// 選んだ時刻。
    pub at: Timestamp,
    /// 材料（多くて5件）。根拠が振り返りにないものは除いてある。
    #[serde(default)]
    pub picks: Vec<WeeklyPick>,
    /// 選べなかったときの理由（claude が使えない・利用の枠が切れた・答えが壊れていた）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// 来週の材料1つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WeeklyPick {
    pub title: String,
    /// なぜ来週の判断に効くかの一言（AI が書いたもの）。
    pub reason: String,
    /// 根拠にした振り返りの項目（1つ以上）。
    pub evidence: Vec<WeeklyEvidence>,
}

/// 材料の根拠にした、振り返りの項目1つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WeeklyEvidence {
    /// 判断待ち（決めたもの・答えていないもの）。
    Decision { id: AttentionId, title: String },
    /// Track（終わったもの・止まったもの）。
    Track {
        id: TrackId,
        project: ProjectId,
        title: String,
    },
    /// 作業の PR（失敗したもの）。
    Pr {
        repo: RepoRef,
        pr: IssueNumber,
        title: String,
    },
    /// この版が知らない種類。
    #[serde(other)]
    Other,
}

/// 前の週から（#230）。前の週の写しの項目ごとに、今の状態を機械的に（記録だけで）決めたもの。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WeeklyFollowUp {
    /// 前の週の振り返りの期間の始まり。
    pub since: Timestamp,
    /// 前の週の振り返りを集めた時刻。
    pub until: Timestamp,
    /// 前の週に答えていなかった判断待ち。
    #[serde(default)]
    pub decisions: Vec<FollowUpDecision>,
    /// 前の週に止まっていた Track。
    #[serde(default)]
    pub tracks: Vec<FollowUpTrack>,
    /// 前の週に記録した失敗（PR ごとに1つ）。
    #[serde(default)]
    pub incidents: Vec<FollowUpIncident>,
}

impl WeeklyFollowUp {
    /// 片付いた数と、残っている数。
    pub fn counts(&self) -> (usize, usize) {
        let settled = self.decisions.iter().filter(|d| d.state.settled()).count()
            + self.tracks.iter().filter(|t| t.state.settled()).count()
            + self.incidents.iter().filter(|i| i.state.settled()).count();
        let all = self.decisions.len() + self.tracks.len() + self.incidents.len();
        (settled, all - settled)
    }
}

/// 前の週に答えていなかった判断待ち1件の、今。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FollowUpDecision {
    pub id: AttentionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    /// 前の週の問い。
    pub title: String,
    pub state: FollowUpDecisionState,
}

/// 前の週の判断待ちの、今の状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FollowUpDecisionState {
    /// 答えた。
    Answered,
    /// 取り下げた（失効・期限で閉じたものも入れる）。
    Dismissed,
    /// まだ開いている。
    Open,
    /// 閉じたが、読める閉じた判断待ちの中に見つからない（古いもの）。この版が知らない状態も入る。
    #[serde(other)]
    Closed,
}

impl FollowUpDecisionState {
    /// 片付いたか（開いていない）。
    pub fn settled(self) -> bool {
        self != Self::Open
    }

    /// 画面に出す名前。
    pub fn label(self) -> &'static str {
        match self {
            Self::Answered => "答えた",
            Self::Dismissed => "取り下げ",
            Self::Open => "まだ開いている",
            Self::Closed => "閉じた",
        }
    }
}

/// 前の週に止まっていた Track 1つの、今。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FollowUpTrack {
    pub id: TrackId,
    pub project: ProjectId,
    /// 前の週の題。
    pub title: String,
    pub state: FollowUpTrackState,
    /// 今の列。しまった・消えた Track は省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<Column>,
}

/// 前の週に止まっていた Track の、今の状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FollowUpTrackState {
    /// Done に入った。
    Done,
    /// まだ止まっている（同じ列のまま動いていない）。
    Stalled,
    /// ほかの列へ動いたか、同じ列で動きがあった。
    Moved,
    /// しまったか、一覧にない。この版が知らない状態も入る。
    #[serde(other)]
    Gone,
}

impl FollowUpTrackState {
    /// 片付いたか（止まったままでない）。
    pub fn settled(self) -> bool {
        self != Self::Stalled
    }

    /// 画面に出す名前。
    pub fn label(self) -> &'static str {
        match self {
            Self::Done => "Done になった",
            Self::Stalled => "まだ止まっている",
            Self::Moved => "動いた",
            Self::Gone => "しまった",
        }
    }
}

/// 前の週に記録した失敗の PR 1つの、今。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FollowUpIncident {
    pub project: ProjectId,
    pub repo: RepoRef,
    pub pr: IssueNumber,
    /// 前の週の PR の題。
    pub title: String,
    pub state: FollowUpIncidentState,
}

/// 前の週に失敗した PR の、今の状態（作業の PR の記録から）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FollowUpIncidentState {
    /// merge された。
    Merged,
    /// merge されずに閉じた。
    Closed,
    /// まだ開いている。
    Open,
    /// 作業の PR の記録にない（状態が分からない）。この版が知らない状態も入る。
    #[serde(other)]
    Unknown,
}

impl FollowUpIncidentState {
    /// 片付いたか（merge されたか、閉じた）。
    pub fn settled(self) -> bool {
        matches!(self, Self::Merged | Self::Closed)
    }

    /// 画面に出す名前。
    pub fn label(self) -> &'static str {
        match self {
            Self::Merged => "入った",
            Self::Closed => "入れずに閉じた",
            Self::Open => "まだ",
            Self::Unknown => "分からない",
        }
    }
}

/// 判断待ち1件（閉じたものと、まだ開いているもの）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WeeklyDecision {
    pub id: AttentionId,
    /// 判断待ちの企画（作業か、セッションの紐づけから）。分からなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    /// 種類の名前（「判断」など）。
    pub kind_label: String,
    /// 問い。
    pub title: String,
    /// 答えの要約。開いているものは省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// 利用者の答えで閉じたのではないか。Deck が設定・期限・おやすみモードで答えたもの、失効させたもの、答えのないまま
    /// 閉じたもの。前の版は、設定と期限で答えたものだけに付ける。
    #[serde(default)]
    pub by_deck: bool,
    pub created_at: Timestamp,
    /// 閉じた時刻。開いているものは省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
}

/// Track 1つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WeeklyTrack {
    pub id: TrackId,
    pub project: ProjectId,
    pub title: String,
    pub column: Column,
    /// 最後に動いた時刻。
    pub updated_at: Timestamp,
}

/// 作業の PR の失敗の種類（#150 の記録の `kind`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WeeklyIncidentKind {
    /// CI が落ちた。
    CiFailed,
    /// 独立レビューが差し戻した。
    ReviewDeclined,
    /// マージキューで止まった。
    QueueFailed,
    /// merge 先と衝突した。
    MergeConflict,
    /// この版が知らない種類。
    #[serde(other)]
    Other,
}

impl WeeklyIncidentKind {
    /// 画面に出す名前。
    pub fn label(self) -> &'static str {
        match self {
            Self::CiFailed => "CI の失敗",
            Self::ReviewDeclined => "レビューの差し戻し",
            Self::QueueFailed => "キューで停止",
            Self::MergeConflict => "衝突",
            Self::Other => "そのほか",
        }
    }
}

/// 作業の PR の失敗1件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WeeklyIncident {
    pub at: Timestamp,
    pub kind: WeeklyIncidentKind,
    pub project: ProjectId,
    pub repo: RepoRef,
    pub pr: IssueNumber,
    pub title: String,
    /// レビュー・キューの理由（外から来た文）。長いものは切ってある。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// 落ちた検査の名前。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_checks: Vec<String>,
    /// PR の作業の Issue の番号。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<IssueNumber>,
}

/// Track 1つの、期間の中の時間の使い方（#254）。時間はすべて秒で、期間の外は数えない。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WeeklyTimeUse {
    pub track: TrackId,
    pub project: ProjectId,
    /// Track の題。しまった Track は今の一覧にないので省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// 着手待ち（Todo の列）にいた時間。
    pub todo_secs: i64,
    /// 作業中（In Progress の列）にいた時間。
    pub in_progress_secs: i64,
    /// Preview（利用者のレビュー・動作確認の待ち）の列にいた時間。
    pub preview_secs: i64,
    /// 止まり（種類が `blocked` の判断待ち）が開いていた時間。
    pub blocked_secs: i64,
    /// それ以外の判断待ちが開いていた時間（止まりと重ねない）。答えなくても作業が進む、計測の結果を採るかの
    /// 問いは入れない。
    pub waiting_secs: i64,
    /// 期間の中に開いた判断待ちの数（止まりも入れる）。
    pub attention_opened: u32,
}

/// Claude の使った量。今は稼働状況と同じ範囲（[`crate::ClaudeUsage::counted_since`] から）で数える。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WeeklyCost {
    /// 数えた範囲の始まり。振り返りの期間より短いことがある。
    pub counted_since: Timestamp,
    /// 合計と内訳。企画で絞ったときは、その企画のセッションの行だけを残し、合計もその行の和にする。
    pub usage: ClaudeUsageBreakdown,
}

/// 週ごとの振り返りのパス。
pub mod weekly_review_paths {
    /// サービスの router に書くひな形。問い合わせは [`super::WeeklyReviewQuery`]。
    pub const WEEKLY_REVIEW: &str = "/v2/weekly-review";
    /// 来週の材料を AI に選ばせる（POST、本文は [`super::WeeklyPicksRequest`]、答えは振り返り全体）。
    pub const WEEKLY_PICKS: &str = "/v2/weekly-review/picks";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_older_review_and_an_unknown_evidence_kind_still_read() {
        let review: WeeklyReview = serde_json::from_value(serde_json::json!({
            "since": "2026-12-07T00:00:00Z", "until": "2026-12-14T00:00:00Z",
            "decisions": [], "pending": [], "tracks_done": [], "tracks_stalled": [], "incidents": [],
        }))
        .unwrap();
        assert_eq!(review.picks, None);
        let evidence: WeeklyEvidence =
            serde_json::from_str(r#"{"kind":"later","id":"x"}"#).unwrap();
        assert_eq!(evidence, WeeklyEvidence::Other);
    }

    #[test]
    fn an_unknown_incident_kind_still_reads() {
        let kind: WeeklyIncidentKind = serde_json::from_str("\"later_kind\"").unwrap();
        assert_eq!(kind, WeeklyIncidentKind::Other);
        let kind: WeeklyIncidentKind = serde_json::from_str("\"review_declined\"").unwrap();
        assert_eq!(kind.label(), "レビューの差し戻し");
    }
}
