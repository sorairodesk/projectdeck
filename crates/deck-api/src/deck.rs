//! 二層 Deck（企画から作業へのカンバン）と、全体のスナップショット。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{
    AgentSession, AgentSettings, AttentionItem, Column, Detail, DotApproval, IdeaIssueSetting,
    IdeaTriage, LimitWaiting, MergeQueueEntry, PrReview, Priority, ProjectId, ProjectKind,
    ProjectTone, RepoRef, Rev, SessionId, SessionSaid, SessionSteps, Tag, Timestamp, TrackCard,
    Truncation, WorkBinding, WorkRef,
};

/// 企画（上の層のカード）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectSummary {
    pub id: ProjectId,
    pub name: String,
    /// 設定の列。企画の層は [`ProjectSummary::active`] で分けるので、画面はこの値で並べない。
    /// 古いアプリが読めなくならないように残している。
    pub column: Column,
    /// 企画の層の Active か非アクティブか。`POST /v2/projects/{project}/active` で切り替える。
    /// 既定は Active。
    pub active: bool,
    /// アイコンの版（画像の内容から作る16進の文字列）。アイコンがなければ持たない。
    /// 画像は `GET /v2/projects/{project}/icon?v=<版>` で取る。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<Priority>,
    /// 取得元（設定）の自由なタグ。企画の色には使わない。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<Tag>,
    /// 利用者が付けた種類のタグ。定義の順で、重複はない。
    /// `POST /v2/projects/{project}/kinds` で置き換える。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<ProjectKind>,
    /// [`ProjectSummary::kinds`] から決めた色。種類がなければ持たない。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tone: Option<ProjectTone>,
    /// 色相環の角度（0〜359 度、#172）。カードの左端の棒などの色と、一覧の並び（色相の順）に使う。
    /// 今は保存せず、サービスが企画の ID から決める（[`crate::derived_hue`]）。古いサービスは返さないので、
    /// 読む側は [`crate::project_hue`] を通す。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hue: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<RepoRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<Timestamp>,
}

/// アイコンとして受け付ける画像の大きさ（バイト）の上限。
pub const PROJECT_ICON_MAX_BYTES: usize = 512 * 1024;
/// アイコンの1辺の下限と上限（画素）。
pub const PROJECT_ICON_MIN_SIDE: u32 = 16;
pub const PROJECT_ICON_MAX_SIDE: u32 = 1024;

/// `POST /v2/projects/{project}/active` の本文。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetProjectActiveRequest {
    pub active: bool,
}

/// `GET /v2/projects/{project}/icon` の問い合わせ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectIconQuery {
    /// [`ProjectSummary::icon_version`]。今の版と同じなら、長く保存してよい応答を返す。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v: Option<String>,
}

#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PrState {
    Draft,
    Open,
    Merged,
    Closed,
}

/// PR の head の CI をまとめた結果。1つでも失敗していれば `failed`、次に実行中があれば `pending`。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CiState {
    Pending,
    Passed,
    Failed,
}

/// CI の結果を、[`CiState`] だけでは言えないわけ（[`PrRef::ci_note`]）。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CiNoteKind {
    /// 検査の結果を読めなかった。[`PrRef::ci`] は持たない。
    Unreadable,
    /// 時間切れになった検査がある。[`PrRef::ci`] は失敗。
    TimedOut,
}

/// 読めなかった、または時間切れになった CI の結果の注記。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CiNote {
    pub kind: CiNoteKind,
    /// 読めなかったわけ、または時間切れになった検査の名前。分からなければ持たない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// 作業に対応する PR。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PrRef {
    pub number: u32,
    pub url: String,
    pub state: PrState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    /// 開いている PR の CI。検査がないときと、閉じた PR では持たない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci: Option<CiState>,
    /// CI が読めなかった、または時間切れのときだけ持つ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci_note: Option<CiNote>,
    /// PR を出した人と head のブランチ。マージキューや Track のつなぎが、Deck の作業セッションの
    /// ブランチから出た PR かを確かめるのに使う。取得元が読めなかったとき（前の版の記録も）は持たない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<PrOrigin>,
}

/// PR の出どころ（[`PrRef::origin`]）。公開のリポジトリでは誰でも fork から PR を出せるので、
/// 自動の流れ（Track のつなぎ・レビュー・キュー）に入れてよいかをこれで分ける。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PrOrigin {
    /// PR を出した GitHub のアカウント（login）。アカウントが消えていれば空。
    pub author: String,
    /// head のブランチの名前。
    pub head_branch: String,
    /// head のブランチがこのリポジトリの外（fork、または消えた fork）にある。
    pub cross_repository: bool,
}

