//! deck-store の trait と値の型。

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;

use deck_api::{
    AgentSession, AgentSettings, AttentionId, AttentionItem, Column, CoordinatorId, DeckEvent,
    DotApproval, EventEnvelope, GitHubItem, HandoffReason, IdeaIssueSetting, IdempotencyKey,
    MergeQueueEntry, MessagePage, MessagePageQuery, PrReview, ProgressReport, ProjectId,
    ProjectMod, ProjectSummary, QueuedMessageId, ReportId, Rev, SaidKind, SessionId,
    SessionObservation, SpanKind, SpanStatus, ThreadId, ThreadListItem, ThreadPage, ThreadPost,
    ThreadPostId, TimelinePage, TimelineQuery, Timestamp, TraceSpan, Track, TrackActor,
    TrackAdoption, TrackId, TrackProvenance, TurnId, UiNote, UiNoteId, WorkBinding, WorkSummary,
};

/// 未読の数え方（[`SaidKind`]）に要るだけの、発言の要約（[`DeckStore::said_gists`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaidGist {
    pub seq: u32,
    pub at: Timestamp,
    pub kind: SaidKind,
}

/// [`DeckStore::said_gists`] の1ページ。並びは `seq` の昇順。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SaidGistPage {
    pub gists: Vec<SaidGist>,
    /// 読んだ向きの先に、まだ発言があるか（[`MessagePage::has_more`] と同じ）。
    pub has_more: bool,
}

/// [`DeckStore::session_moved_at`] がさかのぼる版の数。動きに数えない版（観測の時刻と新しさだけ、
/// 名前などの設定だけが変わった版、再起動で状態を `unknown` にした版）がこれより続けば、調べたうち
/// いちばん古い版の時刻にする。そのとき実際に動いた時刻はそれより前かもしれない（動きがない時間は
/// 短めに出る）。
pub const MOVE_LOOKBACK: usize = 64;

/// セッションの版を新しい順に受け、最後に動いた時刻を返す。
///
/// 動いたとは、bot が変える値（状態、最後の発言、使用量、文脈の大きさ）が1つ前の版から変わったこと。
/// 観測の時刻（`observed`）と新しさ（`freshness`）、名前・モデル・推論の強さ・権限のモードなど人が
/// 変える設定、プロセスの持ち方は比べない。状態が `unknown` の版（サービスの再起動で観測を消した版など）
/// は観測が途切れただけなので、比べずに飛ばす。
///
/// 動いた版の観測の時刻を返し、観測の時刻がない版は記録した時刻（出来事の `at`）にする。変わった版が
/// なければ、受けたうちいちばん古い版（`unknown` でない版があればそのうちいちばん古い版）の時刻に
/// する。版を1つも受けなければ `None`。
pub(crate) fn moved_at(
    versions: impl IntoIterator<Item = Result<(AgentSession, Timestamp), StoreError>>,
) -> Result<Option<Timestamp>, StoreError> {
    // 今に続く、動きのない版の並びのうち、いちばん古い版。
    let mut run: Option<(AgentSession, Timestamp)> = None;
    // `unknown` の版しかないときに使う、いちばん古い版の時刻。
    let mut oldest: Option<Timestamp> = None;
    for version in versions.into_iter().take(MOVE_LOOKBACK) {
        let (session, at) = version?;
        let time = session.observed.as_ref().map_or(at, |o| o.at);
        oldest = Some(time);
        if session.state == deck_api::SessionState::Unknown {
            continue;
        }
        if let Some((newer, newer_time)) = &run
            && !same_movement(&session, newer)
        {
            return Ok(Some(*newer_time));
        }
        run = Some((session, time));
    }
    Ok(run.map(|(_, time)| time).or(oldest))
}

/// bot が変える値が同じか。
fn same_movement(a: &AgentSession, b: &AgentSession) -> bool {
    a.state == b.state
        && a.last_message_preview == b.last_message_preview
        && a.usage == b.usage
        && a.context_tokens == b.context_tokens
}

/// 流れ（timeline）を企画で絞るときの範囲。
///
/// 出来事の作業が `project` のものか、出来事のセッションが `sessions` のどれかなら、範囲に入る。
/// どのセッションが企画に紐づくかはサービスが決めて渡す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineScope {
    pub project: ProjectId,
    pub sessions: Vec<SessionId>,
}

/// 保存の形式の版。移行のたびに1つ上げる。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SchemaVersion(pub u32);

/// 保存先。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreLocation {
    /// SQLite のファイル。
    pub database: PathBuf,
    /// バックアップの置き場所。
    pub backup_dir: PathBuf,
}

/// 保存している今の状態。スナップショットの元になる。`sessions` の `freshness` は保存したときの値で、
/// deck-service が応答を作るときに判定し直す。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StoredState {
    pub rev: Rev,
    pub projects: Vec<ProjectSummary>,
    pub works: Vec<WorkSummary>,
    pub sessions: Vec<AgentSession>,
    pub bindings: Vec<WorkBinding>,
    /// `bindings` のそれぞれを足した出来事の時刻。同じ紐づけをもう一度足しても変わらず、外して
    /// 足し直したときは足し直した時刻になる。出来事が読めない紐づけは入らない。
    pub bound_at: HashMap<WorkBinding, Timestamp>,
    /// 開いている判断待ち。
    pub open_attention: Vec<AttentionItem>,
    /// 企画とセッションに保存した、モデルと推論の強さの設定。消した先は入らない。
    pub agent_settings: Vec<AgentSettings>,
    /// dot の書き込みを「手動」にした企画の設定。すべて「自動」の企画は入らない。
    pub dot_approvals: Vec<DotApproval>,
    /// Idea を Issue にするときの設定が「自動」の企画。
    pub idea_issue_settings: Vec<IdeaIssueSetting>,
    /// 判断待ちの上限と1日の目安を決めた企画（#272、企画の ID の順）。決めていない企画は入らない。
    /// 出来事ではなく [`AttentionLimitStore`] で書き、`rev` を進めない。
    pub attention_limits: Vec<deck_api::ProjectAttentionLimit>,
    /// 節目の報告（投稿した順）。ファイルの本体は deck-service がデータのフォルダに持つ。
    pub reports: Vec<ProgressReport>,
    /// 報告のスレッド（最終投稿の新しい順）。ファイルの本体は deck-service が持つ。
    pub threads: Vec<ThreadListItem>,
    /// しまっていない Track（最初に作った順）。カードの計算した欄は保存せず、deck-service が
    /// 応答を作るときに計算する。
    pub tracks: Vec<Track>,
    /// マージキューのすべての件（最初に入れた順）。終わった件も残る。どれを画面に出すかは
    /// deck-service が決める。
    pub merge_queue: Vec<MergeQueueEntry>,
    /// マージキューの前のレビューのすべての件（最初に始めた順）。どれを画面に出すかは deck-service が
    /// 決める。
    pub pr_reviews: Vec<PrReview>,
}

