//! Track（Issue・PR・書類・会話をまとめた単位）と、看板に出すカード。
//!
//! 1枚のカードが1つの Track を表す。階層で見るときは「企画 / Track / 書類」になる。
//! Track と列の元のデータは deck-store に置き、GitHub Projects はその写しにする。
//!
//! 保存するのは [`Track`] だけで、カード（[`TrackCard`]）の `track` 以外の欄は、deck-service が応答を作る
//! ときに Track・PR・セッション・判断待ちから計算する。計算した値は保存しないので、セッションの状態が
//! 変わっても `TrackUpdated` は出ない。画面（deck-web、deck-ui、Swift のアプリ）はこれらの値を描くだけにし、
//! 自分で決め直さない。
//!
//! 計算した欄だけを配る出来事はない。計算した欄を出す画面は、元になる出来事（`TrackUpdated`、
//! `WorkUpdated`、`SessionUpdated`、`BindingAdded`、`BindingRemoved`、`AttentionOpened`、
//! `AttentionResolved`）を受けたら `GET /v2/state` を取り直す。

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{
    CardIdea, CardRun, Column, CoordinatorId, Freshness, IdempotencyKey, IssueNumber, PrRef,
    Priority, ProjectId, RepoRef, SessionId, SessionState, Tag, Timestamp, TrackId, WorkRef,
};

/// 会話の場所（チャンネル）。企画と Track から決まるので、表に保存しない。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum ChannelRef {
    Project(ProjectId),
    Track(TrackId),
}
crate::adjacent::adjacent_deserialize!(ChannelRef, content = "data", {
    "project" => Project(ProjectId),
    "track" => Track(TrackId),
});

/// GitHub の Issue か PR 1つ。Issue と PR は同じリポジトリの中で同じ番号の空間を使うので、
/// （リポジトリ、番号）で1つに決まる。
///
/// GitHub は owner とリポジトリの名前の大文字・小文字を区別しないので、作るときに小文字にそろえる
/// （[`GitHubItem::new`]、JSON から読むときも同じ）。そろえないと、同じ Issue が別の項目として
/// Track の重なりの検査をすり抜ける。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, JsonSchema)]
pub struct GitHubItem {
    repo: RepoRef,
    number: IssueNumber,
}

/// 読んだあと [`GitHubItem::new`] で小文字にそろえる。
impl<'de> Deserialize<'de> for GitHubItem {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            repo: RepoRef,
            number: IssueNumber,
        }
        let fields = Fields::deserialize(deserializer)?;
        Ok(Self::new(fields.repo, fields.number))
    }
}

impl GitHubItem {
    pub fn new(repo: RepoRef, number: IssueNumber) -> Self {
        Self {
            repo: RepoRef {
                owner: repo.owner.to_lowercase(),
                name: repo.name.to_lowercase(),
            },
            number,
        }
    }

    pub fn repo(&self) -> &RepoRef {
        &self.repo
    }

    pub fn number(&self) -> IssueNumber {
        self.number
    }
}

/// `owner/name#番号`。
impl fmt::Display for GitHubItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}/{}#{}",
            self.repo.owner, self.repo.name, self.number.0
        )
    }
}

/// 企画の書類（Markdown）1つ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct DocItem {
    /// 企画の書類の置き場所から見た相対パス（`/` 区切り）。
    pub path: String,
}

/// Track に入れるもの。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum TrackItem {
    Issue(GitHubItem),
    Pr(GitHubItem),
    Doc(DocItem),
}
crate::adjacent::adjacent_deserialize!(TrackItem, content = "data", {
    "issue" => Issue(GitHubItem),
    "pr" => Pr(GitHubItem),
    "doc" => Doc(DocItem),
});

impl TrackItem {
    /// Issue か PR なら、その（リポジトリ、番号）。1つの Issue・PR は高々1つの Track に入る。
    pub fn github(&self) -> Option<&GitHubItem> {
        match self {
            TrackItem::Issue(item) | TrackItem::Pr(item) => Some(item),
            TrackItem::Doc(_) => None,
        }
    }
}