/// 作業（下の層のカード）。判断待ちの有無はここに持たず、[`StateSnapshot::attention`] から出す。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkSummary {
    pub work: WorkRef,
    pub title: String,
    pub column: Column,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<Priority>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<Tag>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr: Option<PrRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<Timestamp>,
    /// Issue を書いたのが Deck の GitHub の名義（その owner を読むアカウント）でないとき、書いた
    /// アカウント（login）。Deck はこの作業から Track を自動では作らず、利用者が取り込む（#319）。
    /// 名義か書いた人が読めなければ持たない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outside_author: Option<String>,
    /// Idea の精査と利用者の保留の写し（#163）。正本は Issue のコメントで、Deck の名義が書いた目印つきの
    /// コメントだけを読む。どちらもなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub triage: Option<IdeaTriage>,
}

/// 取得元。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    #[serde(rename = "github")]
    GitHub,
    ClaudeCode,
    /// GitHub Projects の Status の取得と、列の書き込み。
    #[serde(rename = "github_projects")]
    GitHubProjects,
}

#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FetchState {
    /// まだ一度も取得していない。
    NotFetched,
    Fetching,
    Ok,
    /// 最後の取得に失敗した。前回の値と `last_success_at` を残して出す。
    Failed,
}

/// 取得元ごとの状態。取得中や失敗しても前回の表示を残し、最終取得時刻を出すために使う。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SourceStatus {
    pub source: SourceKind,
    pub state: FetchState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_success_at: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// GitHub Projects への書き込みを止めている間の、送っていない変更の件数。止めていなければ、
    /// この欄はない。取得の失敗（`state`）とは別に扱う。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held_writes: Option<u32>,
}

/// 全体のスナップショット（`GET /v2/state`）。
///
/// HTTP では `ETag: "<rev>"` を付け、`If-None-Match` が同じなら本文なしの 304 を返す。
/// 続きの変化は `GET /v2/events?since=<rev>` で受ける。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StateSnapshot {
    pub rev: Rev,
    pub generated_at: Timestamp,
    pub projects: Vec<ProjectSummary>,
    pub works: Vec<WorkSummary>,
    pub sessions: Vec<AgentSession>,
    pub bindings: Vec<WorkBinding>,
    /// 開いている判断待ち。
    pub attention: Vec<AttentionItem>,
    pub sources: Vec<SourceStatus>,
    /// 企画とセッションに保存した、モデルと推論の強さの設定。設定がない先は入らない。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agent_settings: Vec<AgentSettings>,
    /// dot の書き込みを「手動」にした企画の設定。すべて「自動」の企画は入らない。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dot_approvals: Vec<DotApproval>,
    /// 看板のカード。Track が1つもなければ省く。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tracks: Vec<TrackCard>,
    /// Idea を Issue にするときの設定が「自動」の企画。ない企画は「手動」。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub idea_issue_settings: Vec<IdeaIssueSetting>,
    /// マージキュー。続いている件のすべてと、終わった件の新しいもの（[`MERGE_QUEUE_RECENT`] 件まで）。
    /// 1件もなければ省く。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub merge_queue: Vec<MergeQueueEntry>,
    /// マージキューの前のレビューと判断。PR ごとに一番新しい件のうち、続いている件と差し戻した件の
    /// すべてと、開いている PR の件のすべてと、merge・close 済みの PR の終わった件の企画ごとに新しいもの
    /// （[`crate::PR_REVIEW_RECENT`] 件まで）。1件もなければ省く。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pr_reviews: Vec<PrReview>,
    /// セッションごとの、人に向けた最新の発言（bot の返答と節目の知らせ、[`crate::said_seqs`] の決まり）。
    /// 画面はこれと端末に覚えた既読の位置を比べて、未読の印を出す。Deck が持つセッションのうち、
    /// 数える発言が1つでもあるものだけを入れる（観測しているだけのセッションは入れない）。
    /// 出来事では届かないので、[`crate::DeckEvent::SessionUpdated`] などで全体を取り直したときに変わる。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub said: Vec<SessionSaid>,
    /// セッションごとの、エージェントが書いた手順の一覧（#1226）。一覧を書いた、Deck が持つセッションの
    /// うち、動いているものと最近動いたものだけを入れる。出来事では届かないので、`said` と同じく全体を
    /// 取り直したときに変わる。Swift の型には書き出さない（アプリはまだ使わない）。
    #[typeshare(skip)]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<SessionSteps>,
    /// 利用枠が切れて止まり、枠が戻るのを待っている会話（#1223）。Swift の型には書き出さない。
    #[typeshare(skip)]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub limit_waits: Vec<LimitWaiting>,
    /// Codex を使えるかと、まだ残っているかもしれない Codex（#90）。設定も残りもなければ省く。出来事では届かないので、
    /// `said` と同じく全体を取り直したときに変わる。Swift の型には書き出さない（アプリはまだ使わない）。
    #[typeshare(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex: Option<CodexView>,
    /// 設定のファイルから消したか、ほかの企画に替わったので、作業を始めない企画（#2220）。画面から外した企画は
    /// [`ProjectSummary::active`] で分かるので入れない。出来事では届かないので、`said` と同じく全体を取り直したときに
    /// 変わる。Swift の型には書き出さない（アプリはまだ使わない）。
    #[typeshare(skip)]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub idle_projects: Vec<IdleProject>,
}