/// `since` より後の出来事。
#[derive(Debug, Clone, PartialEq)]
pub enum EventsSince {
    /// `rev` の昇順。最大 `limit` 件。
    Events(Vec<EventEnvelope>),
    /// `since` の続きを送れない。`since + 1` より新しい出来事しか残っていないか、`since` が今の
    /// `rev` より大きい（保存を作り直したあとなど）。サービスは `DeckEvent::Gap` を送る。
    Gap { oldest_kept: Rev },
}

/// 保存の失敗。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    /// ファイルの形式の版が、このプログラムより新しい。古いプログラムで開いて壊さないように止める。
    NewerSchema {
        found: SchemaVersion,
        supported: SchemaVersion,
    },
    /// 探した行がない。
    NotFound,
    /// 今の状態と食い違う（閉じた判断待ちを開き直すなど）。
    Conflict(String),
    /// 保存しない出来事を渡した（`MessageDelta`、`Gap`）。
    NotPersisted,
    /// SQLite やファイルの失敗。
    Io(String),
}

impl StoreError {
    /// 再送の鍵がもう記録されているときの Conflict。
    pub(crate) fn idempotency_known(key: &IdempotencyKey) -> Self {
        StoreError::Conflict(format!("再送の鍵 {key} はもう記録した"))
    }

    /// `TrackUpdated` で、Issue・PR が `holder` の Track にもう入っているときの Conflict。
    /// SQLite と MemoryStore で同じ文にする。
    pub(crate) fn track_item_taken(item: &GitHubItem, holder: &str, track: &TrackId) -> Self {
        StoreError::Conflict(if holder == track.0 {
            format!("{item} を {holder} に2回つないだ")
        } else {
            format!("{item} はもう {holder} に入っている")
        })
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::NewerSchema { found, supported } => write!(
                f,
                "保存の形式の版 {} はこのプログラム（{} まで）より新しい",
                found.0, supported.0
            ),
            StoreError::NotFound => f.write_str("見つからない"),
            StoreError::Conflict(message) => write!(f, "食い違い: {message}"),
            StoreError::NotPersisted => f.write_str("保存しない出来事を渡した"),
            StoreError::Io(message) => write!(f, "保存の失敗: {message}"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<StoreError> for deck_api::ApiError {
    fn from(error: StoreError) -> Self {
        let kind = match error {
            StoreError::NotFound => deck_api::ApiErrorKind::NotFound,
            StoreError::Conflict(_) => deck_api::ApiErrorKind::Conflict,
            StoreError::NewerSchema { .. } | StoreError::NotPersisted | StoreError::Io(_) => {
                deck_api::ApiErrorKind::Internal
            }
        };
        deck_api::ApiError {
            hint: None,
            kind,
            message: error.to_string(),
        }
    }
}

/// 統括 dot 1つの索引。記憶と引き継ぎの本文は Markdown のファイルで、ここには持たない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoordinatorRecord {
    pub id: CoordinatorId,
    /// 企画の dot ならその企画。全体の dot は `None`。
    pub project: Option<ProjectId>,
    pub created_at: Timestamp,
    /// 引き継いだ回数。
    pub generation: u32,
    pub session: Option<SessionId>,
    pub generation_started_at: Option<Timestamp>,
    /// 今の世代で利用者の発言があった。
    pub used: bool,
    pub context_tokens: Option<u32>,
    pub last_handoff_at: Option<Timestamp>,
    pub last_handoff_file: Option<String>,
    pub last_error: Option<String>,
}

/// dot の1世代のセッションの記録。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoordinatorSessionRecord {
    pub coordinator: CoordinatorId,
    pub session: SessionId,
    pub generation: u32,
    pub started_at: Timestamp,
    pub ended_at: Option<Timestamp>,
    pub reason: Option<HandoffReason>,
    pub handoff_file: Option<String>,
}

/// 統括 dot の保存。画面に出る一覧（`StateSnapshot`）には入らないので、`rev` は進めない。
pub trait CoordinatorStore {
    /// 作った順。
    fn coordinators(&self) -> Result<Vec<CoordinatorRecord>, StoreError>;
    /// 足すか、同じ ID の行を書き換える（`project` と `created_at` は最初の値のまま）。
    fn put_coordinator(&mut self, record: &CoordinatorRecord) -> Result<(), StoreError>;
    /// 新しい順に最大 `limit` 件。
    fn coordinator_sessions(
        &self,
        id: &CoordinatorId,
        limit: u32,
    ) -> Result<Vec<CoordinatorSessionRecord>, StoreError>;
    /// 足すか、同じ dot の同じセッションの終わり（`ended_at`、`reason`、`handoff_file`）を書き換える。
    fn put_coordinator_session(
        &mut self,
        record: &CoordinatorSessionRecord,
    ) -> Result<(), StoreError>;
}

/// GitHub Projects の Project 1つ（企画の設定の `board`）。owner は GitHub が大文字・小文字を
/// 区別しないので、[`BoardRef::new`] で小文字にそろえる。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BoardRef {
    owner: String,
    number: u32,
}

impl BoardRef {
    pub fn new(owner: &str, number: u32) -> Self {
        Self {
            owner: owner.to_lowercase(),
            number,
        }
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }

    pub fn number(&self) -> u32 {
        self.number
    }
}

/// GitHub Projects の項目1つの対応。GitHub から取ったときに書く。同じ Issue・PR が2つの Project に
/// 入っていれば、Project ごとに1行ある。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardItem {
    pub board: BoardRef,
    pub item: GitHubItem,
    /// Project の項目の ID（GraphQL の node ID）。
    pub project_item_id: String,
    /// GitHub 側の Status。Deck の列に当たらない値と空欄は `None`。
    pub status: Option<Column>,
    /// GitHub 側で項目を更新した時刻。GitHub の画面で Status を変えたときに、新しいほうを採るのに使う。
    pub github_updated_at: Timestamp,
}