/// つないだ経緯。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LinkOrigin {
    /// サービスが自動でつないだ（Issue から作った Track、Issue を閉じる PR など）。
    Auto,
    /// 利用者か dot が手でつないだ。
    Manual,
}

/// Track につないだもの1つ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct TrackLink {
    pub item: TrackItem,
    pub origin: LinkOrigin,
}

/// Track。保存するのはこの値だけで、カードの残りの欄はサービスが読むときに計算する。
///
/// 消さずに、しまう（`archived_at`）。しまった Track は一覧（`StateSnapshot::tracks`）から外れ、
/// つないでいた Issue・PR はほかの Track に入れてよくなる。行と出来事の記録は残る。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Track {
    pub id: TrackId,
    pub project: ProjectId,
    pub title: String,
    pub column: Column,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<Priority>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<Tag>,
    /// つないだ順。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<TrackLink>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    /// しまった時刻。しまっていなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<Timestamp>,
    /// 前の Track（この Track より先に終わらせるもの）。指定した順。
    /// 前の Track が終わる（PR が merge される）まで、この Track は待つ（[`TrackCard`] の `display`）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<TrackId>,
    /// 前の Track がすべて終わったら、作業のセッションを自動で始める設定。始めないなら省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_start: Option<AutoStart>,
    /// 作業で触る区画（企画のリポジトリの区画の表にある名前）。決めていなければ省く。
    /// 同じ企画で同じ区画を持つ Track は、同時に1つだけ作業する（区画のロック、[`LaneLock`]）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lanes: Vec<String>,
    /// この Track の作業セッションに使うモデル（`claude --model`、[`crate::AgentDefaults::models`] の
    /// どれか）。省けば継承（企画の設定、役割の既定の順）。作業を始める要求に書いたモデルが先。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// Track の区画のロックの状態（[`TrackCard::lane_lock`]）。保存せず、deck-service が読むときに計算する。
///
/// 作業を始めた Track は、Done の列に入るかしまうまで（PR の merge・close では外れない）、自分の
/// 区画（[`Track::lanes`]）を持つ。区画はどれも同時に1つの Track だけが持てる（共有の区画
/// `api`・`store.schema`・`docs`・`ci` も同じ）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct LaneLock {
    /// この Track が今持っている区画。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<String>,
    /// ほかの Track が持っていて、空くのを待っている区画。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting: Vec<LaneHolder>,
}

/// 区画と、それを持っている Track。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LaneHolder {
    pub lane: String,
    pub track: TrackId,
    pub title: String,
}

/// 前の Track がすべて終わったら、作業のセッションを自動で始める設定（[`Track::auto_start`]）。
///
/// 始めるのは1回だけで、結果を `started` に残す。もう一度始めるときは、依存を設定し直す
/// （`POST /v2/tracks/{track}/after`）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AutoStart {
    /// セッションに最初に送る指示。省くとサービスの既定の文（Issue を実装する）にする。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// 始めた結果。まだ始めていなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started: Option<AutoStarted>,
}

/// 自動で始めた結果。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AutoStarted {
    /// 始めようとした時刻。
    pub at: Timestamp,
    /// 始めたセッション。すでに動いているセッションがあって始めなかったときは、そのセッション。
    /// 始められなかったときは省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
    /// 始められなかった理由。始めたときは省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `POST /v2/tracks/{track}/after` の本文。前の Track と自動で始める設定を、まとめて置き換える。
/// 自動で始めた結果は消え、条件がそろえばもう一度始める。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetTrackAfterRequest {
    /// 前の Track。空にすると依存を外す。自分自身、しまった Track、輪になる指定は `invalid`。
    #[serde(default)]
    pub after: Vec<TrackId>,
    /// 前の Track がすべて終わったら、作業のセッションを自動で始めるか。
    #[serde(default)]
    pub auto_start: bool,
    /// 自動で始めるセッションに送る指示。省くか空ならサービスの既定の文。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    pub idempotency_key: IdempotencyKey,
}