/// 記録は残っているが、今は使っていない企画。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdleProject {
    pub project: ProjectId,
    /// 使っていないわけと、戻し方（画面に出せる文）。
    pub reason: String,
    /// 企画を足す画面で足し直せるか。ほかの企画に替わったのなら、足せないので `false`。
    pub can_add_again: bool,
}

/// 設定で Codex を入れたか、前の Codex が残っているかもしれない Deck だけが返す。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodexView {
    /// この Deck で Codex を使えないわけ（画面に出せる文）。なければ使える。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
    /// Codex で始められる企画。使えない間は空。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<ProjectId>,
    /// まだ終わったと確かめられない Codex の会話。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guards: Vec<CodexGuard>,
    /// 続きか発言が待っているのに、その作業フォルダを使うので起こせない Claude の会話。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<SessionId>,
}

/// まだ終わったと確かめられない Codex。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodexGuard {
    pub session: SessionId,
    /// 今の起動の、終わらせている途中（少し待てば消える）。偽なら前の起動の残り（PC を再起動すると確かめられる）。
    pub ending: bool,
}

/// [`StateSnapshot::merge_queue`] に入れる、終わった件の数。
pub const MERGE_QUEUE_RECENT: usize = 20;

/// PR の中で変わったファイル。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PrFile {
    pub path: String,
    pub additions: u32,
    pub deletions: u32,
    /// 差分（unified diff）。`detail=summary` では送らない。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncation: Option<Truncation>,
}

/// PR の本文と変わったファイル。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PrDetail {
    pub pr: PrRef,
    pub title: String,
    pub body_markdown: String,
    pub files: Vec<PrFile>,
}

/// 作業の詳細（`GET /v2/projects/{project}/works/{owner}/{repo}/{issue}`）。Issue と PR を読む画面に使う。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkDetail {
    pub summary: WorkSummary,
    pub body_markdown: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr: Option<PrDetail>,
    /// GitHub から取った時刻。
    pub fetched_at: Timestamp,
}

/// `GET /v2/projects/{project}/works/{owner}/{repo}/{issue}` の問い合わせ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkDetailQuery {
    #[serde(default)]
    pub detail: Detail,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 使えて、何も残っていなければ、空の形になる。知らない欄は読み飛ばす。
    #[test]
    fn codex_view_json_shape() {
        let shape = |view: &CodexView| serde_json::to_value(view).unwrap();
        assert_eq!(shape(&CodexView::default()), serde_json::json!({}));
        let view = CodexView {
            refused: Some("まだ使えない".into()),
            projects: vec![ProjectId("p".into())],
            guards: vec![CodexGuard {
                session: SessionId("c".into()),
                ending: true,
            }],
            held: vec![SessionId("s".into())],
        };
        let mut json = serde_json::json!({
            "refused": "まだ使えない",
            "projects": ["p"],
            "guards": [{ "session": "c", "ending": true }],
            "held": ["s"],
        });
        assert_eq!(shape(&view), json);
        json["later"] = 1.into();
        assert_eq!(serde_json::from_value::<CodexView>(json).unwrap(), view);
    }
}