/// GitHub Projects へ書く列の変更1件。[`StoreWrite::moves`] で出来事と一緒に渡す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardMove {
    pub board: BoardRef,
    pub item: GitHubItem,
    pub column: Column,
    /// 採用のラベルを付ける（`true`）か外す（`false`）。`None` はラベルに触らない。同じ項目の待ちを
    /// 積み直すときに `None` なら、前の待ちの値を引き継ぐ。
    pub label: Option<bool>,
}

/// 列の変更を送るのに、この回数まで失敗したら諦める。諦めた待ちは `last_error` を持ったまま残り、
/// 送り直さない。
pub const OUTBOX_MAX_ATTEMPTS: u32 = 12;

/// GitHub へ書く列の変更の待ち1件（`board_outbox` の行）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxEntry {
    /// 積んだ順の番号。同じ項目を積み直すと新しい番号になり、使い回さない。
    pub seq: i64,
    pub board: BoardRef,
    pub item: GitHubItem,
    pub column: Column,
    /// 採用のラベルを付ける（`true`）か外す（`false`）。[`BoardMove::label`]。
    pub label: Option<bool>,
    /// 送るのに失敗した回数。
    pub attempts: u32,
    /// この時刻より後に送る。
    pub next_at: Timestamp,
    pub last_error: Option<String>,
    pub enqueued_at: Timestamp,
}

/// GitHub Projects への反映の保存。Track と列の元のデータは deck-store にあり、GitHub はその写しにする。
///
/// 列の変更は [`DeckStore::write`] の `moves` で、出来事と同じトランザクションで outbox に積む
/// （transactional outbox）。送る処理は [`BoardSyncStore::outbox`] で待ちを読み、結果を
/// [`BoardSyncStore::finish_outbox`] か [`BoardSyncStore::retry_outbox`] で書く。
pub trait BoardSyncStore {
    fn board_items(&self) -> Result<Vec<BoardItem>, StoreError>;
    /// 足すか、同じ（Project、リポジトリ、番号）の行を書き換える。`rev` は進めない。
    fn put_board_item(&mut self, item: &BoardItem) -> Result<(), StoreError>;
    /// 待ちのすべて（`next_at`、`seq` の昇順）。期限が来たかは呼ぶ側が `next_at` で見る。
    fn outbox(&self) -> Result<Vec<OutboxEntry>, StoreError>;
    /// 送り終えた待ちを消す。送っている間に同じ項目を積み直していたら（`seq` が違えば）消さず、
    /// `false` を返す。
    fn finish_outbox(&mut self, entry: &OutboxEntry) -> Result<bool, StoreError>;
    /// 送るのに失敗した待ちを、`next_at` まで待たせる。失敗の回数を1つ増やし、`error` を残す。
    /// 積み直していれば（`seq` が違えば）何もせず `false` を返す。
    fn retry_outbox(
        &mut self,
        entry: &OutboxEntry,
        next_at: Timestamp,
        error: &str,
    ) -> Result<bool, StoreError>;
}

/// 再送の鍵と、その要求に返した応答（JSON）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdempotentResponse {
    pub key: IdempotencyKey,
    pub response: String,
}

/// 企画ごとの mod の設定と、UI pick の指示メモ。画像の本体は [`crate::PickImageStore`] が持つ。
/// どの書き込みも出来事を記録せず、`rev` を進めない。
pub trait UiPickStore {
    /// 保存したすべての mod の設定。企画の ID の順。
    fn project_mods(&self) -> Result<Vec<ProjectMod>, StoreError>;
    /// 足すか、同じ（企画、種類）の設定を置き換える。
    fn put_project_mod(&mut self, record: &ProjectMod) -> Result<(), StoreError>;
    fn ui_note(&self, id: &UiNoteId) -> Result<Option<UiNote>, StoreError>;
    /// 企画の指示メモ。新しい順。
    fn ui_notes(&self, project: &ProjectId) -> Result<Vec<UiNote>, StoreError>;
    /// 足すか、同じ ID の指示メモを置き換える。
    fn put_ui_note(&mut self, note: &UiNote) -> Result<(), StoreError>;
}

/// [`TraceStore::find_spans`] の条件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpanFilter {
    /// これらのセッションのスパンだけ。`None` なら全部。
    pub sessions: Option<Vec<SessionId>>,
    pub kind: Option<SpanKind>,
    pub status: Option<SpanStatus>,
    /// この長さ（ミリ秒）以上。終わっていないものは `now_ms` までの長さで比べる。
    pub min_ms: u32,
    /// この時刻（UNIX 時刻のミリ秒）以降に始まったもの。
    pub since_ms: i64,
    /// 終わっていないものの長さを測る今の時刻（UNIX 時刻のミリ秒）。
    pub now_ms: i64,
    pub limit: u32,
}

/// エージェントの実行の記録（トレース、#160）。どの書き込みも出来事を記録せず、`rev` を進めない。
/// 古いものは [`TraceStore::prune_spans`] で消す。
pub trait TraceStore {
    /// 足すか、同じ（セッション、`span_id`）のスパンを置き換える。まとめて1つのトランザクションで書く。
    /// 終わったスパンを `running` で置き換えることはしない（遅れて届いた始まりで戻さない）。
    fn put_spans(&mut self, spans: &[TraceSpan]) -> Result<(), StoreError>;
    /// セッションのスパンを始まった順に。`turn` があればそのターンのスパン、なければ新しいターンから
    /// `turns` 個ぶん（いちばん古いターンが始まった時刻より後のスパンすべて。ターンがそれより少なければ
    /// 全部）。
    fn session_spans(
        &self,
        session: &SessionId,
        turn: Option<&TurnId>,
        turns: u32,
    ) -> Result<Vec<TraceSpan>, StoreError>;
    /// 条件に合うスパンを、長い順に `limit` 個まで。
    fn find_spans(&self, filter: &SpanFilter) -> Result<Vec<TraceSpan>, StoreError>;
    /// `before_ms`（UNIX 時刻のミリ秒）より前に始まったスパンを消す。消した数を返す。
    fn prune_spans(&mut self, before_ms: i64) -> Result<usize, StoreError>;
    /// `running` のまま残ったスパン（サービスが落ちて閉じられなかったもの）を `interrupted` にする。
    /// 長さは、同じセッションで最後に記録された時刻まで。直したスパンの数を返す。
    fn interrupt_running_spans(&mut self, error: &str) -> Result<usize, StoreError>;
    /// 細かいことを足す。同じスパンに前に届いたものとは、値のある欄だけを書き換えて合わせる。
    /// スパンがまだ記録されていなくてもよい（記録されたら読むときにつながる）。
    fn put_span_details(&mut self, details: &[SpanDetailRecord]) -> Result<(), StoreError>;
    /// `before_ms` より前に受け取った細かいことと、`orphan_before_ms` より前に受け取ったのに結ぶスパンが
    /// まだないもの（結ぶ先のない送り）を消す。消した数を返す。
    fn prune_span_details(
        &mut self,
        before_ms: i64,
        orphan_before_ms: i64,
    ) -> Result<usize, StoreError>;
}