/// `POST /v2/tracks` の本文。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CreateTrackRequest {
    pub project: ProjectId,
    pub title: String,
    pub column: Column,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<Priority>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<Tag>,
    /// 手で付けたもの（[`LinkOrigin::Manual`]）になる。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<TrackItem>,
    /// 作業セッションに使うモデル（[`Track::model`]）。省けば継承。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub idempotency_key: IdempotencyKey,
}

/// `POST /v2/tracks/{track}` の本文。ある欄だけを変える。省いた欄は今の値のままにするので、
/// 古い画面が題名を直しても、ほかで動かした列は戻らない。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UpdateTrackRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<Column>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<Priority>,
    /// 優先度を外す。`priority` と一緒には指定できない。
    #[serde(default)]
    pub clear_priority: bool,
    /// あれば、タグ全体を置き換える。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<Tag>>,
    /// 作業セッションに使うモデル（[`Track::model`]）を変える。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// モデルを外して継承に戻す。`model` と一緒には指定できない。
    #[serde(default)]
    pub clear_model: bool,
    pub idempotency_key: IdempotencyKey,
}

/// `POST /v2/tracks/{track}/links` と `.../links/remove` の本文。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackLinkRequest {
    pub item: TrackItem,
    pub idempotency_key: IdempotencyKey,
}

/// 画面にそのまま出すタグ。列と同じ意味の `kanban:` と、チップで出す `priority:` は除く。
pub fn visible_tags(tags: &[Tag]) -> impl Iterator<Item = &str> {
    tags.iter()
        .map(|tag| tag.0.as_str())
        .filter(|t| !t.starts_with("kanban:") && !t.starts_with("priority:"))
}

/// 看板のカード（`StateSnapshot::tracks`）。保存せず、deck-service が応答を作るときに計算する。
/// 画面はこの値を描くだけにする。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackCard {
    pub track: Track,
    /// 紐づいたセッションの状態から選んだ1つ（[`TrackCard::pick_activity`]）。セッションがなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity: Option<SessionState>,
    /// `activity` の元にした観測の新しさ。応答を作った時刻（`generated_at`）で判定した値で、
    /// 古い応答を出すときは [`Freshness::for_display`] で下げる。
    pub freshness: Freshness,
    /// `freshness` の元にした、いちばん新しい観測の時刻。観測がなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<Timestamp>,
    /// `activity` の元にしたセッションが最後に動いた（状態・発言・使用量などが変わった）時刻。
    /// 観測の時刻と新しさだけが変わった再観測、名前やモデルなど人が変える設定の変更、サービスの
    /// 再起動で観測が途切れたことは動きに数えない。`observed_at` が新しいのにこの時刻が
    /// 古ければ「観測できているが動きがない」、`freshness` が `fresh` でなければ「観測できていない」と
    /// 分けて出す。セッションがないか、この欄を返す前のサービスでは省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved_at: Option<Timestamp>,
    /// 最後に Done の列に入った時刻。Done でない Track、時刻が分からない Track、この欄を返す前の
    /// サービスでは省く。[`Track::updated_at`] は列の移動のほかでも進むので、代わりにしない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_at: Option<Timestamp>,
    /// 作業セッションが「作業中」になり、そのまま続き始めた時刻（[`crate::SlowRun`] の数え方）。
    /// 作業中で観測が新しいセッションがないときと、この欄を返す前のサービスでは省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_since: Option<Timestamp>,
    /// この実行が「遅い」になる時刻（`running_since` に企画のしきい値を足したもの）。画面は今の時刻と
    /// 比べるだけにする。`running_since` がないとき、警告しない企画、この欄を返す前のサービスでは省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slow_at: Option<Timestamp>,
    /// Track の Issue・PR・セッションに開いている判断待ちの数。0 より大きければ判断待ちとして出す。
    pub open_attention: u32,
    /// つないだ PR のうち、開いているものか、いちばん新しいもの。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr: Option<PrRef>,
    /// 列の中の並び。画面はこの文字列の昇順（バイト順）に並べるだけにする。
    pub sort_key: String,
    /// カードに描く値（タグ、Issue と PR の行き先、Agent の表示）。
    #[serde(default)]
    pub display: CardDisplay,
    /// 区画のロックの状態。区画を持っておらず、待ってもいなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane_lock: Option<LaneLock>,
    /// Track の作業セッションの履歴（#44）。Track かつないだ Issue に紐づいたセッションのうち、
    /// 会話用と dot を除いたもの（役割の分からない Deck の外のセッションは含める）。今のセッションも
    /// 終わったセッションも、作業を始めた時刻（[`CardSession::started_at`]）の新しい順に並べ、時刻が
    /// 読めないものは後ろに置く。`state` は応答を作った時点の値。なければ省く。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<CardSession>,
}