/// 細かいことを前のものに合わせる。値のある欄だけを書き換える。
pub fn merge_span_detail(kept: &mut SpanDetailRecord, new: &SpanDetailRecord) {
    let (to, from) = (&mut kept.detail, &new.detail);
    to.ttft_ms = from.ttft_ms.or(to.ttft_ms);
    to.attempts = from.attempts.or(to.attempts);
    to.error_class = from.error_class.clone().or(to.error_class.take());
    to.run_ms = from.run_ms.or(to.run_ms);
    kept.waited_ms = new.waited_ms.or(kept.waited_ms);
    kept.received_ms = kept.received_ms.max(new.received_ms);
}

/// スパンに細かいことを付ける。
pub fn attach_span_detail(span: &mut TraceSpan, detail: &SpanDetailRecord) {
    if detail.detail != deck_api::SpanDetail::default() {
        span.detail = Some(detail.detail.clone());
    }
    if detail.waited_ms.is_some() {
        span.waited_ms = detail.waited_ms;
    }
}

/// Claude Code 自身のトレースから分かった細かいことを、どのスパンに付けるか（#524）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpanDetailRecord {
    pub session: SessionId,
    pub span_id: String,
    pub detail: deck_api::SpanDetail,
    /// 権限の確認で待った長さ。届けば読むときに [`TraceSpan::waited_ms`] をこれにする。
    pub waited_ms: Option<u32>,
    /// 受け取った時刻（UNIX 時刻のミリ秒）。古いものを消すのに使う。
    pub received_ms: i64,
}

/// 置き換えてよいか。終わったスパンを `running` で戻さない。
pub fn span_replaces(kept: &TraceSpan, new: &TraceSpan) -> bool {
    kept.status == SpanStatus::Running || new.status != SpanStatus::Running
}

/// 終わっていないスパンも含めた長さ（ミリ秒）。
pub fn span_elapsed_ms(span: &TraceSpan, now_ms: i64) -> i64 {
    match span.duration_ms {
        Some(duration) => i64::from(duration),
        None => (now_ms - span.started_ms).max(0),
    }
}

/// 順番待ちの発言の送り先。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum QueueTarget {
    Session(SessionId),
    /// 統括 dot。引き継ぎでセッションが替わっても、同じ順番待ちを使う。
    Coordinator(CoordinatorId),
}

/// 順番待ちの発言1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedRecord {
    pub id: QueuedMessageId,
    pub target: QueueTarget,
    pub text: String,
    pub queued_at: Timestamp,
}

/// 送る欄の順番待ち（すぐには渡せなかった発言）。渡したら消す。どの書き込みも出来事を記録せず、
/// `rev` を進めない。
pub trait SendQueueStore {
    /// 送り先の発言。足した順（渡す順）。
    fn queued_messages(&self, target: &QueueTarget) -> Result<Vec<QueuedRecord>, StoreError>;
    /// 発言が残っている送り先。いちばん古い発言を足した順。
    fn queue_targets(&self) -> Result<Vec<QueueTarget>, StoreError>;
    fn queued_message(&self, id: &QueuedMessageId) -> Result<Option<QueuedRecord>, StoreError>;
    /// 足すか、同じ ID の発言の本文を置き換える。置き換えても並びは変えない。
    fn put_queued_message(&mut self, record: &QueuedRecord) -> Result<(), StoreError>;
    /// 消す。なければ `false`。
    fn remove_queued_message(&mut self, id: &QueuedMessageId) -> Result<bool, StoreError>;
}

/// 作業セッションの起動に使った AI の構成（[`deck_api::AgentConfigUse`]）の記録。画面に出る一覧
/// （`StateSnapshot`）には入らないので、`rev` を進めない。
pub trait AgentConfigStore {
    /// セッションの起動に使った構成。足した順（起動の古い順）。
    fn agent_config_uses(
        &self,
        session: &SessionId,
    ) -> Result<Vec<deck_api::AgentConfigUse>, StoreError>;
    /// 1回の起動に使った構成を足す。
    fn add_agent_config_uses(
        &mut self,
        session: &SessionId,
        uses: &[deck_api::AgentConfigUse],
    ) -> Result<(), StoreError>;
    /// セッションを起動したときの記録（#225）。足した順（起動の古い順）。
    fn launch_stamps(&self, session: &SessionId) -> Result<Vec<deck_api::LaunchStamp>, StoreError>;
    /// 起動の記録を1つ足す。前と同じかを見るのは呼ぶ側。
    fn add_launch_stamp(
        &mut self,
        session: &SessionId,
        stamp: &deck_api::LaunchStamp,
    ) -> Result<(), StoreError>;
}

/// 企画ごとに選んだハーネス（#296、`docs/harness.md`）。選んでいない企画は記録しない（組み込みで動く）。
/// 画面に出る一覧（`StateSnapshot`）には入らないので、`rev` を進めない。
pub trait HarnessStore {
    /// 企画ごとの選択（企画の ID の順）。
    fn project_harnesses(&self) -> Result<Vec<deck_api::ProjectHarness>, StoreError>;
    /// 企画のハーネスを選ぶ。`None` は選択を消す（組み込みに戻す）。
    fn set_project_harness(
        &mut self,
        project: &deck_api::ProjectId,
        harness: Option<&deck_api::HarnessRef>,
        at: Timestamp,
    ) -> Result<(), StoreError>;
}