/// カードに出す、Track の作業セッション1つ（[`TrackCard::sessions`]）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardSession {
    pub session: SessionId,
    /// セッションの名前。なければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub state: SessionState,
    /// 作業を始めた時刻。このセッションを Track かその Issue に紐づけた出来事のうち最初の時刻
    /// （紐づけを外して足し直したときは、足し直した時刻）。読めなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Timestamp>,
}

/// カードのバッジの色の種類。実際の色は各画面が持つ。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CardTone {
    /// 観測がないか古い。
    #[default]
    Unknown,
    Idle,
    Working,
    /// 人の操作を待っている。
    Waiting,
    Done,
    Failed,
}

/// 文言と色を持つバッジ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct CardBadge {
    pub label: String,
    pub tone: CardTone,
}

/// カードから Issue を開く先。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardIssue {
    pub number: IssueNumber,
    /// 取得した作業にある Issue なら、その作業。画面の中の作業の画面を開く。
    /// なければ `url`（GitHub のページ）を開く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work: Option<WorkRef>,
    pub url: String,
}

/// カードから PR を開く先（GitHub のページ）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardPr {
    /// PR の状態と番号（`Draft #12` など）。
    pub label: String,
    pub url: String,
    /// CI の結果。検査がないとき、閉じた PR、状態を知らない PR では省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ci: Option<CardBadge>,
}

/// カードに描く値。deck-service が計算し、画面は描くだけにする。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardDisplay {
    /// 出すタグ（3つまで）。`kanban:`、`priority:`、列と同じ意味のタグは除いてある。
    pub tags: Vec<String>,
    /// つないだ最初の Issue。Issue のない Track では省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue: Option<CardIssue>,
    /// つないだ Issue すべて（つないだ順。最初の1つは `issue` と同じ）（#44）。Issue のない Track と、
    /// この欄を返す前のサービスでは省く。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<CardIssue>,
    /// つないだ PR。なければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr: Option<CardPr>,
    /// Agent のバッジ。`tone` はカード全体の色にも使い、判断待ちがあれば待ちの色にする。
    /// [`TrackCard::freshness`] が表示の時点で `fresh` のときに出す。
    pub agent: CardBadge,
    /// 観測が古くなったときの Agent のバッジ。
    pub stale_agent: CardBadge,
    /// つないだ PR がマージキューで処理中なら、その状態（`キュー 2番目`、`本番に投入中` など）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<CardBadge>,
    /// マージキューに入れられる PR（開いていて Draft でなく、キューを設定したリポジトリのもので、
    /// まだキューにない）。画面はこれがあるときだけ「キューに入れる」を出す。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enqueue: Option<GitHubItem>,
    /// 前の Track と後の Track。どちらもなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order: Option<CardOrder>,
    /// 区画の見込み（#309）。つないだ Issue の `area:<区画>` ラベルから読んだ区画の名前。見込みは
    /// ロックに使わない（ロックは作業を始めるときに確定した [`Track::lanes`] だけ）。なければ省く。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub planned_lanes: Vec<String>,
    /// 区画が重なる、採用した（Todo・作業中・Preview の）ほかの Track。区画は確定したもの
    /// （[`Track::lanes`]）を、なければ見込みを比べる。空なら、採用しても並列に走れる見込み。
    /// Done の Track と、区画が確定も見込みもない Track では省く。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lane_overlaps: Vec<CardLaneOverlap>,
    /// 提案したエージェントの名前（#289）。つないだ Issue に `AIagent: <名前>` のラベルがあり、その名前が
    /// 提案を立てるエージェント（今は Muse だけ）のときに入る。利用者と bot のメモ（Idea の画面）と、
    /// エージェントの提案を看板の候補で見分けるために出す。なければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed_by: Option<String>,
    /// Idea の精査と保留（#163）。Idea の列の Track で、精査か続いている保留があるときに入る。サービスが
    /// 表示の時点で決めたもので、画面は描くだけにする。なければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idea: Option<CardIdea>,
    /// 実行の費用と使ったモデル（#2832）。まだ実行がない Track と、この欄を返す前のサービスでは省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<CardRun>,
}

/// 区画が重なる Track 1つ（[`CardDisplay::lane_overlaps`]）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardLaneOverlap {
    pub track: TrackId,
    pub title: String,
    /// 重なる区画の名前。
    pub lanes: Vec<String>,
}

/// カードに描く、Track の前後のつながり。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardOrder {
    /// 前の Track（[`Track::after`] の順）。しまった Track と見つからない Track は除く。
    pub after: Vec<CardOrderTrack>,
    /// この Track を前に置いた、後の Track。
    pub next: Vec<CardOrderTrack>,
    /// 前の Track を待っているか、自動で始めたかのバッジ。前の Track がなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub badge: Option<CardBadge>,
}

/// 前後につながった Track 1つ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardOrderTrack {
    pub track: TrackId,
    pub title: String,
    /// 終わったか（Done の列にある、または PR が merge された）。前の Track のうち、同じ区画を持つものは区画を手放したとき、利用者が Done から戻したものはまた Done に入ったとき。
    pub done: bool,
}

/// サービスがまだ計算していないカードの値。
impl Default for CardDisplay {
    fn default() -> Self {
        let agent = CardBadge {
            label: "Agent 未着手".into(),
            tone: CardTone::Unknown,
        };
        Self {
            tags: Vec::new(),
            issue: None,
            issues: Vec::new(),
            pr: None,
            stale_agent: agent.clone(),
            agent,
            queue: None,
            enqueue: None,
            order: None,
            planned_lanes: Vec::new(),
            lane_overlaps: Vec::new(),
            proposed_by: None,
            idea: None,
            run: None,
        }
    }
}

impl TrackCard {
    /// 計算した欄を空にしたカード。サービスがまだ計算していない Track（`TrackUpdated` で初めて
    /// 届いたもの）を画面に出すときに使う。計算した欄は次の `StateSnapshot` で埋まる。
    pub fn unobserved(track: Track) -> Self {
        Self {
            track,
            activity: None,
            freshness: Freshness::Unobserved,
            observed_at: None,
            moved_at: None,
            done_at: None,
            running_since: None,
            slow_at: None,
            open_attention: 0,
            pr: None,
            sort_key: String::new(),
            display: CardDisplay::default(),
            lane_lock: None,
            sessions: Vec::new(),
        }
    }

    /// 今出す Agent のバッジ。応答が古くなっていれば [`CardDisplay::stale_agent`]。
    pub fn agent_badge(&self, generated_at: Timestamp, now: Timestamp) -> &CardBadge {
        if self.freshness.for_display(generated_at, now).is_fresh() {
            &self.display.agent
        } else {
            &self.display.stale_agent
        }
    }