/// 企画ごとの判断待ちの上限と1日の目安（#272）。決めていない企画は記録しない（既定の上限で動く）。
/// 画面に出る一覧（`StateSnapshot`）には入らないので、`rev` を進めない。読むのは
/// [`StoredState::attention_limits`]。
pub trait AttentionLimitStore {
    /// 企画の上限と目安を決める。`None` は設定を消す（既定に戻す）。値の確かめは呼ぶ側。
    fn set_attention_limit(
        &mut self,
        project: &deck_api::ProjectId,
        limit: Option<(u32, Option<u32>)>,
        at: Timestamp,
    ) -> Result<(), StoreError>;
}

/// 設定 API が成功したときに残す応答の控え（`attention_settings_idempotency`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsIdempotency {
    /// 認証済みの主体。
    pub principal: String,
    /// HTTP の route と method（例: `PUT attention_pressure_policy`）。
    pub route: String,
    pub project: deck_api::ProjectId,
    pub key: IdempotencyKey,
    /// 正規化した本文（省略と null を区別し、既定補完の前）と、PUT の `If-Match` から作る指紋。
    pub fingerprint: String,
    pub status: u16,
    /// 再送で返すヘッダー（JSON のオブジェクト）。
    pub headers: String,
    pub body: String,
}

/// 保存済みの応答の控え。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSettingsResponse {
    pub fingerprint: String,
    pub status: u16,
    pub headers: String,
    pub body: String,
}

/// 新ポリシーの監査の1行（`attention_pressure_audit`）。主体・世代・理由と必要な値だけで、本文は複製しない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PressureAudit {
    pub at: Timestamp,
    pub project: deck_api::ProjectId,
    pub operation: String,
    pub principal: String,
    pub generation: u64,
    pub detail: String,
}

/// 新ポリシーの1回の確定。ここに入れたものは同じトランザクションで保存し、途中で失敗したら全部戻す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PressureCommit {
    pub project: deck_api::ProjectId,
    pub record: deck_api::PressureRecord,
    /// 旧設定（`project_attention_limits`）の変更。`None` は触らない、`Some(None)` は行を消す。
    /// 旧設定の正本はこの1つの表で、複製しない。
    pub legacy: Option<Option<(u32, Option<u32>)>>,
    pub idempotency: Option<SettingsIdempotency>,
    pub audit: Vec<PressureAudit>,
    pub at: Timestamp,
    /// 呼ぶ側が読んだ時点の基準。あれば、同じトランザクションの中で今の保存状態と照合し、食い違えば
    /// [`StoreError::Conflict`] で何も書かない（読んだあとに設定・旧上限が変わった更新を拒む）。
    pub expect: Option<PressureBase>,
}

/// 新ポリシーの更新が前提にした保存状態（トランザクション内の照合用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PressureBase {
    /// 設定世代（行がなければ 0）。
    pub generation: u64,
    /// 実効旧上限（`project_attention_limits` の行があれば `max(1, hold_limit)`、なければ既定 10）。
    pub effective_hold_limit: u32,
}

/// 生成予約の状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReservationState {
    /// 有効（期限内なら枠を1つ消費する）。
    Reserved,
    /// 結果不明の隔離。期限を過ぎても着手を確かめられなかった予約。期限だけでは再発行せず、枠は消費し続ける。
    /// 要求 ID に結び付いた起動・判断の ID か確定した取消の証跡（[`ReleaseEvidence`]）でだけ解放する。
    Quarantined,
    /// 解放済み。理由は `started`・`expired`・`cancelled` など。枠は消費しない。
    Released(String),
}

/// 予約を解放してよい証跡。**対象の予約そのもの**（同じ要求 ID・同じ結び付け）に結び付いたものだけが有効。
/// 待機一覧から消えた（Issue の付け替えなどでも起こる）ことや、別の予約の証跡は解放の根拠にならない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseEvidence {
    /// 要求 ID に結び付いた起動の ID。
    Launch {
        request_id: String,
        launch_id: String,
    },
    /// 要求 ID に結び付いた判断の ID。
    Decision {
        request_id: String,
        decision: deck_api::AttentionId,
    },
    /// 確定した取消の証跡。`binding` は取り消した起動・判断の結び付け（`launch:<id>`・`decision:<id>`）、
    /// `cancel_id` は取消の記録の ID。
    ConfirmedCancel {
        request_id: String,
        binding: String,
        cancel_id: String,
    },
}

impl ReleaseEvidence {
    /// 証跡が解放を求める予約の要求 ID。
    pub fn request_id(&self) -> &str {
        match self {
            ReleaseEvidence::Launch { request_id, .. }
            | ReleaseEvidence::Decision { request_id, .. }
            | ReleaseEvidence::ConfirmedCancel { request_id, .. } => request_id,
        }
    }

    /// 予約の結び付け（[`Reservation::binding`]）と照合する値（`launch:<id>`・`decision:<id>`）。参照が空なら `None`。
    pub fn binding(&self) -> Option<String> {
        let (kind, id) = match self {
            ReleaseEvidence::Launch { launch_id, .. } => ("launch", launch_id.as_str()),
            ReleaseEvidence::Decision { decision, .. } => ("decision", decision.0.as_str()),
            ReleaseEvidence::ConfirmedCancel { binding, .. } => return non_blank(binding),
        };
        non_blank(id).map(|id| format!("{kind}:{id}"))
    }

    /// 保存する解放の理由（`launch:<id>`・`decision:<id>`・`cancelled:<id>`）。参照が空なら `None`。
    pub fn reason(&self) -> Option<String> {
        match self {
            ReleaseEvidence::ConfirmedCancel { cancel_id, .. } => {
                non_blank(cancel_id).map(|id| format!("cancelled:{id}"))
            }
            _ => self.binding(),
        }
    }
}

fn non_blank(text: &str) -> Option<String> {
    (!text.trim().is_empty()).then(|| text.to_owned())
}

/// 生成予約1件（`attention_generation_admission`）。企画と要求 ID で一意。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reservation {
    pub project: deck_api::ProjectId,
    /// 要求 ID。同じ要求の再予約は枠を二重に消費せず、既存の行（結び付け）を上書きしない。
    pub request_id: String,
    pub producer: String,
    pub kind: String,
    /// 結び付けた起動・判断（`launch:<id>`・`decision:<id>`）。producer が原子的に結べるときだけ予約と同時に
    /// 固定する。企画内で一意。`None`（結べない）の予約は、どの証跡でも解放できず、巡回が隔離する。
    pub binding: Option<String>,
    pub state: ReservationState,
    pub reserved_at: Timestamp,
    pub expires_at: Timestamp,
}