    /// `DeckEvent::TrackUpdated` を看板のカードの一覧に当てる。
    /// しまった Track はカードを外す。あるカードは Track だけを差し替え、計算した欄は次の取得まで残す。
    /// ないカードは計算していないカードとして足す。
    pub fn apply_update(cards: &mut Vec<TrackCard>, track: Track) {
        if track.archived_at.is_some() {
            cards.retain(|card| card.track.id != track.id);
            return;
        }
        match cards.iter_mut().find(|card| card.track.id == track.id) {
            Some(card) => card.track = track,
            None => cards.push(Self::unobserved(track)),
        }
    }

    /// 紐づいたセッションの状態から、カードに出す1つを選ぶ。人の操作を待つものを先にする。
    pub fn pick_activity(states: impl IntoIterator<Item = SessionState>) -> Option<SessionState> {
        states.into_iter().min_by_key(|state| match state {
            SessionState::WaitingPermission => 0,
            SessionState::WaitingInput => 1,
            SessionState::Working => 2,
            SessionState::Queued => 3,
            SessionState::Failed => 4,
            SessionState::Interrupted => 5,
            SessionState::Idle => 6,
            SessionState::Done => 7,
            SessionState::Unknown => 8,
        })
    }
}

/// Track の出所を返す口（`GET /v2/track-provenance?track=…`、#319）。[`crate::Route`] には入れない。
pub const TRACK_PROVENANCE_PATH: &str = "/v2/track-provenance";

/// Track を作った・採用したのがだれか（#319）。あとから見るための記録で、マージキューの判定には
/// 使わない（採用は利用者だけの操作なので、判定は列で足りる）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum TrackActor {
    /// 利用者（画面・HTTP の操作）。
    User,
    /// 統括の bot（dot）。
    Dot(CoordinatorId),
    /// Duet（Deck の MCP）。
    Duet,
    /// MCP 窓口のエージェント（トークンの名前）。
    Gateway(String),
    /// GitHub の Issue から取り込んだ Track。作った人を残す前の版で作った Track もこれにする。
    Imported,
}
crate::adjacent::adjacent_deserialize!(TrackActor, content = "data", {
    "user" => User,
    "dot" => Dot(CoordinatorId),
    "duet" => Duet,
    "gateway" => Gateway(String),
    "imported" => Imported,
});

/// Track を採用した（Idea から Todo・作業中・Preview へ上げた）記録1つ（#319）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackAdoption {
    pub at: Timestamp,
    pub by: TrackActor,
    /// 利用者の承認の文（窓口の `adopt_track` で上げたとき、どこで・いつ指示したか）。利用者が自分で
    /// 上げたときは省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<String>,
}

/// Track の出所（#319）：作った人と、採用の記録。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackProvenance {
    pub track: TrackId,
    pub created_by: TrackActor,
    /// 作った人を記録した時刻。取り込んだ Track と、記録を残す前の版の Track は省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<Timestamp>,
    /// 古い順。採用していなければ空（省く）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub adoptions: Vec<TrackAdoption>,
}

/// [`TRACK_PROVENANCE_PATH`] の問い合わせ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackProvenanceQuery {
    pub track: TrackId,
}

/// PR の番号から、つながる Track の出所を引く口（`GET /v2/pr-provenance?repo=<owner/name>&number=<番号>`、
/// #225）。[`crate::Route`] には入れない。
pub const PR_PROVENANCE_PATH: &str = "/v2/pr-provenance";

/// [`PR_PROVENANCE_PATH`] の問い合わせ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PrProvenanceQuery {
    /// `owner/name`。大文字と小文字は区別しない。
    pub repo: String,
    /// PR の番号。
    pub number: u32,
}