/// 予約の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReserveOutcome {
    /// 新しく枠を取った。
    Reserved,
    /// 同じ要求の予約が既にある（枠は増やさない。期限が過ぎていても、隔離されるまで上書きしない）。
    Existing,
    /// 同じ要求が隔離中（結果不明）。期限だけでは取り直さない。
    Quarantined,
    /// 同じ要求は解放済み。結び付けを上書きして再発行しない（新しい要求 ID で積む）。
    AlreadyReleased,
    /// 有効な予約が上限（`max_active`）に達していて、取れなかった。
    Full,
}

/// 緊急の証跡の状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmergencyState {
    /// 判断を提示した。
    Presented,
    /// 判断の解決・失効・期限到達で閉じた。
    Closed,
}

/// 緊急割込みの検証済みの証跡（`attention_emergency_evidence`）。企画・対象・判断種・前提版で一意。
/// 原文は複製せず、判断の ID に結ぶ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmergencyEvidence {
    pub project: deck_api::ProjectId,
    /// 対象（具体的な作業の識別子）。
    pub target: String,
    /// 判断種別。
    pub decision_kind: String,
    /// 前提版（なければ空文字）。
    pub premise: String,
    pub attention: deck_api::AttentionId,
    /// 検証済みの出所の種別（`human`・`upstream`）。
    pub source: String,
    pub deadline: Timestamp,
    pub verified_at: Timestamp,
    pub state: EmergencyState,
}

/// 緊急割込みの判断と同じトランザクションで固定する証跡と監査（[`AttentionPressureStore::commit_emergency`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmergencyWrite {
    pub evidence: EmergencyEvidence,
    pub audit: Vec<PressureAudit>,
}

/// 企画ごとの新ポリシー（注意予算と生成側の背圧、#272）。画面に出る一覧（`StateSnapshot`）には入らないので、
/// `rev` を進めない。行のない企画は [`deck_api::PressureRecord::default`]（世代0の未設定 observe）。
pub trait AttentionPressureStore {
    fn pressure_record(
        &self,
        project: &deck_api::ProjectId,
    ) -> Result<Option<deck_api::PressureRecord>, StoreError>;
    /// 設定 API の成功済みの応答の控え。検索キーは主体・route・企画・`idempotency_key`。
    fn settings_idempotency(
        &self,
        principal: &str,
        route: &str,
        project: &deck_api::ProjectId,
        key: &IdempotencyKey,
    ) -> Result<Option<StoredSettingsResponse>, StoreError>;
    /// 新ポリシー・旧設定の変更・応答の控え・監査を、1つのトランザクションで確定する。
    fn commit_pressure(&mut self, commit: PressureCommit) -> Result<(), StoreError>;
    /// 企画の監査（時刻順）。
    fn pressure_audit(
        &self,
        project: &deck_api::ProjectId,
    ) -> Result<Vec<PressureAudit>, StoreError>;
    /// 生成予約を原子的に取る（1つのトランザクションで「未解放の予約を数える→上限未満なら挿入」）。同じ
    /// 要求 ID の行がすでにあれば、状態や期限にかかわらず上書きしない（予約中は [`ReserveOutcome::Existing`]、
    /// 隔離中は [`ReserveOutcome::Quarantined`]、解放済みは [`ReserveOutcome::AlreadyReleased`]）。期限は
    /// 照合を始める契機にとどめ、解放が確定するまで枠に数え、同じ要求を再発行しない。
    /// `max_active` は、この企画の未解放の予約の上限（呼ぶ側が実効の上限から未解決数を引いて渡す）。
    fn reserve_admission(
        &mut self,
        reservation: Reservation,
        max_active: u64,
        now: Timestamp,
    ) -> Result<ReserveOutcome, StoreError>;
    /// 企画の、解放が確定していない予約（`Reserved`・`Quarantined`）。期限を過ぎても、解放するまで含める。
    /// `now` は呼び出しの互換のために残し、判定には使わない。
    fn active_reservations(
        &self,
        project: &deck_api::ProjectId,
        now: Timestamp,
    ) -> Result<Vec<Reservation>, StoreError>;
    /// 予約を解放する（`Reserved`・`Quarantined` のもの）。証跡は1件が1つの予約に一対一で結び付き、
    /// 要求 ID が対象と同じで、証跡の結び付けが予約に固定した結び付け（[`Reservation::binding`]）と
    /// 一致するものだけが有効。参照が空・予約がない・結び付けがない・不一致の証跡が1件でもあれば
    /// [`StoreError::Conflict`] で全体を戻し、何も解放しない。解放は1つのトランザクションで行う。
    /// 解放した件数（すでに解放済みのものは数えない）を返す。
    fn release_reservations(
        &mut self,
        project: &deck_api::ProjectId,
        evidence: &[ReleaseEvidence],
        at: Timestamp,
    ) -> Result<usize, StoreError>;
    /// 結び付け（[`Reservation::binding`]）のない予約（`Reserved`。以前の版が積んだもの）を、期限にかかわらず
    /// `Quarantined`（結果不明）にする。結び付けを照合できるまで解放も再発行もしない。隔離した要求 ID を返す。
    fn quarantine_unbound_reservations(
        &mut self,
        project: &deck_api::ProjectId,
    ) -> Result<Vec<String>, StoreError>;
    /// 期限を過ぎた `Reserved` を `Quarantined`（結果不明）にする。隔離した要求 ID を返す。
    fn expire_reservations(
        &mut self,
        project: &deck_api::ProjectId,
        now: Timestamp,
    ) -> Result<Vec<String>, StoreError>;
    /// 緊急割込みの判断（`events`）・根拠（証跡）・重複キー（企画・対象・判断種・前提版）・監査を、1つの
    /// トランザクションで固定する。同じ重複キーの提示済みの証跡があれば [`StoreError::Conflict`] で何も書かない。
    fn commit_emergency(
        &mut self,
        at: Timestamp,
        events: Vec<deck_api::DeckEvent>,
        write: EmergencyWrite,
    ) -> Result<Rev, StoreError>;
    /// 監査だけを足す（設定は触らない）。緊急の否認など、状態を変えない出来事を残す。
    fn append_pressure_audit(&mut self, audit: Vec<PressureAudit>) -> Result<(), StoreError>;
    /// 企画の緊急の証跡（記録順）。
    fn emergency_evidence(
        &self,
        project: &deck_api::ProjectId,
    ) -> Result<Vec<EmergencyEvidence>, StoreError>;
    /// 緊急の証跡を閉じる（判断の解決・失効・期限到達）。
    fn close_emergency(&mut self, attention: &deck_api::AttentionId) -> Result<(), StoreError>;
}

/// 1つのトランザクションで書くもの（[`DeckStore::write`]）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StoreWrite {
    pub events: Vec<DeckEvent>,
    /// GitHub Projects へ書く列の変更。同じ（Project、項目）の待ちがあれば、新しい列で置き換え、
    /// `seq` を新しくする。失敗の回数・次に送る時刻・失敗の理由は引き継ぎ、列を動かすたびに再試行の
    /// 間隔がなくならないようにする。諦めた待ち（[`OUTBOX_MAX_ATTEMPTS`]）は、はじめから数え直す。
    pub moves: Vec<BoardMove>,
    /// 再送の鍵を持つ要求なら、鍵と応答。
    pub response: Option<IdempotentResponse>,
    /// この書き込みで作る判断（`AttentionOpened`）に結び付いた予約の解放（#272）。生成側が企画・要求 ID・
    /// 判断の ID を渡し、同じトランザクションで、企画・要求 ID・結び付け（`decision:<id>`）が全部一致する
    /// 予約1件だけを解放する。この書き込みが作らない判断、予約がない、結び付けの不一致は
    /// [`StoreError::Conflict`] で全体を戻す（判断も記録しない）。渡さなければ、どの予約も解放しない。
    pub releases: Vec<ReservationRelease>,
}

/// 判断の作成と同じ書き込みで解放する予約1件（[`StoreWrite::releases`]）。判断の ID だけでは解放先が
/// 決まらない（結び付けは企画内で一意で、別の企画が同じ結び付けを持てる）ので、企画と要求 ID を必ず持つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReservationRelease {
    pub project: deck_api::ProjectId,
    pub request_id: String,
    pub decision: deck_api::AttentionId,
}

/// 1件の判断に添える解放指定は最大1件。同じ判断 ID を複数の指定（別企画・別要求 ID）が名指すと、
/// 1件の判断で複数の予約を解放できてしまうので、取引全体を `Conflict` で戻す。
pub(crate) fn reject_duplicate_release_decisions(
    releases: &[crate::ReservationRelease],
) -> Result<(), StoreError> {
    let mut seen = std::collections::HashSet::new();
    if releases
        .iter()
        .all(|release| seen.insert(&release.decision))
    {
        return Ok(());
    }
    Err(StoreError::Conflict(
        "1件の判断に添える予約の解放指定は1件まで（同じ判断 ID の指定が重複している）".into(),
    ))
}

/// Track の出所の記録1つ（[`DeckStore::write_with_records`]、#319）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrackRecord {
    /// Track を作った人。時刻は書き込みの時刻。同じ Track に2度書くと、初めのものを残す。
    Created { track: TrackId, by: TrackActor },
    /// Track を採用した記録。足すだけで、書き換えない。
    Adopted {
        track: TrackId,
        adoption: TrackAdoption,
    },
}

/// Track の版1つの列（[`DeckStore::track_columns`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackColumnAt {
    /// 版を書いた時刻（期間の前の版は期間の始め）。
    pub at: Timestamp,
    pub track: TrackId,
    pub project: ProjectId,
    pub column: Column,
    /// この版でしまってあるか。
    pub archived: bool,
}