/// Track の作業セッション1つの、起動の記録（#225）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionProvenance {
    pub session: SessionId,
    /// Track かつないだ Issue に紐づいた時刻（[`CardSession::started_at`]）。読めなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Timestamp>,
    /// 実行役が最後に使ったモデル（`AgentSession::model`）。起動の記録の `model` は `opus` のような別名の
    /// ことがあるので、解いた名前をここで見る。途中で変わったときも最後の1つだけ。分からなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_model: Option<String>,
    /// 起動の古い順で、設定が変わったときだけ増える。空なら記録なし（記録を残す前の版で起動した、Deck が
    /// 起動していない）で、省かずに空の配列で出す。
    pub launches: Vec<crate::LaunchStamp>,
}

/// [`TRACK_PROVENANCE_PATH`] の応答：[`TrackProvenance`] の欄に、作業セッションの起動の記録を足したもの
/// （#225）。`sessions` を知らない読み手は [`TrackProvenance`] のまま読める。
///
/// 応答の文字列から直接読む。`flatten` の中では [`TrackActor`] の `data` が `kind` より先に来る並びを
/// 読めないので、`serde_json::Value`（キーが名前順になる）を通さない。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrackProvenanceDetail {
    #[serde(flatten)]
    pub provenance: TrackProvenance,
    /// 看板のカードに出るのと同じ作業セッション（[`TrackCard::sessions`]。会話用と統括 bot は入らない）。
    /// 始めた時刻の古い順で、時刻が読めないものは後ろ。なければ空（省く）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<SessionProvenance>,
}

/// [`PR_PROVENANCE_PATH`] の応答（#225）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PrProvenance {
    pub pr: GitHubItem,
    /// PR をつないだ Track と、PR が今対応している Issue をつないだ Track（最初に作った順）。1つの PR が
    /// 2つの Issue を閉じるときなどは2つ以上になる。しまった Track は入らない。1つもなければ空。
    pub tracks: Vec<TrackProvenanceDetail>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_prefers_states_waiting_for_the_user() {
        let pick = |states: &[SessionState]| TrackCard::pick_activity(states.iter().copied());
        assert_eq!(pick(&[]), None);
        assert_eq!(
            pick(&[
                SessionState::Idle,
                SessionState::Working,
                SessionState::WaitingInput
            ]),
            Some(SessionState::WaitingInput)
        );
        assert_eq!(
            pick(&[SessionState::Done, SessionState::Failed]),
            Some(SessionState::Failed)
        );
    }

    /// 起動の記録を足した応答は、作った人のどの種類でも書いて読み戻せ、前の型のままでも読める（#225）。
    #[test]
    fn provenance_detail_round_trips_and_reads_as_the_older_type() {
        let at = |secs| Timestamp::from_unix_secs(secs).unwrap();
        for by in [
            TrackActor::User,
            TrackActor::Dot(CoordinatorId("main".into())),
            TrackActor::Duet,
            TrackActor::Gateway("duet".into()),
            TrackActor::Imported,
        ] {
            let detail = TrackProvenanceDetail {
                provenance: TrackProvenance {
                    track: TrackId("t".into()),
                    created_by: by.clone(),
                    created_at: Some(at(1)),
                    adoptions: vec![TrackAdoption {
                        at: at(2),
                        by,
                        approval: None,
                    }],
                },
                sessions: vec![SessionProvenance {
                    session: SessionId("s".into()),
                    started_at: None,
                    last_model: None,
                    launches: vec![],
                }],
            };
            let text = serde_json::to_string(&detail).unwrap();
            assert_eq!(
                serde_json::from_str::<TrackProvenanceDetail>(&text).unwrap(),
                detail
            );
            assert_eq!(
                serde_json::from_str::<TrackProvenance>(&text).unwrap(),
                detail.provenance
            );
        }
    }

    #[test]
    fn track_item_uses_adjacent_tags() {
        let item = TrackItem::Pr(GitHubItem::new(
            RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
            IssueNumber(7),
        ));
        let json = serde_json::to_value(&item).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"kind": "pr", "data": {"repo": {"owner": "o", "name": "r"}, "number": 7}})
        );
    }

    #[test]
    fn github_item_lowercases_owner_and_repo() {
        let made = GitHubItem::new(
            RepoRef {
                owner: "Example".into(),
                name: "Sample-App".into(),
            },
            IssueNumber(127),
        );
        let read: GitHubItem = serde_json::from_value(serde_json::json!(
            {"repo": {"owner": "EXAMPLE", "name": "sample-app"}, "number": 127}
        ))
        .unwrap();
        assert_eq!(made, read);
        assert_eq!(made.to_string(), "example/sample-app#127");
    }

    #[test]
    fn track_update_keeps_computed_fields_and_drops_archived() {
        let at = Timestamp::from_unix_secs(1_796_117_400).unwrap();
        let track = |id: &str, title: &str| Track {
            id: TrackId(id.into()),
            project: ProjectId("p".into()),
            title: title.into(),
            column: Column::Todo,
            priority: None,
            tags: vec![],
            links: vec![],
            created_at: at,
            updated_at: at,
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: vec![],
            model: None,
        };
        let mut cards = vec![TrackCard {
            open_attention: 2,
            freshness: Freshness::Fresh,
            ..TrackCard::unobserved(track("a", "old"))
        }];

        TrackCard::apply_update(&mut cards, track("a", "new"));
        TrackCard::apply_update(&mut cards, track("b", "added"));
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].track.title, "new");
        assert_eq!(cards[0].open_attention, 2);
        assert_eq!(cards[0].freshness, Freshness::Fresh);
        assert_eq!(cards[1], TrackCard::unobserved(track("b", "added")));

        let archived = Track {
            archived_at: Some(at),
            ..track("a", "new")
        };
        TrackCard::apply_update(&mut cards, archived);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].track.id, TrackId("b".into()));
    }

    #[test]
    fn done_at_is_optional_in_json() {
        let track: Track = serde_json::from_value(serde_json::json!({
            "id": "a",
            "project": "p",
            "title": "t",
            "column": "done",
            "created_at": "2026-12-01T09:00:00Z",
            "updated_at": "2026-12-01T09:00:00Z",
        }))
        .unwrap();
        let mut card = TrackCard::unobserved(track);
        let mut json = serde_json::to_value(&card).unwrap();
        assert!(json.get("done_at").is_none(), "分からない時刻は書かない");
        assert_eq!(
            serde_json::from_value::<TrackCard>(json.clone()).unwrap(),
            card
        );

        json["done_at"] = "2026-12-02T10:00:00Z".into();
        card.done_at = serde_json::from_value(json["done_at"].clone()).unwrap();
        assert!(card.done_at.is_some());
        assert_eq!(serde_json::from_value::<TrackCard>(json).unwrap(), card);
    }

    #[test]
    fn running_times_are_optional_in_json() {
        let track: Track = serde_json::from_value(serde_json::json!({
            "id": "a",
            "project": "p",
            "title": "t",
            "column": "in_progress",
            "created_at": "2026-12-01T09:00:00Z",
            "updated_at": "2026-12-01T09:00:00Z",
        }))
        .unwrap();
        let mut card = TrackCard::unobserved(track);
        let mut json = serde_json::to_value(&card).unwrap();
        for field in ["running_since", "slow_at"] {
            assert!(json.get(field).is_none(), "ない時刻は書かない: {field}");
        }
        assert_eq!(
            serde_json::from_value::<TrackCard>(json.clone()).unwrap(),
            card
        );

        json["running_since"] = "2026-12-02T10:00:00Z".into();
        json["slow_at"] = "2026-12-02T10:30:00Z".into();
        card.running_since = serde_json::from_value(json["running_since"].clone()).unwrap();
        card.slow_at = serde_json::from_value(json["slow_at"].clone()).unwrap();
        assert!(card.running_since.is_some() && card.slow_at.is_some());
        assert_eq!(serde_json::from_value::<TrackCard>(json).unwrap(), card);
    }
}