/// deck-service が使う保存の窓口。本物は SQLite で、deck-service のテストは
/// [`crate::fake::MemoryStore`] に差し替える。
///
/// 書き込みは [`DeckStore::write`]（と、その短縮の [`DeckStore::commit`]・
/// [`DeckStore::commit_with_response`]）と [`DeckStore::observe`]、GitHub への反映の [`BoardSyncStore`]
/// だけにする。`write` は出来事（[`DeckEvent`]）を状態に当てはめて記録する。出来事ごとに `rev` を
/// 1つ進めるので、`rev` と出来事の記録と状態がずれない。
///
/// 出来事、列の変更の outbox、再送の鍵と応答は、[`DeckStore::write`] で1つのトランザクションに書く。
/// 別々に書くと、その間でサービスが落ちたときに、鍵だけ残って列の変更が GitHub に届かなかったり、
/// 同じ鍵の再送をもう一度処理したりする。
pub trait DeckStore:
    CoordinatorStore
    + BoardSyncStore
    + UiPickStore
    + TraceStore
    + SendQueueStore
    + AgentConfigStore
    + HarnessStore
    + AttentionLimitStore
    + AttentionPressureStore
    + Send
{
    /// 出来事を順に当てはめて記録し、同じトランザクションで列の変更を outbox に積み、再送の鍵と
    /// 応答を記録する。最後の `rev` を返す。途中で失敗したら何も記録しない。
    ///
    /// - `TimelineAppended` の `rev` と `at` は、呼ぶ側の値を使わず、この出来事に割り当てた `rev` と
    ///   引数の `at` で上書きする（呼ぶ側は `Rev(0)` を入れておけばよい）。
    /// - 同じセッションの同じ `seq` の `MessageAppended` は [`StoreError::Conflict`]（取り込みの重複を断る）。
    /// - `TrackUpdated` で、ほかの Track に入っている Issue・PR をつなぐと [`StoreError::Conflict`]。
    ///   Issue・PR を別の Track へ移すときは、元の Track から外す出来事を先に並べる。
    /// - `MessageDelta` と `Gap` は保存しないので、渡すと [`StoreError::NotPersisted`]。
    /// - 再送の鍵がもう記録されていれば [`StoreError::Conflict`] で、何も記録しない。
    /// - 出来事のない書き込みは、空の `events` で呼ぶ（`rev` は進まない）。
    fn write(&mut self, at: Timestamp, write: StoreWrite) -> Result<Rev, StoreError>;
    /// [`DeckStore::write`] と同じトランザクションで、Track の出所の記録（[`TrackRecord`]）も書く。
    /// どちらかが失敗したら何も記録しない。
    fn write_with_records(
        &mut self,
        at: Timestamp,
        write: StoreWrite,
        records: &[TrackRecord],
    ) -> Result<Rev, StoreError>;
    /// Track の出所（#319）。作った人の記録がなければ [`TrackActor::Imported`]（GitHub から取り込んだ
    /// Track と、記録を残す前の版で作った Track）。Track があるかは見ない（呼ぶ側が確かめる）。
    fn track_provenance(&self, track: &TrackId) -> Result<TrackProvenance, StoreError>;
    /// 出来事だけを書く [`DeckStore::write`]。
    fn commit(&mut self, at: Timestamp, events: Vec<DeckEvent>) -> Result<Rev, StoreError> {
        self.write(
            at,
            StoreWrite {
                events,
                ..StoreWrite::default()
            },
        )
    }
    /// セッションの観測の時刻だけを更新する。`rev` は進めず、出来事も記録しない。`state()` の
    /// `sessions` の `observed` に入る。知らないセッションなら [`StoreError::NotFound`]。
    fn observe(
        &mut self,
        session: &SessionId,
        observation: SessionObservation,
    ) -> Result<(), StoreError>;
    /// セッションの今の版（最後の `SessionUpdated` の `rev`）。知らないセッションなら `None`。
    /// 観測だけの更新（[`DeckStore::observe`]）では変わらない。
    fn session_rev(&self, session: &SessionId) -> Result<Option<Rev>, StoreError>;
    /// `as_of` の版の時点で、セッションが最後に動いた時刻（[`moved_at`] の決まり）。`as_of` 以前の版が
    /// なければ `None`。`as_of` 以前の版は書き換わらないので、同じ引数には同じ値を返す（呼び出し側が
    /// セッションと版の組で覚えてよい）。新しい版から [`MOVE_LOOKBACK`] 個までをさかのぼって調べる。
    fn session_moved_at(
        &self,
        session: &SessionId,
        as_of: Rev,
    ) -> Result<Option<Timestamp>, StoreError>;
    fn state(&self) -> Result<StoredState, StoreError>;
    fn events_since(&self, since: Rev, limit: u32) -> Result<EventsSince, StoreError>;
    fn messages(
        &self,
        session: &SessionId,
        query: &MessagePageQuery,
    ) -> Result<MessagePage, StoreError>;
    /// [`DeckStore::messages`] と同じ引き方（`detail` は見ない）で、発言の未読の数え方の種類だけを
    /// 読む。区切りの中身（本文の全体、ツールの入力と結果）は読まず、本文は先頭だけを見る。
    fn said_gists(
        &self,
        session: &SessionId,
        query: &MessagePageQuery,
    ) -> Result<SaidGistPage, StoreError>;
    /// `sessions` のそれぞれの、最新の発言の `seq`。発言のないセッションは入れない。
    fn latest_message_seqs(
        &self,
        sessions: &[SessionId],
    ) -> Result<HashMap<SessionId, u32>, StoreError>;
    /// `[since, until)` の間に終わったターンを、終わった時刻と組にして古い順に読む。費用の台帳（#229）
    /// が使う。ターンの記録は消さないので、昔の期間も同じ答えになる。
    fn finished_turns(
        &self,
        since: Timestamp,
        until: Timestamp,
    ) -> Result<Vec<(Timestamp, deck_api::TurnFinished)>, StoreError>;
    /// Track の列の移り変わりを、期間 `[since, until)` の分だけ版の古い順に読む。Track ごとの時間の
    /// 使い方（#254）が使う。期間の前からある Track は、`since` より前の最後の版を `at` を `since` に
    /// 直して先に入れる（期間の始めの列が分かるように）。版は消さないので、昔の期間も同じ答えになる。
    /// 列が変わらない版（題名や区画だけを変えた版）もそのまま入れる。
    fn track_columns(
        &self,
        since: Timestamp,
        until: Timestamp,
    ) -> Result<Vec<TrackColumnAt>, StoreError>;
    fn timeline(&self, query: &TimelineQuery) -> Result<TimelinePage, StoreError>;
    /// [`DeckStore::timeline`] を `scope` で絞ったもの。並びとページの切り方は同じ。
    fn project_timeline(
        &self,
        scope: &TimelineScope,
        query: &TimelineQuery,
    ) -> Result<TimelinePage, StoreError>;
    /// 閉じたものも含めて1件。
    fn attention(&self, id: &AttentionId) -> Result<AttentionItem, StoreError>;
    /// 閉じた判断待ち（回答済みと取り下げ）を、閉じたのが新しいものから `limit` 件まで。
    fn closed_attention(&self, limit: u32) -> Result<Vec<AttentionItem>, StoreError>;
    /// [`DeckStore::closed_attention`] のうち、リスクの段階の設定で Deck が聞かずに答えたもの
    /// （`by_policy` が `true`）だけか、それ以外だけ。並びは同じで `limit` 件まで。自動の答えが多くても、
    /// 利用者の判断を数える範囲が押し出されないように分けて読む。
    fn closed_attention_by_policy(
        &self,
        by_policy: bool,
        limit: u32,
    ) -> Result<Vec<AttentionItem>, StoreError>;
    /// 節目の報告1件。ない ID は [`StoreError::NotFound`]。メディアの取得のたびに全状態を読まないために使う。
    fn report(&self, id: &ReportId) -> Result<ProgressReport, StoreError>;
    /// スレッドと全投稿。ない ID は [`StoreError::NotFound`]。
    fn thread(&self, id: &ThreadId) -> Result<ThreadPage, StoreError>;
    /// スレッドの投稿1件。ない ID は [`StoreError::NotFound`]。
    fn thread_post(&self, id: &ThreadPostId) -> Result<ThreadPost, StoreError>;
    /// 出来事と再送の鍵・応答（JSON）を書く [`DeckStore::write`]。
    fn commit_with_response(
        &mut self,
        at: Timestamp,
        events: Vec<DeckEvent>,
        key: IdempotencyKey,
        response: String,
    ) -> Result<Rev, StoreError> {
        self.write(
            at,
            StoreWrite {
                events,
                moves: Vec::new(),
                response: Some(IdempotentResponse { key, response }),
                releases: Vec::new(),
            },
        )
    }
    /// 受け付け済みの書き込みの応答（JSON）。再送のときに同じ応答を返すために使う。
    fn idempotent_response(&self, key: &IdempotencyKey) -> Result<Option<String>, StoreError>;
}
