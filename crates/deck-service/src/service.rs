//! サービスの本体（同期）。HTTP の層は [`Service`] のメソッドを呼ぶだけにする。
//!
//! # ロック
//!
//! - `runtime`：書き込みの要求と、deck-agent の出来事の取り出しを1つずつ処理する。子プロセスを
//!   終わらせる操作は数秒かかるので、読み取りはこのロックを取らない。
//! - `inner`：保存と取得元の状態。短い間だけ持つ。両方取るときは `runtime` が先。
//!
//! 出来事は `inner` を持ったまま記録して配るので、配る順は `rev` の順と一致する。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use deck_agent::{
    AgentError, AgentRuntime, FencedWhy, IdeaDrafter, LaunchSpec, StartFrom, StartedBy,
    WeeklyPicker,
};
use deck_api::*;
use deck_sources::{
    AgentSource, BoardReader, BoardWriter, CommandRunner, GhAccounts, GitHubIssueWriter,
    SourceError, TranscriptReader, Visibility, WorkSource,
};
use deck_store::{
    AttachmentStore, BoardRef, DeckStore, EventsSince, IconStore, IdeaStore, NewBotMessage,
    PickImageStore, QueuedRecord, StoreError, StoreWrite, StoredState,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::coordinator::Dots;
use crate::host_status::HostMonitor;
use crate::media::{MediaError, Prepared, ReportFiles, ThreadPostFiles};
use crate::{Clock, DefaultModels, Devices, DotSettings, WorkspaceResolver};

mod activity;
mod approvals;
mod attachments;
mod attention;
mod attention_digest;
mod attention_feedback;
mod attention_groups;
mod attention_seen;
mod attention_stale;
mod attention_stats;
mod attention_timeout;
mod calibration;
mod charter;
pub(crate) use attention_digest::PushPlan;
pub(crate) use attention_timeout::{SUPERSEDED_REASON, ask_timeout_properties};
mod board_sync;
pub(crate) mod bot_control;
pub(crate) mod bot_send;
mod budget_policy;
mod clarify;
mod claude_account;
mod cloud;
mod codex_import;
mod codex_messages;
mod codex_tidy;
mod codex_undelivered;
mod codex_view;
mod cost_watch;
mod costs;
mod model_suggest;
pub(crate) use cloud::{AGENT_TOKEN_PREFIX, OAuthError, OAuthWait, gateway_text, is_cloud_ask};
pub use cloud::{
    BoardLauncher, BoardReview, BoardReviewConfig, CloudAccess, CloudBoard, CloudBoardConfig,
    CloudReads, CommandLauncher, TokenCheck,
};
mod checkpoints;
mod deck_reports;
pub use deck_reports::DeckReports;
pub(crate) use deck_reports::report_deck_issue_tool;
mod devices;
mod diff;
pub use diff::DiffPlaces;
pub(crate) mod doc_files;
mod dot_go_ahead;
pub(crate) use dot_go_ahead::is_dot_go;
mod dot_questions;
pub(crate) use dot_questions::{ask_impact_properties, is_dot_ask};
mod dot_slack;
pub use dot_slack::SlackAccess;
pub(crate) mod dot_workers;
mod dot_writes;
mod drain;
pub(crate) mod executor_guard;
mod executor_start;
pub use bot_control::ports::{
    HandoffPort, HostObserver, InertProof, LabelObservation, LocalLinuxHost, RunObservation,
    RunSetup, UnwiredHandoffPort, UnwiredHostObserver,
};
pub use bot_control::{BotActor, PartitionRegistry};
pub(crate) use dot_writes::{dot_write_editable, is_dot_write};
pub(crate) use drain::draining_refusal;
pub use drain::{DRAIN_MAX_SECS, DRAIN_PATH};
pub(crate) use sessions::{BlockAttachment, BlockReply, append_launch, gh_env_for};
mod export;
mod fix_loop;
mod gh_gate;
mod icon_suggest;
mod idea_confidence;
mod idea_judgments;
pub use idea_judgments::IdeaJudging;
mod ideas;
mod integrity_watch;
mod lane_drift;
mod mcp_servers;
mod merge_queue;
mod moved;
mod notifications;
mod overlap_watch;
mod overnight;
mod overnight_decide;
mod pause_record;
mod perf_watch;
mod release_candidate;
mod slow_run;
pub(crate) use held_permission::answered_by_held;
pub(crate) use merge_queue::is_promote;
pub use release_candidate::ReleaseDesk;
pub(crate) use release_candidate::{collect_release_tool, is_release_ask};

pub use fix_loop::{
    CheckResults, FailedChecks, FixLoop, FixLoopSettings, GhFailedChecks, MAX_MINUTES_RANGE,
    MAX_ROUNDS_RANGE,
};
pub use icon_suggest::{IconSuggest, RepoAbout};
pub use merge_queue::{
    Deployer, MergeQueue, QueueRepo, RunningRelease, SecondReview, SystemDeployer,
};
pub use project_clones::{CloneSettings, DeckClones};
pub use project_registry::{ProjectRegistry, RepoRules};
mod harness;
/// 答えのない許可の保留（#841）。
mod held_permission;
pub use harness::apply_work_harness;
pub use work_autonomy::{WORK_AUTONOMY_FILE, WorkAutonomySettings, load_work_autonomy};
mod decision_explanation;
/// このビルドが #246 の有効化ビルド機能を付けているか。deck-store の値と違うビルド（別の crate が
/// deck-store の feature だけを有効にした構成）はコンパイルを断る。
pub const DECISION_EXPLANATION_BUILD: bool =
    cfg!(feature = "decision_explanation_ordinary_enrollment");
const _: () = assert!(
    DECISION_EXPLANATION_BUILD == deck_store::ENROLLMENT_BUILD,
    "decision_explanation_ordinary_enrollment は deck-service と deck-store で同じにする（feature の統合で片側だけ有効になっている）"
);
pub use decision_explanation::{
    PRESENTATION_REQUIRED, SCOPE_NOT_SUPPORTED, SCOPE_ROUTE_CONFLICT, is_unprocessable,
};
mod decision_packs;
mod delegated_acts;
mod delegation;
mod lane_lock;
mod lane_plan;
mod limit_move;
mod limit_resume;
mod measurement;
mod pressure;
mod pressure_access;
mod pressure_policy;
mod preview;
mod preview_source;
mod project_clones;
mod project_registry;
mod projects;
pub(crate) mod quoted;
mod reports;
mod restart_permission;
mod restart_record;
mod revive;
mod role_models;
mod run_outcomes;
mod said;
mod schedules;
mod screen;
pub(crate) use role_models::RoleNow;
pub use screen::check_screen_settings;
pub(crate) use screen::{SCREEN_MCP_PATH, ScreenReply};
mod search_log;
pub(crate) mod send_queue;
mod sessions;
mod settings;
mod settle;
mod stall_watch;
mod start_asks;
mod start_gate;
mod start_log;
mod start_queue;
mod start_round;
mod start_waits;
mod state;
mod steps;
mod subagent_watch;
mod terminals;
pub(crate) use terminals::{
    Caller, Connection as TerminalConnection, Open as OpenTerminal, no_terminals,
};
mod thread_chat;
mod threads;
mod time_use;
mod todo_notice;
mod traces;
mod track_attempts;
mod track_leftover;
mod track_order;
mod track_places;
mod tracks;
pub(crate) use tracks::track_session_ids;
mod ui_pick;
mod update_pause;
mod user_run;
mod vault;
mod waiting;
mod weekly_review;
mod what_if;
mod withdrawn;
mod work_autonomy;
mod work_column;
pub(crate) use work_column::{HeldWorkColumns, WorkColumns};
mod work_prs;
mod work_slots;
mod worker_report;
mod worktree_hooks;

pub use pressure::PressureReply;
pub use pressure_access::Principal;
pub use pressure_policy::{Admission, AdmissionBasis, AdmissionEffect, PriorityState};
pub(crate) use preview::PreviewTarget;
pub(crate) use ui_pick::{NOTE_ISSUE_NO_TARGET, hide_delivery_error, url_origin};

/// 会話と全体の流れの1ページと、閉じた判断待ちの一覧の上限。
const MAX_PAGE: u32 = 200;
/// 再接続で1度に送り直す出来事の上限。超えたら `Gap` を返し、スナップショットを取り直してもらう。
const MAX_REPLAY: usize = 5_000;
const REPLAY_PAGE: u32 = 500;
/// 配信が遅れたクライアントのために残す出来事の数。あふれたら接続を閉じ、再接続で送り直す。
const LIVE_BUFFER: usize = 1_024;

/// [`Service`] が使うもの。
pub struct Deps {
    pub store: Box<dyn DeckStore>,
    pub runtime: Box<dyn AgentRuntime>,
    pub work_source: Arc<dyn WorkSource>,
    pub agent_source: Arc<dyn AgentSource>,
    /// 観測しているだけのセッションの会話は、ここから読む（保存には取り込まない）。
    pub transcripts: Arc<TranscriptReader>,
    pub clock: Arc<dyn Clock + Send + Sync>,
    pub workspaces: WorkspaceResolver,
    /// 起動の要求がモデルを指定しないときの既定。
    pub models: DefaultModels,
    /// `Host` に IP アドレスと `localhost` のほかに許す名前（MagicDNS の名前など）。
    pub host_names: Vec<String>,
    /// 統括 dot の設定。
    pub dots: DotSettings,
    /// Idea の Markdown の置き場。
    pub ideas: IdeaStore,
    /// Idea から Issue を作る書き込み先。
    pub issues: GitHubIssueWriter,
    /// Idea の一言から Issue の下書きを作る。
    pub drafter: Arc<dyn IdeaDrafter>,
    /// 週の振り返りから、来週の判断に効く材料を選ぶ（#230）。
    pub picker: Arc<dyn WeeklyPicker>,
    /// 節目の報告の動画と画像を置くフォルダ。
    pub reports_dir: PathBuf,
    /// 報告のファイルの合計の上限（バイト）。
    pub reports_limit_bytes: u64,
    /// `ffprobe` と `ffmpeg` を動かす。
    pub media_runner: Arc<dyn CommandRunner>,
    /// 企画のアイコンの画像を置く場所。
    pub icons: IconStore,
    /// 企画ごとの GitHub Projects。Track の列を変えると、ここへ書く待ちを積む。設定のない企画は入れない。
    pub boards: HashMap<ProjectId, BoardRef>,
    /// 列の変更を GitHub Projects へ書く。
    pub board_writer: Arc<dyn BoardWriter>,
    /// GitHub Projects の Status と、Issue・PR・CI の変化を読む。
    pub board_reader: Arc<dyn BoardReader>,
    /// `false` なら看板に列を書かず、列を書く待ちを残す。「採用」ラベルだけを書くかは
    /// `Service::set_adopted_label_write` で決める。
    pub github_projects_write: bool,
    /// Vault で扱わないフォルダの名前（設定の `exclude_names`）。この名前の要素を通るパスは出さない。
    pub vault_exclude_names: Vec<String>,
    /// 開発に使う端末と、その印。新しい作業用のセッションは、印の立った端末で動かす。
    pub devices: Devices,
    /// GitHub の owner ごとの `gh` のアカウント（設定の `github_accounts`）。サービスの PC で起こす
    /// セッションに、紐づけ先の owner のアカウントを `GH_CONFIG_DIR` で渡す。
    pub gh_accounts: GhAccounts,
    /// ホストの観測口（#773）。起動の記録に使うので、組み立てのときに渡す。
    pub host: Arc<dyn HostObserver>,
    /// 待機の起動（`--standby`）か。保存先の写しの上で動くので、本番が持つ作業フォルダの守り（#90）を確かめも解きも
    /// しない。
    pub standby: bool,
}

pub(crate) struct Inner {
    pub(crate) store: Box<dyn DeckStore>,
    /// GitHub、Claude Code の順。GitHub Projects の設定があれば、3番目に足す。
    sources: Vec<SourceStatus>,
    board_fetch: board_sync::BoardFetch,
    /// 引き継ぎの途中の dot。
    pub(crate) handing_off: HashSet<CoordinatorId>,
    /// 子プロセスへの操作を行い終えた dot の承認待ち。
    performed_dot_writes: HashSet<AttentionId>,
    /// 看板のカードに出す、セッションが最後に動いた時刻の覚え。
    moved: moved::MovedMemo,
    /// スナップショットに出す、セッションごとの人に向けた最新の発言の覚え。
    said: said::SaidMemo,
    /// スナップショットに出す、セッションごとの手順の一覧の覚え。
    steps: steps::StepsMemo,
}

/// 出来事の購読。`backlog` を送ってから `live` を送る。重なりも抜けもない。
pub struct Subscription {
    pub backlog: Vec<EventEnvelope>,
    pub live: broadcast::Receiver<Arc<EventEnvelope>>,
}

pub struct Service {
    ideas: Mutex<IdeaStore>,
    issues: GitHubIssueWriter,
    /// Issue 化と下書きの反映は1件ずつにする（同じ Idea から2つ作らない）。
    promotion: Mutex<()>,
    /// Idea の保留と見送りは1件ずつ書く（同じ要求の二度押しで、Issue に同じコメントを2つ書かない）。
    /// `runtime` のロックより前に取る。
    triage: Mutex<()>,
    drafter: Arc<dyn IdeaDrafter>,
    /// 下書きは1件ずつ作る（`claude` を同時に何個も起動しない）。
    drafting: Mutex<()>,
    picker: Arc<dyn WeeklyPicker>,
    /// 来週の材料は1つずつ選ぶ（写しを見てから選ぶまでを1つずつにし、同じ週を2回選ばない）。
    picking: Mutex<()>,
    pub(crate) runtime: Mutex<Box<dyn AgentRuntime>>,
    /// `runtime` のロックのあと、`inner` のロックの前に取る。
    pub(crate) dots: Mutex<Dots>,
    pub(crate) dot_settings: DotSettings,
    /// dot が始めた・送った作業のセッション。ほかのロックを持ったまま取ってよい。
    pub(crate) dot_workers: Mutex<dot_workers::DotWorkers>,
    /// Todo の Track を dot に知らせた印（`todo_notice.rs`）。ほかのロックを持ったまま取ってよい。
    todo_notices: Mutex<todo_notice::TodoNotices>,
    /// PR が merge されたまま残った Track の覚え（`track_leftover.rs`、#808）。中でほかのロックを取らない。
    track_leftovers: Mutex<track_leftover::TrackLeftovers>,
    /// ホストの空きを待つ作業（`start_queue.rs`、#807）。ほかのロックを持ったまま取ってよい（`limit_stops` を持ったまま
    /// も取る）。これを持ったまま `limit_stops` は取らない。
    start_queue: Mutex<start_queue::StartQueue>,
    /// 動いているターンに届いた利用枠切れ（`limit_move.rs`、#683）。ほかのロックを持ったまま取ってよい。ただし
    /// `start_queue` とは順があり、`limit_stops`、`start_queue` の順に取る（逆順に取ると行き詰まる）。
    limit_stops: Mutex<limit_move::LimitStops>,
    /// 枠切れで止まり、枠が戻ったら続ける会話（`limit_resume.rs`、#1223）。ほかのロックを持ったまま取ってよい。
    limit_resumes: Mutex<limit_resume::LimitResumes>,
    /// 画面で保存した、役割ごとの既定のモデル（`role_models.rs`、#407）。使うたびに読む。
    role_models_file: PathBuf,
    /// 企画ごとの、同時に動かす作業の上限（`start_gate.rs`、#484）。使うたびに読む。ほかのロックを持ったまま取ってよい。
    start_policy: Mutex<start_gate::PolicyFile>,
    /// 作業を始めた・待った記録（`start_log.rs`、#484）。
    start_log_file: PathBuf,
    /// 聞かずに行った bot の書き込みの記録（`delegated_acts.rs`、#236）。
    delegated_acts_file: PathBuf,
    /// 始めるのを待っている作業の控え（`start_waits.rs`、#484）。ほかのロックを持ったまま取ってよい。
    start_waits: Mutex<start_waits::StartWaits>,
    /// 裏の作業が動いているセッション（`work_slots.rs`、#807）。ほかのロックを持ったまま取ってよい。
    background: Mutex<work_slots::BackgroundWork>,
    /// 開発の止まりの見張りの覚え（`stall_watch.rs`）。見張りだけが取る。持ったまま `inner` を取る。
    stall_watch: Mutex<stall_watch::StallWatch>,
    /// 費用の見張り（#229 の③、`cost_watch.rs`）の覚え。見張りだけが取る。持ったまま `inner` を取る。
    cost_watch: Mutex<cost_watch::CostWatch>,
    /// 表示の速さの見張り（#243、`perf_watch.rs`）の覚え。見張りだけが取り、持ったままほかのロックは取らない。
    perf_watch: Mutex<perf_watch::PerfWatch>,
    /// 1日の目安に届いて朝のまとめに回した判断待ち（#272、`attention_digest.rs`）。持ったままほかのロックは取らない。
    attention_digest: Mutex<attention_digest::AttentionDigest>,
    /// 注意予算の控えと監査の古いものを最後に片付けた時刻（#783、`pressure.rs`）。見回りだけが取る。
    pressure_pruned_at: Mutex<Option<Timestamp>>,
    /// 判断待ちを見た時刻と、数えた人の時間（#237・#254、`attention_seen.rs`）。持ったままほかのロックは取らない。
    attention_seen: Mutex<attention_seen::AttentionSeenLog>,
    /// 「材料が足りなかった」の印と差し戻しの記録（#226、`attention_feedback.rs`）。持ったままほかのロックは取らない。
    attention_feedback: Mutex<attention_feedback::AttentionFeedback>,
    /// まとめて送った答えと、答えの食い違いの記録（#270、`attention_groups.rs`）。持ったままほかのロックは取らない。
    attention_groups: Mutex<attention_groups::AttentionGroups>,
    /// 許可した保留のうち、まだ使っていないもの（#841）。持ったままほかのロックは取らない。
    held_permissions: Mutex<held_permission::HeldPermissions>,
    /// 期限の前の知らせを送った判断待ち（#268）。
    deadline_reminders: Mutex<attention_timeout::DeadlineReminders>,
    /// 取り残しの Track（作業中の列なのに作業が動いていない。`stall_watch.rs` が見張りのたびに置き、
    /// 看板のカードが読む）。ほかのロックを持ったまま取ってよく、これを持ったまま別のロックは取らない。
    left_tracks: Mutex<BTreeSet<TrackId>>,
    /// 失敗で終わったまま始め直されない作業の会話（#1450）。置く所とロックの決まりは `left_tracks` と同じ。
    failed_left: Mutex<BTreeSet<SessionId>>,
    /// 並列の作業のぶつかりの見張りの覚え（`overlap_watch.rs`）。見張りだけが取る。
    overlap_watch: Mutex<overlap_watch::OverlapWatch>,
    /// 区画の外を触り始めた Track の見張りの覚え（`lane_drift.rs`、#248）。見張りだけが取る。
    lane_drift: Mutex<lane_drift::LaneDrift>,
    /// Issue の本文から出す区画の見込みの覚え（`lane_plan.rs`、#309。看板のカードも読む）。ほかのロック
    /// を持ったまま取ってよく、これを持ったまま別のロックは取らない。
    lane_plan: Mutex<lane_plan::BodyPlans>,
    /// 判断の答え合わせの覚え（`calibration.rs`、#216）。
    calibration: Mutex<calibration::Calibration>,
    /// 週に1回の整合性の監査の覚え（`integrity_watch.rs`、#242 の③）。
    integrity_watch: Mutex<integrity_watch::IntegrityWatch>,
    pub(crate) inner: Mutex<Inner>,
    work_source: Arc<dyn WorkSource>,
    /// 前回、企画と作業の取得を終えた時刻。取得の間はロックを持ち、定期と要求の取得を重ねない。
    works_fetched_at: Mutex<Option<Timestamp>>,
    agent_source: Arc<dyn AgentSource>,
    transcripts: Arc<TranscriptReader>,
    pub(crate) clock: Arc<dyn Clock + Send + Sync>,
    /// 画面の表示時間の記録（`crate::perf`、#243）。
    pub(crate) perf: Mutex<crate::perf::PerfLog>,
    workspaces: WorkspaceResolver,
    pub(crate) devices: Devices,
    pub(crate) models: DefaultModels,
    host_names: Vec<String>,
    /// API のトークン。設定したときだけ `/v2/…` にトークンを求める。
    api_token: std::sync::OnceLock<crate::auth::ApiToken>,
    tailscale_identity: std::sync::OnceLock<crate::auth::TailscaleIdentity>,
    /// 画像と版の食い違いを防ぐため、書き込みと削除は `inner` のロックを持ったまま行う。
    icons: IconStore,
    /// アイコンの提案（`icon_suggest.rs`、#169）。設定しなければ、提案は断る。
    icon_suggest: std::sync::OnceLock<icon_suggest::IconSuggest>,
    /// 画面から足した企画（`project_registry.rs`、#419）。設定しなければ、足すのは断る。
    project_registry: std::sync::OnceLock<project_registry::ProjectRegistry>,
    /// 企画の GitHub Projects。dot の `gh` のアカウントを決めるのにも使う。
    pub(crate) boards: HashMap<ProjectId, BoardRef>,
    live: broadcast::Sender<Arc<EventEnvelope>>,
    rev: AtomicI64,
    /// 直前の取得で一覧にあった外のセッション。ほかのロックを持ったまま取ってよい。
    listed: Mutex<HashSet<SessionId>>,
    reports: ReportFiles,
    thread_posts: ThreadPostFiles,
    /// UI pick で貼った画像。
    pick_images: PickImageStore,
    /// 会話に添える画像。
    attachments: AttachmentStore,
    /// Deck の Vault（`<data_dir>/docs`）。
    vault: vault::VaultFiles,
    details: Mutex<HashMap<WorkRef, HeldDetail>>,
    /// 裏で詳細を取り直している作業。
    refreshing_details: Mutex<HashSet<WorkRef>>,
    board_writer: Arc<dyn BoardWriter>,
    board_reader: Arc<dyn BoardReader>,
    /// GitHub Projects への送信と取り込みは1つずつにする。ほかのロックより先に取る。
    board_sync: Mutex<()>,
    /// マージキュー。設定がなければ空のまま。
    merge_queue: std::sync::OnceLock<merge_queue::MergeQueue>,
    /// 変更（diff）を読んでよい場所と、リポジトリごとの起点。設定しなければ変更は読まない。
    diff_places: std::sync::OnceLock<diff::DiffPlaces>,
    /// チェックポイントを残す・戻す操作を、worktree（実体のパス）ごとに1つずつにする鍵（番号を順に付け、
    /// 戻している間に残さない。ほかの worktree の操作は待たせない）。誰も持っていない鍵は、次に取るときに
    /// 片付ける。ほかのロックを持たずに取る。
    checkpoint_writes: Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>,
    /// ファイルを戻している worktree（実体のパス）。この中を作業フォルダにするセッションには、戻し
    /// 終わるまでターンを始めさせない（`service/checkpoints.rs`）。`runtime` を持ったまま入れ、
    /// `runtime` を持ったまま見る。ほかのロックを持ったまま取ってよい。
    restoring: Mutex<HashSet<PathBuf>>,
    /// Codex の変更を取り込んでいる worktree。使い方は `restoring` と同じ（`service/codex_import.rs`）。
    importing: Mutex<HashSet<PathBuf>>,
    /// クラウド接続。config.json の `cloud_mcp` がなければ空のまま。
    cloud: std::sync::OnceLock<cloud::CloudAccess>,
    /// Slack の読み取り。config.json の `slack` がなければ空のまま。
    slack: std::sync::OnceLock<SlackAccess>,
    /// Deck 自身の不具合の出し先（`deck_reports.rs`、#796）。版のリポジトリが分からなければ空のまま。
    deck_reports: std::sync::OnceLock<DeckReports>,
    /// この起動を始めた時刻。起動の途中で開いた判断待ちを、前からの分と分けるのに使う（#1850）。
    pub(crate) started: Timestamp,
    /// 判断待ちの通知の設定（#355）。
    notifications: std::sync::OnceLock<Arc<crate::Notifications>>,
    /// おやすみモード（#412）の ON・OFF と終わる時刻。
    overnight: Mutex<overnight::Overnight>,
    /// 稼働状況を測るもの。設定しなければ、初めて要求されたときに本番のもので作る。
    host_monitor: std::sync::OnceLock<HostMonitor>,
    /// キューの書き込みと定期の処理を1つずつにする。`runtime` のあと、`inner` の前に取る（定期の
    /// 処理は `runtime` を取らない）。
    queue_lock: Mutex<()>,
    /// キューの処理が dot へ送る知らせ。`queue_lock` を放してから送る。
    queue_notes: Mutex<Vec<(CoordinatorId, RepoRef, String)>>,
    /// dot への知らせに付ける次の番号。
    pub(crate) next_dot_notice: AtomicU64,
    /// 作業セッションに知らせた PR の節目（`merge_queue/notices.rs`）。ほかのロックを持たずに取る。
    pr_notices: Mutex<merge_queue::NoticeMemory>,
    /// 失敗の記録（`merge_queue/incidents.rs`、#150）。
    incidents: Mutex<merge_queue::Incidents>,
    /// レビューの当たり外れの記録（`merge_queue/review_findings.rs`、#249）。
    review_findings: Mutex<merge_queue::ReviewFindings>,
    /// 実績の台帳（`run_outcomes.rs`、#247）。`inner` を持ったまま取る。
    run_outcomes: Mutex<run_outcomes::RunOutcomes>,
    /// 判断の控え（`decision_packs.rs`、#246）。`inner` を持ったまま取る。
    decision_packs: Mutex<decision_packs::DecisionPacks>,
    /// 作業の失敗が続いた Track（`track_attempts.rs`、#1052）。ほかのロックを持ったまま取ってよい。
    track_attempts: Mutex<track_attempts::TrackAttempts>,
    /// 作業の終わりの報告（`worker_report.rs`、#1224）。持ったままほかのロックは取らない。
    worker_reports: Mutex<worker_report::WorkerReports>,
    /// 検索の質の記録（`search_log.rs`、#218）。
    search_log: Mutex<search_log::SearchLog>,
    /// Idea と Track に付けた計測の契約（`measurement.rs`、#205）。
    measurements: Mutex<measurement::Measurements>,
    /// Idea の一括の判定（`idea_judgments.rs`、#163）。持ったままほかのロックは取らない。
    idea_judgments: Mutex<idea_judgments::IdeaJudgments>,
    /// 確度のしきい値と提案への答え（`idea_confidence.rs`、#203）。持ったままほかのロックは取らない。
    idea_confidence: Mutex<idea_confidence::IdeaConfidence>,
    /// 判定役と材料の取得元。設定しなければ、判定は使えない。
    idea_judging: std::sync::OnceLock<IdeaJudging>,
    /// main へ入れる前の材料（`release_candidate.rs`、#252）。設定しなければ使えない。
    release_desk: std::sync::OnceLock<ReleaseDesk>,
    /// 作業セッションの PR を読み直した覚え（`work_prs.rs`）。ほかのロックを持ったまま取ってよい。
    work_prs: Mutex<work_prs::WorkPrWatch>,
    /// CI の直しの止めどころ（`fix_loop.rs`）。設定しなければ既定のまま。
    fix_loop: std::sync::OnceLock<fix_loop::FixLoop>,
    /// 作業セッションに渡す AI の構成のプラグイン（`sessions.rs`）。設定しなければ渡さない。
    agent_plugins: std::sync::OnceLock<crate::AgentPlugins>,
    /// 書いた作業の節目と、まだ書いていない移動の理由（`tracks/progress.rs`）。持ったままほかのロックは取らない。
    track_progress: Mutex<tracks::ProgressMemory>,
    /// Track のスレッドに節目を書く間だけ持つ（`tracks/progress.rs`）。`runtime` と `inner` より先に取る。
    milestone_posting: Mutex<()>,
    /// `false` なら GitHub Projects へ書かない。
    github_projects_write: bool,
    /// 「採用」ラベルを書くか（`board_sync.rs`、#775）。設定しなければ `github_projects_write` と同じ。
    adopted_label_write: std::sync::OnceLock<bool>,
    /// GitHub の owner ごとの `gh` のアカウントと、名義の関門（`gh_gate.rs`、#306）。
    pub(crate) gh_accounts: gh_gate::SessionGh,
    /// Issue・PR・CI の変化を見つけて、まだ取り直していない。
    works_changed: AtomicBool,
    /// 順番待ちの発言を渡している途中（渡す処理の中から入り直さない）。
    delivering: AtomicBool,
    /// セッションの状態が変わってから、まだ順番待ちを渡そうとしていない。
    queue_dirty: AtomicBool,
    /// セッションごとの直前の途中経過の末尾。2つの途中経過にまたがる秘密の形を数える（#617）。
    delta_tails: Mutex<crate::redact::DeltaTails>,
    /// 企画が選んだハーネスを最後に読めた時刻（`harness.rs`、#296）。読めない判断待ちで「待つ」と
    /// 答えたあとに、読めるようになってからまた読めなくなったかを見分ける。ほかのロックを持ったまま
    /// 取ってよい。
    harness_readable: Mutex<HashMap<String, Timestamp>>,
    /// 読めないハーネスの判断待ちに「待つ」と答えた（取り下げを含む）時刻。企画・ハーネス・理由ごと
    /// （`harness.rs`、#296）。ほかのロックを持ったまま取ってよい。
    harness_waited: Mutex<HashMap<String, Timestamp>>,
    /// 企画ごとの Claude のアカウント（`claude_account.rs`、#646）。設定しなければ今までどおり。
    claude_accounts: std::sync::OnceLock<claude_account::AccountsUse>,
    /// アカウントごとの利用枠切れの記録（`claude_account/limits.rs`、#1223）。ほかのロックを持ったまま使ってよい。
    account_limits: std::sync::OnceLock<claude_account::limits::AccountLimits>,
    /// 作業セッションを許可待ちで止めずに進める企画（`work_autonomy.rs`、#810）。なければ今までどおり。
    work_autonomy: std::sync::OnceLock<work_autonomy::WorkAutonomySettings>,
    /// 企画のアカウントのログインを確かめた覚え（`claude_account.rs`）。ほかのロックを持ったまま取ってよい。
    account_checks: Mutex<claude_account::LoginMemory>,
    /// 順番待ちの発言を渡せなかった相手。ほかのロックを持ったまま取ってよい。
    queue_retry: Mutex<send_queue::QueueRetry>,
    /// ドレインの期限（unix 秒）。0 はドレインしていない（`service/drain.rs`）。
    drain_until: std::sync::atomic::AtomicI64,
    /// 版の切り替えの前の一時停止（`service/update_pause.rs`、#1237）。ほかのロックを持ったまま取ってよい。
    update_pause: Mutex<update_pause::UpdatePause>,
    /// 前に配った、待っている会話とそのわけ（`waiting.rs`）。
    shown_waits: Mutex<waiting::ShownWaits>,
    /// ドレインの間にためた発言の数（順番待ちの ID を分ける）。
    drain_held: std::sync::atomic::AtomicU64,
    /// `shutdown` の最中。止める途中の出来事は dot に知らせない（再起動後に失敗として知らせる）。
    pub(crate) stopping: AtomicBool,
    /// MCP の道具の返却の見積もり（`crate::mcp_usage`）。ほかのロックを持ったまま取ってよい。
    pub(crate) mcp_usage: crate::mcp_usage::McpUsage,
    /// MCP の窓口で呼ばれた道具の履歴（`crate::mcp_calls`、#244）。ほかのロックを持ったまま取ってよい。
    pub(crate) mcp_calls: crate::mcp_calls::McpCalls,
    /// Deck の側が使う MCP サーバーの一覧（`crate::mcp_servers`、#88）。
    pub(crate) mcp_servers: crate::mcp_servers::McpServers,
    /// 決めた時刻に Track を作る予定（`schedules.rs`、#843）。ほかのロックを持ったまま取ってよい。
    schedules: schedules::Schedules,
    /// Deck 内 bot の一時停止（#773）の実行時の覚えと口。
    pub(crate) bot: bot_control::BotRuntime,
    /// このサービスが始めたプレビュー（`preview.rs`、#102）。
    previews: preview::Previews,
    /// 作業場所で開くターミナル（`terminals.rs`、#170）。設定しなければ使えない。
    terminals: std::sync::OnceLock<Arc<terminals::Terminals>>,
    /// 作っているアプリの画面を開く道具（`screen.rs`、#1225）。
    screens: screen::Screens,
    /// 会話の記録から添付の本体を読む枠（[`sessions::CONCURRENT_BLOCK_READS`]）。
    block_reads: Arc<tokio::sync::Semaphore>,
    /// 待機の起動か（[`Deps::standby`]）。
    standby: bool,
    /// 前の起動が残した、まだいないと確かめていない Codex（`executor_guard.rs`、#90）。いちばん内側のロック。持った
    /// まま、ほかのロックを取らず、ファイルも見ない。
    executor_guards: Mutex<Vec<deck_store::NewExecutorBinding>>,
    /// 今の起動が起こした Codex（`executor_guard.rs`）。いちばん内側のロック。持ったまま、ほかを呼ばない。
    executors: Mutex<Vec<executor_guard::Held>>,
    /// Codex へ渡して、結果をまだ書いていない発言（`codex_messages.rs`）。いちばん内側のロック。
    codex_turns: Mutex<codex_messages::Turns>,
    /// 開く途中と送る途中の、Codex の確認（`approvals.rs`）。
    approvals: approvals::Approvals,
    /// Codex を始める口（`executor_start.rs`）。入れるまでは、設定がないのと同じ。
    codex: std::sync::OnceLock<crate::CodexPort>,
    codex_workshop: std::sync::OnceLock<Arc<dyn crate::codex_workshop::CodexWorkshop>>,
    /// Codex を始めている途中。写しを作る間は `runtime` を持たないので、同時の開始と片付けをこれで止める。
    /// 鍵の順は、これ → `runtime` → `inner`。
    codex_starting: Mutex<()>,
    /// 写しを消している途中（消す列どうしが重ならないように）。中身は、無視されるものを消せなかった会話。
    codex_tidying: Mutex<std::collections::BTreeSet<SessionId>>,
    /// worktree の変更を読む枠（[`CONCURRENT_DIFF_READS`]）。
    diff_reads: Arc<tokio::sync::Semaphore>,
    /// 起動して最初の状態にかかった時間を記録に出したか（[`state::Laps`]）。
    first_state_told: AtomicBool,
}

/// worktree の変更（`git diff`）を同時に読む数。
const CONCURRENT_DIFF_READS: usize = 2;

/// 要求による取得で、前回の取得からこの秒数がたつまでは取り直さない。
const REFRESH_MIN_SECS: i64 = 60;

/// 取得した作業の詳細。取得には `gh` を数回呼んで数秒かかるので持っておく。
struct HeldDetail {
    at: Timestamp,
    /// 取得したときに保存していた作業。定期の取得で変わっていたら、詳細も取り直す。
    stored: WorkSummary,
    detail: WorkDetail,
}

/// 再送の鍵と一緒に、順番待ちへ足す行。
enum QueuedRow {
    User(QueuedRecord),
    Bot(NewBotMessage),
}

/// 再送の鍵と一緒に保存する値。同じ鍵を別の要求に使ったら断るために、要求も持つ。
#[derive(Serialize, Deserialize)]
struct Remembered {
    request: String,
    response: serde_json::Value,
}

/// `message` は画面にそのまま出る。サーバのフォルダのパスや OS の生のエラー（`os error 2` など）は
/// 入れない（#375）。作る側で外すのが原則で、漏れたものはここで落とし、元の文はログに残す。
pub(crate) fn api_error(kind: ApiErrorKind, message: impl Into<String>) -> ApiError {
    let message = message.into();
    let shown = shown_message(&message);
    if shown != message {
        eprintln!("deck-service: 画面に出す前に詳細を落とした: {message}");
    }
    ApiError {
        hint: None,
        kind,
        message: shown,
        approval_kind: None,
    }
}

/// パスの代わりに出す語。
const PATH_SHOWN: &str = "（サービスの PC のフォルダ）";

/// 画面に出す文から、サーバのパスと OS の生のエラーを落とす。
pub(crate) fn shown_message(message: &str) -> String {
    without_paths(&without_os_errors(message))
}

/// ` (os error 2)` のような OS のエラー番号を落とす。
fn without_os_errors(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    let mut rest = message;
    while let Some(start) = rest.find("(os error ") {
        let after = &rest[start + "(os error ".len()..];
        let digits = after.chars().take_while(char::is_ascii_digit).count();
        if digits == 0 || !after[digits..].starts_with(')') {
            out.push_str(&rest[..start + 1]);
            rest = &rest[start + 1..];
            continue;
        }
        out.push_str(rest[..start].trim_end_matches(' '));
        rest = &after[digits + 1..];
    }
    out.push_str(rest);
    out
}

/// `/home/…` や `~/…` のような、フォルダを2段以上たどる絶対パスを [`PATH_SHOWN`] に替える。
/// URL（`https://…`）や `owner/name` は残す。
fn without_paths(message: &str) -> String {
    fn ends(c: char) -> bool {
        c.is_whitespace() || !c.is_ascii() || "\"'(),:;<>[]{}`".contains(c)
    }
    let chars: Vec<(usize, char)> = message.char_indices().collect();
    let mut out = String::with_capacity(message.len());
    let mut i = 0;
    while i < chars.len() {
        let (at, c) = chars[i];
        let before = i.checked_sub(1).map(|j| chars[j].1);
        let starts = match c {
            '/' => true,
            '~' => chars.get(i + 1).is_some_and(|&(_, next)| next == '/'),
            _ => false,
        };
        let opens =
            before.is_none_or(|b| b.is_whitespace() || !b.is_ascii() || "\"'([{<=".contains(b));
        if starts && opens {
            let end = chars[i..]
                .iter()
                .position(|&(_, c)| ends(c))
                .map_or(chars.len(), |n| i + n);
            let token = &message[at..chars.get(end).map_or(message.len(), |&(e, _)| e)];
            let slashes = token.matches('/').count();
            let named = !token.trim_matches(|c| c == '/' || c == '~').is_empty();
            if slashes >= 2 && named && !token.starts_with("//") {
                out.push_str(PATH_SHOWN);
                i = end;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

pub(crate) fn not_found(what: impl std::fmt::Display) -> ApiError {
    api_error(ApiErrorKind::NotFound, format!("{what} は見つからない"))
}

pub(crate) fn invalid(message: impl Into<String>) -> ApiError {
    api_error(ApiErrorKind::Invalid, message)
}

fn conflict(message: impl Into<String>) -> ApiError {
    api_error(ApiErrorKind::Conflict, message)
}

pub(crate) fn internal(error: impl std::fmt::Display) -> ApiError {
    api_error(ApiErrorKind::Internal, error.to_string())
}

/// 外部のセッションは呼ぶ前に断るので、ここの `NotOwned` はプロセスがもうない場合になる。
pub(crate) fn agent_error(error: AgentError) -> ApiError {
    let kind = match &error {
        AgentError::NotOwned(_)
        | AgentError::Exited { .. }
        | AgentError::UnknownRequest(_)
        // 子孫の停止を確認できるまで枠を渡さない：今の状態と食い違うので Conflict。
        | AgentError::DescendantsRunning
        | AgentError::NotReaped
        | AgentError::InputStuck
        | AgentError::NoSlot
        | AgentError::SlotHeldIdle(_)
        | AgentError::CodexDisabled
        | AgentError::Fenced(_) => ApiErrorKind::Conflict,
        // 送ったかもしれないので、送り直してよい失敗にしない（#773）。
        AgentError::DeliveryUnknown | AgentError::BotWorkUnrecorded(_) => ApiErrorKind::Internal,
        AgentError::Spawn(_)
        | AgentError::LaunchedThenFailed { .. }
        | AgentError::Io(_)
        | AgentError::Protocol(_)
        | AgentError::Draft(_)
        | AgentError::Review(_)
        | AgentError::ReviewSkipped(_) => ApiErrorKind::Upstream,
        AgentError::EditRefused(_) => ApiErrorKind::Invalid,
    };
    let failed = api_error(kind, error.to_string());
    match error {
        AgentError::Fenced(FencedWhy::Reclaiming) => failed
            .with_hint(ApiErrorHint::RetryLater)
            .with_approval_kind(deck_api::approval_kinds::RECLAIMING),
        AgentError::DeliveryUnknown => {
            failed.with_approval_kind(deck_api::approval_kinds::DELIVERY_UNKNOWN)
        }
        AgentError::NoSlot => failed
            .with_hint(ApiErrorHint::RetryLater)
            .with_approval_kind(deck_api::approval_kinds::NO_SLOT),
        AgentError::SlotHeldIdle(_) => {
            failed.with_approval_kind(deck_api::approval_kinds::SLOT_HELD_IDLE)
        }
        _ => failed,
    }
}

pub(crate) fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn upstream(error: SourceError) -> ApiError {
    api_error(ApiErrorKind::Upstream, error.to_string())
}

/// Deck が持っているセッション。プロセスを止めてあるものも含む。
fn held_sessions(runtime: &dyn AgentRuntime) -> Vec<SessionId> {
    let mut held = runtime.live_sessions();
    held.extend(runtime.parked_sessions());
    held
}

fn is_ended(state: SessionState) -> bool {
    matches!(state, SessionState::Done | SessionState::Failed)
}

fn page_limit(limit: u32) -> Result<u32, ApiError> {
    if limit == 0 {
        return Err(invalid("limit は1以上にする"));
    }
    Ok(limit.min(MAX_PAGE))
}

fn check_target(inner: &Inner, target: &BindingTarget) -> Result<(), ApiError> {
    let state = inner.store.state()?;
    let known = match target {
        BindingTarget::Project(id) => state.projects.iter().any(|p| &p.id == id),
        BindingTarget::Work(work) => state.works.iter().any(|w| &w.work == work),
        BindingTarget::Track(id) => state.tracks.iter().any(|t| &t.id == id),
    };
    if known {
        Ok(())
    } else {
        Err(api_error(
            ApiErrorKind::NotFound,
            "紐づけ先の企画・作業は見つからない",
        ))
    }
}

fn stored_project(inner: &Inner, id: &ProjectId) -> Result<ProjectSummary, ApiError> {
    inner
        .store
        .state()?
        .projects
        .into_iter()
        .find(|p| &p.id == id)
        .ok_or_else(|| not_found(format!("企画 {id}")))
}

/// 書類のパスが、企画の中を指す相対パスかを確かめる。dot の入力は LLM が作るので、書類をつなぐ
/// 要求はサービスの境界でここを通す。
///
/// 許すのは `/` で区切った相対パスだけにする。ここは文字列しか見ないので、書類を読む処理を足すときは、
/// symlink を解いた実際のパスが企画の中にあるかを、読む側でも確かめる。
pub(crate) fn check_doc_path(path: &str) -> Result<(), ApiError> {
    let drive = matches!(path.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic());
    // `%2e%2e` のような URL エンコードは、展開して読むと外を指しうる。
    let encoded = path
        .as_bytes()
        .windows(3)
        .any(|w| w[0] == b'%' && w[1].is_ascii_hexdigit() && w[2].is_ascii_hexdigit());
    let inside = !drive
        && !encoded
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && path
            .split('/')
            .all(|part| !matches!(part.trim(), "" | "." | ".."));
    if !inside {
        return Err(invalid(format!(
            "書類のパスは `/` 区切りの相対パスにする（空・`.`・`..` の要素、`\\`、ドライブ指定、制御文字、URL エンコードは使えない）: {path:?}"
        )));
    }
    Ok(())
}

/// 記録する出来事に、`freshness` の判定し直しと全体の流れの行を足す。
fn batch(
    inner: &Inner,
    at: Timestamp,
    events: Vec<DeckEvent>,
) -> Result<Vec<DeckEvent>, StoreError> {
    let mut batch = Vec::new();
    // 作業と Track の行を作るときだけ、1回読む。記録する前なので、どの出来事から見ても同じ。
    let compared = |event: &DeckEvent| {
        matches!(
            event,
            DeckEvent::TrackUpdated(_) | DeckEvent::WorkUpdated(_)
        )
    };
    let state = match events.iter().any(compared) {
        true => Some(inner.store.state()?),
        false => None,
    };
    let before = state.as_ref().map(work_column::Before::of);
    for mut event in events {
        if let DeckEvent::SessionUpdated(session) = &mut event {
            session.freshness = Freshness::classify(session.observed.as_ref().map(|o| o.at), at);
        }
        let mut timeline = Vec::new();
        if let Some(before) = &before {
            timeline.extend(work_column::moved_line(before, at, &event));
            if let DeckEvent::WorkUpdated(work) = &event {
                timeline.extend(pr_line(before, at, work));
            }
        }
        timeline.extend(timeline_of(inner, at, &event)?);
        batch.push(event);
        batch.extend(timeline.into_iter().map(DeckEvent::TimelineAppended));
    }
    Ok(batch)
}

/// 作業の PR が作られたか、merge された行。
fn pr_line(
    before: &work_column::Before<'_>,
    at: Timestamp,
    work: &WorkSummary,
) -> Option<TimelineEntry> {
    let old = before.fetched(&work.work)?.pr.as_ref();
    let pr = work.pr.as_ref()?;
    let (kind, what) = match pr.state {
        PrState::Merged if old.map(|old| old.state) != Some(PrState::Merged) => {
            (TimelineKind::PrMerged, " merge された")
        }
        PrState::Open | PrState::Draft | PrState::Closed
            if old.map(|old| old.number) != Some(pr.number) =>
        {
            (TimelineKind::PrOpened, "作られた")
        }
        _ => return None,
    };
    // `rev` と `at` は保存が上書きする。
    Some(TimelineEntry {
        rev: Rev(0),
        at,
        kind,
        summary: format!("「{}」の PR #{} が{what}", work.title, pr.number),
        work: Some(work.work.clone()),
        session: None,
    })
}

/// 出来事から、全体の流れに足す行を作る。当てはめる前の状態と比べる。列の移動の行は
/// [`work_column::moved_line`]、作業の PR の行は [`pr_line`] が作る。
fn timeline_of(
    inner: &Inner,
    at: Timestamp,
    event: &DeckEvent,
) -> Result<Vec<TimelineEntry>, StoreError> {
    let mut lines = Vec::new();
    // `rev` と `at` は保存が上書きする。
    let line = |kind, summary, work, session| TimelineEntry {
        rev: Rev(0),
        at,
        kind,
        summary,
        work,
        session,
    };
    match event {
        DeckEvent::SessionUpdated(session) if matches!(session.ownership, Ownership::Owned(_)) => {
            let state = inner.store.state()?;
            let before = state.sessions.iter().find(|s| s.id == session.id);
            let name = session.name.clone().unwrap_or_else(|| session.id.0.clone());
            let id = Some(session.id.clone());
            match before {
                None => lines.push(line(
                    TimelineKind::SessionStarted,
                    format!("セッション {name} を始めた"),
                    None,
                    id,
                )),
                Some(before) if !is_ended(before.state) && is_ended(session.state) => {
                    lines.push(line(
                        TimelineKind::SessionEnded,
                        format!("セッション {name} が終わった"),
                        None,
                        id,
                    ))
                }
                Some(_) => {}
            }
        }
        // リスクの段階の設定で Deck が答えるものは、開いた行を出さず、答えた行に段階と道具を書く。
        DeckEvent::AttentionOpened(item) if !item.is_by_policy() => lines.push(line(
            TimelineKind::AttentionOpened,
            format!("判断待ち: {}", item.ask),
            item.work.clone(),
            item.session.clone(),
        )),
        DeckEvent::AttentionResolved(resolved) if resolved.status == AttentionStatus::Answered => {
            let item = inner.store.attention(&resolved.id)?;
            let summary = if item.is_by_policy() {
                policy_summary(&item, resolved.answer.as_ref())
            } else {
                format!("回答した: {}", item.ask)
            };
            lines.push(line(
                TimelineKind::AttentionAnswered,
                summary,
                item.work,
                item.session,
            ));
        }
        _ => {}
    }
    Ok(lines)
}

/// リスクの段階の設定で Deck が答えた権限の確認の、全体の流れの1行（監査のため、段階と道具を書く）。
fn policy_summary(item: &AttentionItem, answer: Option<&AttentionAnswer>) -> String {
    let verb = match answer {
        Some(AttentionAnswer::Deny(_)) => "自動で拒否した",
        _ => "自動で許可した",
    };
    let tool = item
        .permission
        .as_ref()
        .map_or("?", |permission| permission.tool_name.as_str());
    if held_permission::answered_by_held(item) {
        return match answer {
            Some(AttentionAnswer::Deny(_)) => format!("保留中なので断った: {tool}"),
            _ => format!("保留のときの答えで許可した: {tool}"),
        };
    }
    let tier = item.risk.map_or("段階なし", RiskTier::label);
    format!("{verb}: {tool}（{tier}、risk_policy）")
}

impl Service {
    /// 起動する。前の実行が持っていた子プロセスはもうないので、そのセッションは未確認に戻し、
    /// 答えられなくなった権限の確認は閉じる。
    pub fn new(mut deps: Deps) -> Result<Self, StoreError> {
        traces::interrupt_leftover_spans(deps.store.as_mut());
        let data_dir = deps
            .reports_dir
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| deps.reports_dir.clone());
        let at_start = deps.store.state()?;
        let rev = at_start.rev;
        let status = |source| SourceStatus {
            source,
            state: FetchState::NotFetched,
            last_success_at: None,
            message: None,
            held_writes: None,
        };
        let mut sources = vec![status(SourceKind::GitHub), status(SourceKind::ClaudeCode)];
        if !deps.boards.is_empty() {
            let held = deps.store.outbox()?.len();
            sources.push(SourceStatus {
                held_writes: (!deps.github_projects_write).then(|| board_sync::count(held)),
                ..status(SourceKind::GitHubProjects)
            });
        }
        let started = deps.clock.now();
        let clock = deps.clock.clone();
        let schedules = schedules::Schedules::open(
            data_dir.join(schedules::SCHEDULES_FILE),
            deps.devices.service_host().clone(),
        );
        let service = Self {
            ideas: Mutex::new(deps.ideas),
            issues: deps.issues,
            promotion: Mutex::default(),
            triage: Mutex::default(),
            drafter: deps.drafter,
            drafting: Mutex::default(),
            picker: deps.picker,
            picking: Mutex::default(),
            runtime: Mutex::new(deps.runtime),
            dots: Mutex::default(),
            dot_workers: Mutex::new(dot_workers::DotWorkers::open(&deps.dots.dir)),
            todo_notices: Mutex::new(todo_notice::TodoNotices::open(&deps.dots.dir)),
            track_leftovers: Mutex::new(track_leftover::TrackLeftovers::open(&deps.dots.dir)),
            start_queue: Mutex::new(start_queue::StartQueue::open(&deps.dots.dir)),
            limit_stops: Default::default(),
            limit_resumes: Mutex::new(limit_resume::LimitResumes::open(
                data_dir.join(limit_resume::LIMIT_STOPS_FILE),
                data_dir.join(limit_resume::LIMIT_RESUME_FILE),
            )),
            role_models_file: data_dir.join(role_models::ROLE_MODELS_FILE),
            start_policy: Mutex::new(start_gate::PolicyFile::new(
                data_dir.join(start_gate::START_POLICY_FILE),
            )),
            start_log_file: data_dir.join(start_log::START_LOG_FILE),
            delegated_acts_file: data_dir.join(delegated_acts::DELEGATED_ACTS_FILE),
            start_waits: Mutex::new(start_waits::StartWaits::open(
                data_dir.join(start_waits::START_WAITS_FILE),
            )),
            background: Mutex::default(),
            stall_watch: Mutex::new(stall_watch::StallWatch::open(&deps.dots.dir)),
            cost_watch: Mutex::new(cost_watch::CostWatch::open(&deps.dots.dir)),
            perf_watch: Mutex::new(perf_watch::PerfWatch::open(&deps.dots.dir)),
            attention_digest: Mutex::new(attention_digest::AttentionDigest::open(&deps.dots.dir)),
            pressure_pruned_at: Mutex::default(),
            attention_seen: Mutex::new(attention_seen::AttentionSeenLog::open(&deps.dots.dir)),
            attention_groups: Mutex::new(attention_groups::AttentionGroups::open(&deps.dots.dir)),
            held_permissions: Mutex::new(held_permission::HeldPermissions::open(&deps.dots.dir)),
            deadline_reminders: Mutex::new(attention_timeout::DeadlineReminders::open(
                &deps.dots.dir,
            )),
            left_tracks: Mutex::new(BTreeSet::new()),
            failed_left: Mutex::new(BTreeSet::new()),
            overlap_watch: Mutex::new(overlap_watch::OverlapWatch::open(&deps.dots.dir)),
            lane_drift: Mutex::new(lane_drift::LaneDrift::open(&deps.dots.dir)),
            lane_plan: Mutex::new(lane_plan::BodyPlans::default()),
            calibration: Mutex::new(calibration::Calibration::open(&deps.dots.dir)),
            integrity_watch: Mutex::new(integrity_watch::IntegrityWatch::open(
                &deps.dots.dir,
                data_dir.join("deck.sqlite3"),
            )),
            dot_settings: deps.dots,
            inner: Mutex::new(Inner {
                store: deps.store,
                sources,
                board_fetch: board_sync::BoardFetch::default(),
                handing_off: HashSet::new(),
                performed_dot_writes: HashSet::new(),
                moved: moved::MovedMemo::default(),
                said: said::SaidMemo::default(),
                steps: steps::StepsMemo::default(),
            }),
            work_source: deps.work_source,
            works_fetched_at: Mutex::new(None),
            agent_source: deps.agent_source,
            transcripts: deps.transcripts,
            clock: deps.clock,
            workspaces: deps.workspaces,
            devices: deps.devices.timed(clock),
            models: deps.models,
            host_names: deps.host_names,
            api_token: std::sync::OnceLock::new(),
            tailscale_identity: std::sync::OnceLock::new(),
            icons: deps.icons,
            icon_suggest: std::sync::OnceLock::new(),
            project_registry: std::sync::OnceLock::new(),
            boards: deps.boards,
            live: broadcast::channel(LIVE_BUFFER).0,
            rev: AtomicI64::new(rev.0),
            listed: Mutex::default(),
            thread_posts: ThreadPostFiles::new(&data_dir),
            pick_images: PickImageStore::new(data_dir.join("ui-picks")),
            attachments: AttachmentStore::new(data_dir.join("attachments")),
            vault: vault::VaultFiles::new(data_dir.join("docs"), deps.vault_exclude_names),
            // スレッドの投稿のファイルも、報告の上限に一緒に数える。
            reports: ReportFiles::new(
                deps.reports_dir,
                deps.reports_limit_bytes,
                deps.media_runner,
            )
            .counting(data_dir.join("thread-posts")),
            details: Mutex::default(),
            refreshing_details: Mutex::default(),
            board_writer: deps.board_writer,
            board_reader: deps.board_reader,
            board_sync: Mutex::default(),
            merge_queue: std::sync::OnceLock::new(),
            diff_places: std::sync::OnceLock::new(),
            checkpoint_writes: Mutex::default(),
            restoring: Mutex::default(),
            importing: Mutex::default(),
            cloud: std::sync::OnceLock::new(),
            slack: std::sync::OnceLock::new(),
            deck_reports: std::sync::OnceLock::new(),
            started,
            notifications: std::sync::OnceLock::new(),
            overnight: Mutex::default(),
            host_monitor: std::sync::OnceLock::new(),
            queue_lock: Mutex::default(),
            queue_notes: Mutex::default(),
            next_dot_notice: AtomicU64::new(1),
            work_prs: Mutex::default(),
            pr_notices: Mutex::new(merge_queue::NoticeMemory::open(
                data_dir.join(merge_queue::NOTICES_FILE),
                started.unix_secs(),
            )),
            incidents: Mutex::new(merge_queue::Incidents::open(
                data_dir.join(merge_queue::INCIDENTS_FILE),
            )),
            perf: Mutex::new(crate::perf::PerfLog::open(
                data_dir.join(crate::perf::PERF_FILE),
                started,
            )),
            review_findings: Mutex::new(merge_queue::ReviewFindings::open(
                data_dir.join(merge_queue::REVIEW_FINDINGS_FILE),
            )),
            decision_packs: Mutex::new(decision_packs::DecisionPacks::open(
                data_dir.join(decision_packs::DECISION_PACKS_FILE),
            )),
            run_outcomes: Mutex::new(run_outcomes::RunOutcomes::open(
                data_dir.join(run_outcomes::RUN_OUTCOMES_FILE),
                &at_start,
                started,
            )),
            track_attempts: Mutex::new(track_attempts::TrackAttempts::open(
                data_dir.join(track_attempts::TRACK_ATTEMPTS_FILE),
            )),
            worker_reports: Mutex::new(worker_report::WorkerReports::open(
                data_dir.join(worker_report::WORKER_REPORTS_FILE),
            )),
            search_log: Mutex::new(search_log::SearchLog::open(
                data_dir.join(search_log::SEARCH_LOG_FILE),
                started,
            )),
            measurements: Mutex::new(measurement::Measurements::open(
                data_dir.join(measurement::MEASUREMENT_FILE),
            )),
            attention_feedback: Mutex::new(attention_feedback::AttentionFeedback::open(
                data_dir.join(attention_feedback::ATTENTION_FEEDBACK_FILE),
                started,
            )),
            idea_judgments: Mutex::new(idea_judgments::IdeaJudgments::open(
                data_dir.join(idea_judgments::IDEA_JUDGMENTS_FILE),
            )),
            idea_confidence: Mutex::new(idea_confidence::IdeaConfidence::open(
                data_dir.join(idea_confidence::IDEA_CONFIDENCE_FILE),
            )),
            idea_judging: std::sync::OnceLock::new(),
            release_desk: std::sync::OnceLock::new(),
            fix_loop: std::sync::OnceLock::new(),
            agent_plugins: std::sync::OnceLock::new(),
            track_progress: Mutex::default(),
            milestone_posting: Mutex::default(),
            github_projects_write: deps.github_projects_write,
            adopted_label_write: std::sync::OnceLock::new(),
            gh_accounts: gh_gate::SessionGh::new(deps.gh_accounts),
            works_changed: AtomicBool::new(false),
            delivering: AtomicBool::new(false),
            queue_dirty: AtomicBool::new(true),
            delta_tails: Mutex::default(),
            harness_readable: Mutex::default(),
            harness_waited: Mutex::default(),
            claude_accounts: Default::default(),
            account_limits: Default::default(),
            work_autonomy: Default::default(),
            account_checks: Mutex::default(),
            queue_retry: Mutex::default(),
            drain_until: std::sync::atomic::AtomicI64::new(0),
            update_pause: Default::default(),
            shown_waits: Default::default(),
            drain_held: std::sync::atomic::AtomicU64::new(0),
            stopping: AtomicBool::new(false),
            mcp_usage: crate::mcp_usage::McpUsage::new(started),
            mcp_calls: crate::mcp_calls::McpCalls::open(
                data_dir.join(crate::mcp_calls::MCP_CALLS_FILE),
            ),
            mcp_servers: crate::mcp_servers::McpServers::open(
                data_dir.join(crate::mcp_servers::MCP_SERVERS_FILE),
            ),
            schedules,
            previews: Default::default(),
            terminals: Default::default(),
            screens: Default::default(),
            diff_reads: Arc::new(tokio::sync::Semaphore::new(CONCURRENT_DIFF_READS)),
            first_state_told: AtomicBool::new(false),
            bot: Default::default(),
            standby: deps.standby,
            codex_workshop: std::sync::OnceLock::new(),
            codex_starting: Mutex::default(),
            codex_tidying: Mutex::default(),
            executor_guards: Mutex::default(),
            executors: Mutex::default(),
            codex_turns: Mutex::default(),
            approvals: Default::default(),
            codex: std::sync::OnceLock::new(),
            block_reads: Arc::new(tokio::sync::Semaphore::new(
                sessions::CONCURRENT_BLOCK_READS,
            )),
        };
        // 停止の状態を復元してから、プロセスの整理と統括 bot の起動に進む（復元できなければ起動しない）。
        *lock(&service.bot.host) = deps.host;
        service.bot_open()?;
        lock(&service.runtime).set_start_permit(service.bot.gate.clone());
        service.settle_old_lane_waits()?;
        service.open_executor_guards()?;
        service.forget_owned_processes()?;
        service.forget_approval_sends()?;
        service.open_bot_outbox()?;
        service.open_coordinators()?;
        service.fail_interrupted_drafts();
        Ok(service)
    }

    fn forget_owned_processes(&self) -> Result<(), StoreError> {
        let now = self.clock.now();
        // bot 一時停止（#773 §5）：フェンスが閉じている間は、古い確認は失効で閉じるが、新しい「作業を再開するか」
        // の判断待ちは出さない（復元した停止状態で見る。`bot_open` が先に済んでいる）。
        let may_ask = self.bot_running();
        let mut inner = lock(&self.inner);
        let state = inner.store.state()?;
        let mut asked: Vec<SessionId> = Vec::new();
        let bot_origins = restart_permission::bot_origin_ids(
            inner
                .store
                .bot_docs(deck_store::BotTable::SessionOrigins)
                .unwrap_or_default(),
        );
        for item in state.open_attention {
            // 確認を出したプロセスがなくなり答えられないので、失効で閉じ、再開の判断待ちを出す
            // （`restart_permission.rs`）。ふつうの停止では `shutdown` が先に済ませているので、ここに
            // 残るのは落ちたときのもの。
            if !restart_permission::lost_on_restart(&item) {
                continue;
            }
            // 抑えるのは bot 所有のセッション（保存した役割が統括 bot）だけ。利用者の手動セッションは、停止中でも
            // 再開の判断待ちを出す。
            let reissue = item.session.as_ref().is_some_and(|id| {
                state.sessions.iter().any(|s| {
                    &s.id == id
                        && !is_ended(s.state)
                        && s.provider != Provider::Codex
                        && (may_ask || !restart_permission::is_bot_owned(s, &bot_origins))
                })
            });
            self.supersede_lost_permission(&mut inner, now, &item, reissue)?;
            if reissue && let Some(session) = item.session {
                asked.push(session);
            }
        }
        for mut session in state.sessions {
            let owned = matches!(session.ownership, Ownership::Owned(_));
            if owned && session.provider == Provider::Codex {
                let guarded = self.guards_session(&session.id);
                if let Some(session) = executor_guard::left_codex(session, guarded, now) {
                    self.record(&mut inner, now, DeckEvent::SessionUpdated(session))?;
                }
                continue;
            }
            if owned && !is_ended(session.state) && session.state != SessionState::Unknown {
                // ふつうの停止なら止めるときに「不明」にしてあるので、ここに来るのは落ちたとき。止める
                // ときの記録がないので、作業セッションの再起動のあとの扱いはここで決める（#491）。
                if session.role == Some(SessionRole::Work) {
                    let (action, why) = if asked.contains(&session.id) {
                        (
                            RestartAction::AskedUser,
                            restart_record::reason::CRASHED_ASKED,
                        )
                    } else {
                        (RestartAction::Left, restart_record::reason::CRASHED)
                    };
                    restart_record::handled(&mut session, now, action, why);
                }
                session.state = SessionState::Unknown;
                session.observed = None;
                self.record(&mut inner, now, DeckEvent::SessionUpdated(session))?;
            }
        }
        Ok(())
    }

    /// `Host` に許す名前。
    pub(crate) fn host_names(&self) -> &[String] {
        &self.host_names
    }

    /// API（`/v2/…`）にトークンを求める。1回だけ設定できる。
    pub fn enable_api_token(&self, token: crate::auth::ApiToken) -> Result<(), String> {
        self.api_token
            .set(token)
            .map_err(|_| "API のトークンはもう設定してある".to_string())
    }

    /// 設定したトークン。`None` なら認証はない。
    pub(crate) fn api_token(&self) -> Option<&crate::auth::ApiToken> {
        self.api_token.get()
    }

    /// Tailscale Serve の利用者の見出しでも API を通す（#148）。トークンを設定したときだけ意味があり、
    /// 見出しを信じるのは相手が確かに loopback のときだけ（[`crate::auth::TailscaleIdentity::allows`]）。
    /// 1回だけ設定できる。
    pub fn enable_tailscale_identity(
        &self,
        identity: crate::auth::TailscaleIdentity,
    ) -> Result<(), String> {
        self.tailscale_identity
            .set(identity)
            .map_err(|_| "Tailscale の利用者の見出しの設定はもうしてある".to_string())
    }

    /// 見出しで通す利用者。`None` なら見出しは見ない。
    pub(crate) fn tailscale_identity(&self) -> Option<&crate::auth::TailscaleIdentity> {
        self.tailscale_identity.get()
    }

    /// 出さないセッションか。観測しているだけのもののうち、除く範囲の作業フォルダのもの。
    /// 前の版や前の設定で保存したものも、ここで隠す。
    ///
    /// 記録が消えると、途中で除く範囲へ移ったかを確かめられない。そのため、記録がなく直前の取得の
    /// 一覧にもないものは、保存に残っていても出さない。
    fn hidden(&self, session: &AgentSession) -> bool {
        !self.hidden_among([session]).is_empty()
    }

    /// 出さないセッションの ID。記録のフォルダを読むのが1回で済むように、まとめて判定する。
    fn hidden_among<'a>(
        &self,
        sessions: impl IntoIterator<Item = &'a AgentSession>,
    ) -> HashSet<SessionId> {
        let external: Vec<(&SessionId, Option<&str>)> = sessions
            .into_iter()
            .filter(|s| matches!(s.ownership, Ownership::External(_)))
            .map(|s| (&s.id, s.cwd.as_deref()))
            .collect();
        let verdicts = self.transcripts.visibility(&external);
        let listed = lock(&self.listed);
        external
            .iter()
            .zip(verdicts)
            .filter(|((id, _), verdict)| match verdict {
                Visibility::Hidden => true,
                Visibility::Unrecorded => !listed.contains(*id),
                Visibility::Recorded => false,
            })
            .map(|((id, _), _)| (*id).clone())
            .collect()
    }

    fn hidden_ids(&self, state: &StoredState) -> HashSet<SessionId> {
        self.hidden_among(&state.sessions)
    }

    /// 出さないセッションは、ないものとして扱う。
    fn find_session(&self, inner: &Inner, id: &SessionId) -> Result<AgentSession, ApiError> {
        inner
            .store
            .state()?
            .sessions
            .into_iter()
            .find(|s| &s.id == id && !self.hidden(s))
            .ok_or_else(|| not_found(id))
    }

    /// 出さないセッションの出来事か。
    fn hidden_event(&self, event: &DeckEvent, hidden: &HashSet<SessionId>) -> bool {
        let session = match event {
            // 出来事の中の作業フォルダは古いことがあるので、今の判定も見る。
            DeckEvent::SessionUpdated(session) => {
                return hidden.contains(&session.id) || self.hidden(session);
            }
            DeckEvent::BindingAdded(binding) | DeckEvent::BindingRemoved(binding) => {
                Some(&binding.session)
            }
            DeckEvent::MessageAppended(message) => Some(&message.session),
            DeckEvent::MessageDelta(delta) => Some(&delta.session),
            DeckEvent::TurnFinished(turn) => Some(&turn.session),
            DeckEvent::AttentionOpened(item) => item.session.as_ref(),
            DeckEvent::TimelineAppended(entry) => entry.session.as_ref(),
            DeckEvent::ProjectUpdated(_)
            | DeckEvent::WorkUpdated(_)
            | DeckEvent::TrackUpdated(_)
            | DeckEvent::DotApprovalUpdated(_)
            | DeckEvent::AttentionResolved(_)
            | DeckEvent::ReportPosted(_)
            | DeckEvent::Gap(_)
            | DeckEvent::IdeaIssueSettingUpdated(_)
            | DeckEvent::MergeQueueUpdated(_)
            | DeckEvent::PrReviewUpdated(_)
            | DeckEvent::SourceUpdated(_) => None,
            DeckEvent::AgentSettingsUpdated(settings) => session_of(&settings.target),
            DeckEvent::ThreadSessionStarted(started) => Some(&started.session),
            DeckEvent::ThreadCreated(_)
            | DeckEvent::ThreadPostAdded(_)
            | DeckEvent::ThreadPostDraftUpdated(_) => None,
        };
        session.is_some_and(|id| hidden.contains(id))
    }

    /// 今の版番号。
    pub fn rev(&self) -> Rev {
        Rev(self.rev.load(Ordering::SeqCst))
    }

    /// 出来事を1件記録して配る。全体の流れの行も、同じトランザクションで足す。
    pub(crate) fn record(
        &self,
        inner: &mut Inner,
        at: Timestamp,
        event: DeckEvent,
    ) -> Result<(), StoreError> {
        self.record_all(inner, at, vec![event])
    }

    /// 出来事を1つのトランザクションで記録して配る。どれかを記録できなければ、どれも記録しない。
    /// 出来事がなければ何もしない。
    pub(crate) fn record_all(
        &self,
        inner: &mut Inner,
        at: Timestamp,
        events: Vec<DeckEvent>,
    ) -> Result<(), StoreError> {
        self.record_all_enrolling(inner, at, events, None)
    }

    /// [`Service::record_all`] に、新規 Open の登録（#246、`dot_ask` の新規質問だけ）を添えたもの。
    pub(crate) fn record_all_enrolling(
        &self,
        inner: &mut Inner,
        at: Timestamp,
        events: Vec<DeckEvent>,
        enroll: Option<&decision_explanation::EnrollRequest>,
    ) -> Result<(), StoreError> {
        self.record_batch(inner, at, events, enroll, &HashMap::new())
    }

    /// 整合性の監査の修復が閉じる判断待ちを記録する。正式対象の閉鎖には原因 `repair` を付ける
    /// （答えの文では見分けない）。
    pub(crate) fn record_all_repairing(
        &self,
        inner: &mut Inner,
        at: Timestamp,
        events: Vec<DeckEvent>,
    ) -> Result<(), StoreError> {
        let causes: HashMap<AttentionId, deck_store::ClosureCause> = events
            .iter()
            .filter_map(|event| match event {
                DeckEvent::AttentionResolved(resolved) => {
                    Some((resolved.id.clone(), deck_store::ClosureCause::Repair))
                }
                _ => None,
            })
            .collect();
        self.record_batch(inner, at, events, None, &causes)
    }

    /// [`Service::record_all`] に、判断の ID ごとの閉鎖の原因を添えたもの（呼ぶ側が原因を決める閉鎖。
    /// 載っていない判断は、出来事の形から決まる原因になる）。
    pub(crate) fn record_all_closing(
        &self,
        inner: &mut Inner,
        at: Timestamp,
        events: Vec<DeckEvent>,
        closing: &HashMap<AttentionId, deck_store::ClosureCause>,
    ) -> Result<(), StoreError> {
        self.record_batch(inner, at, events, None, closing)
    }

    fn record_batch(
        &self,
        inner: &mut Inner,
        at: Timestamp,
        events: Vec<DeckEvent>,
        enroll: Option<&decision_explanation::EnrollRequest>,
        closing: &HashMap<AttentionId, deck_store::ClosureCause>,
    ) -> Result<(), StoreError> {
        if events.is_empty() {
            return Ok(());
        }
        let batch = batch(inner, at, events)?;
        let count = batch.len();
        let write = self.decision_write(inner, batch, enroll, None, closing)?;
        let rev = inner.store.write(at, write)?;
        self.publish(inner, rev, count)
    }

    /// 記録した `count` 件（最後が `rev`）を配る。保存が上書きする値（`TimelineEntry` の `rev` など）が
    /// あるので、記録したものを読み返す。
    fn publish(&self, inner: &Inner, rev: Rev, count: usize) -> Result<(), StoreError> {
        self.rev.store(rev.0, Ordering::SeqCst);
        if count == 0 {
            return Ok(());
        }
        let since = Rev(rev.0 - count as i64);
        if let EventsSince::Events(events) = inner.store.events_since(since, count as u32)? {
            // Track の決着と戻しを実績の台帳に書く（#247）。
            let tracks: Vec<&Track> = events
                .iter()
                .filter_map(|envelope| match &envelope.event {
                    DeckEvent::TrackUpdated(track) => Some(track),
                    _ => None,
                })
                .collect();
            let state = inner.store.state()?;
            self.record_run_outcomes(inner.store.as_ref(), &state, &tracks);
            // 待っている作業の採用の上げ下げを、その場で控える（#484）。
            self.note_columns(&tracks);
            // 閉じた判断待ちの控えを残す（#246）。
            let closed: Vec<(AttentionItem, i64)> = events
                .iter()
                .filter_map(|envelope| match &envelope.event {
                    DeckEvent::AttentionResolved(resolved) => {
                        // 同じ判断IDと閉鎖 rev の正式パックがあれば、旧控え（JSONL）は書かない（#246）。
                        // フラグだけでは抑止せず、確定済みのパックと rev の一致を読んで確かめる。
                        if inner
                            .store
                            .decision_pack_matches(&resolved.id, envelope.rev.0)
                            .unwrap_or(false)
                        {
                            return None;
                        }
                        inner
                            .store
                            .attention(&resolved.id)
                            .ok()
                            .map(|item| (item, envelope.rev.0))
                    }
                    _ => None,
                })
                .collect();
            self.record_decision_packs(&state, closed);
            let hidden = self.hidden_ids(&state);
            for mut envelope in events {
                if self.hidden_event(&envelope.event, &hidden) {
                    continue;
                }
                self.show_paused_in(&mut envelope.event);
                // 購読者がいなければ捨ててよい。
                let _ = self.live.send(Arc::new(envelope));
            }
        }
        Ok(())
    }

    // ---- 出来事の取り出しと取得 ----

    /// deck-agent の出来事を取り出して、記録して配る。ターンが終わった相手には、順番待ちの発言を渡す。
    pub fn pump_runtime(&self) {
        let mut runtime = lock(&self.runtime);
        self.pump_locked(runtime.as_mut());
        // ターンの終わりはセッションの状態の出来事で分かるので、そのときだけ渡そうとする。
        // 渡せなかった相手のやり直しは、dot の定期整理（10秒ごと）が受け持つ。
        if self.queue_dirty.swap(false, Ordering::SeqCst) {
            self.deliver_queued(runtime.as_mut());
        }
    }

    pub(crate) fn pump_locked(&self, runtime: &mut dyn AgentRuntime) {
        // 一時停止の印は、発言や続きを渡すより先に合わせる（#1237）。
        self.mark_pausing(runtime);
        let mut events: Vec<DeckEvent> = Vec::new();
        // 続けて届いた同じターンの途中経過は、1つにまとめる。
        for event in runtime.drain_events() {
            match (events.last_mut(), event) {
                (Some(DeckEvent::MessageDelta(last)), DeckEvent::MessageDelta(next))
                    if last.session == next.session && last.turn_id == next.turn_id =>
                {
                    last.text.push_str(&next.text);
                }
                (_, event) => events.push(event),
            }
        }
        // 鍵らしい文字列は、保存して配る前に伏せる（#228）。
        // 途中経過をまとめたあとで見るので、またがるのは別の回に届いた途中経過のあいだだけ（#617）。
        crate::redact::redact_events(&mut events, &mut lock(&self.delta_tails));
        self.follow_executors(&mut events);
        // 許可した保留と同じ操作は、記録する前に通す（#841）。
        let settled = self.settle_held_asks(runtime, &mut events);
        self.record_events(&events);
        self.end_held_grants(&events);
        self.hear_executors(runtime.drain_signals());
        self.review_approvals(runtime);
        self.review_executors(runtime);
        let limits = runtime.drain_limits();
        lock(&self.track_attempts).hear_limits(&limits);
        self.note_limits(&limits);
        // 起きた会話のホストと役割は、記録したものから読む。
        self.note_background(runtime, &events);
        self.record_spans(&runtime.drain_spans());
        // 統括 dot は出来事を記録したあとで見る（紐づけの記録がセッションの後になる）。
        self.observe_coordinators(&events);
        // 一時停止で止まった作業を、dot に「中断した」と知らせる前に記録する（#1237）。
        let counted = self.note_pauses(runtime, &events);
        // 利用枠が切れて止まった作業を、次のアカウントへ回す（#683）。
        self.note_limit_stops(runtime, &limits, &events);
        // dot が始めた作業の節目を、その dot に知らせる。
        self.notify_dot_workers(runtime, &events, counted);
        // 上で CLI に答えたので、閉じる出来事を取り出す。
        if settled {
            self.pump_locked(runtime);
        }
    }

    fn record_events(&self, events: &[DeckEvent]) {
        if events.is_empty() {
            return;
        }
        if events
            .iter()
            .any(|event| matches!(event, DeckEvent::SessionUpdated(_)))
        {
            self.queue_dirty.store(true, Ordering::SeqCst);
        }
        let now = self.clock.now();
        // リスクの段階の設定で Deck が聞かずに答えた判断待ち。開いた出来事と閉じた出来事は続けて届く。
        let by_policy: HashSet<&AttentionId> = events
            .iter()
            .filter_map(|event| match event {
                DeckEvent::AttentionOpened(item) if item.is_by_policy() => Some(&item.id),
                _ => None,
            })
            .collect();
        let mut inner = lock(&self.inner);
        let stopping = self.stopping.load(Ordering::SeqCst);
        for event in events.iter().cloned() {
            // 止めるときに先に閉じた権限の確認を、閉じた CLI がもう一度取り下げる。もう閉じているので記録しない。
            if let DeckEvent::AttentionResolved(resolved) = &event
                && stopping
                && inner
                    .store
                    .attention(&resolved.id)
                    .is_ok_and(|a| a.status != AttentionStatus::Open)
            {
                continue;
            }
            if self.hear_approval(&mut inner, now, &event) {
                continue;
            }
            let audited = match &event {
                DeckEvent::AttentionOpened(item) => Some(&item.id),
                DeckEvent::AttentionResolved(resolved) => Some(&resolved.id),
                _ => None,
            }
            .filter(|id| by_policy.contains(id))
            .map(|id| id.0.clone());
            if let Some(id) = audited {
                // CLI にはもう答えてあるので、記録できないと監査から抜ける。順は変えずに、目立つように残す。
                if let Err(error) = self.record(&mut inner, now, event) {
                    eprintln!(
                        "deck-service: [!!! risk_policy 監査] Deck が自動で答えた権限の確認を記録できない（{id}、答えは CLI に送り済み）: {error}"
                    );
                }
                continue;
            }
            if matches!(event, DeckEvent::MessageDelta(_)) {
                let envelope = EventEnvelope {
                    rev: self.rev(),
                    at: now,
                    event,
                };
                let _ = self.live.send(Arc::new(envelope));
            } else if let Err(error) = self.record(&mut inner, now, event) {
                // 1件の失敗で、残りの出来事を失わない。
                eprintln!("deck-service: 出来事を記録できない: {error}");
            }
        }
    }

    /// `freshness` が変わったセッションを記録する。
    pub fn refresh_freshness(&self) -> Result<(), StoreError> {
        let now = self.clock.now();
        self.refresh_locked(&mut lock(&self.inner), now)
    }

    fn refresh_locked(&self, inner: &mut Inner, now: Timestamp) -> Result<(), StoreError> {
        for session in inner.store.state()?.sessions {
            let observed_at = session.observed.as_ref().map(|o| o.at);
            if Freshness::classify(observed_at, now) != session.freshness {
                self.record(inner, now, DeckEvent::SessionUpdated(session))?;
            }
        }
        Ok(())
    }

    fn set_source(
        &self,
        inner: &mut Inner,
        index: usize,
        result: Result<Timestamp, &SourceError>,
    ) -> Result<(), StoreError> {
        let before = &inner.sources[index];
        let next = match result {
            Ok(at) => SourceStatus {
                source: before.source,
                state: FetchState::Ok,
                last_success_at: Some(at),
                message: None,
                held_writes: before.held_writes,
            },
            Err(error) => SourceStatus {
                source: before.source,
                state: FetchState::Failed,
                last_success_at: before.last_success_at,
                message: Some(error.to_string()),
                held_writes: before.held_writes,
            },
        };
        let changed = before.state != next.state || before.message != next.message;
        inner.sources[index] = next.clone();
        if changed {
            self.record(inner, self.clock.now(), DeckEvent::SourceUpdated(next))?;
        }
        Ok(())
    }

    /// 企画と作業を取得して、変わったものを記録する。取得中は保存のロックを持たない。
    pub fn poll_works(&self) -> Result<(), StoreError> {
        self.follow_fixed_file();
        self.fetch_works_locked(&mut lock(&self.works_fetched_at))?;
        self.sort_ideas_by_new_reviews();
        Ok(())
    }

    /// 要求を受けて企画と作業を取り直し、取得元の状態を返す。取得中なら終わるのを待つ。
    /// 直近 `REFRESH_MIN_SECS` 秒以内に取得していれば取り直さず、そのことを返す値の `message` に
    /// 書く。保存している取得元の状態は変えない。
    pub fn refresh_works(&self) -> Result<SourceStatus, StoreError> {
        self.follow_fixed_file();
        let mut fetched_at = lock(&self.works_fetched_at);
        let fetch = fetched_at.is_none_or(|at| at.secs_until(self.clock.now()) >= REFRESH_MIN_SECS);
        if fetch {
            self.fetch_works_locked(&mut fetched_at)?;
            self.sort_ideas_by_new_reviews();
        }
        // 画面の更新操作のあとは、作業の詳細も取り直す。
        lock(&self.details).clear();
        let mut status = lock(&self.inner).sources[0].clone();
        if !fetch {
            let skipped =
                format!("前回の取得から{REFRESH_MIN_SECS}秒たっていないので、取り直していません");
            status.message = Some(match status.message {
                Some(failure) => format!("{failure}（{skipped}）"),
                None => skipped,
            });
        }
        Ok(status)
    }

    /// 企画は設定から作るので、作業の取得（`gh`）に失敗しても記録する。1つの企画やリポジトリの
    /// 取得の失敗はほかを止めず、取れた分を記録する（[`deck_sources::Fetched::problem`]）。`gh` が応答しないときにも
    /// 企画が state に出て、スレッドなどの企画に結びつく API が使えるようにするため（#37）。
    /// 作業の取得の失敗は取得元の状態（`sources`）で伝える。
    fn fetch_works_locked(&self, fetched_at: &mut Option<Timestamp>) -> Result<(), StoreError> {
        let projects = self.work_source.fetch_projects();
        // 企画の取得に失敗したときは、作業だけの取得もしない（企画のない作業は記録できないため）。
        let works = match &projects {
            Ok(_) => self.work_source.fetch_works(),
            Err(error) => Err(error.clone()),
        };
        let now = self.clock.now();
        *fetched_at = Some(now);
        let mut inner = lock(&self.inner);
        let projects = match projects {
            Ok(projects) => projects,
            Err(error) => return self.set_source(&mut inner, 0, Err(&error)),
        };
        // 作業と Track も、企画を記録する前に読んだ state との違いで決める。
        let state = inner.store.state()?;
        self.record_projects(&mut inner, &state, now, projects.items)?;
        let mut works = match works {
            Ok(works) => works,
            Err(error) => return self.set_source(&mut inner, 0, Err(&error)),
        };
        tracks::keep_known_triage(&state.works, &mut works.items);
        let mut tracks = tracks::tracks_from_works(&state, &works.items, now);
        // 閉じた Issue と merge した PR の Track を Done にし、GitHub Projects にも書く。
        let finished = tracks::finish_tracks(&state, &works.items, &mut tracks, now);
        if !finished.swept.is_empty() {
            let names: Vec<String> = finished
                .swept
                .iter()
                .map(|(id, title)| format!("{id}「{title}」"))
                .collect();
            eprintln!(
                "deck-service: 見直しで Track を {} 件 Done にした（きっかけを取りこぼしたもの）: {}",
                names.len(),
                names.join("、")
            );
        }
        let moves = self.done_moves(&inner, &tracks, &finished.done)?;
        // PR の結びつきと Issue が閉じたことは前回の作業との違いで見るので、作業と Track は一緒に記録する。
        let known: HashMap<&WorkRef, &WorkSummary> =
            state.works.iter().map(|work| (&work.work, work)).collect();
        let events: Vec<DeckEvent> = works
            .items
            .into_iter()
            .filter(|work| known.get(&work.work) != Some(&work))
            .map(DeckEvent::WorkUpdated)
            .chain(tracks.into_iter().map(DeckEvent::TrackUpdated))
            .collect();
        if !events.is_empty() {
            let events = batch(&inner, now, events)?;
            let count = events.len();
            let rev = inner.store.write(
                now,
                StoreWrite {
                    events,
                    moves,
                    response: None,

                    ..StoreWrite::default()
                },
            )?;
            self.publish(&inner, rev, count)?;
        }
        // 一部だけ取れなかったときは、取れた分を記録したうえで、取得元を失敗として伝える。
        // 取れなかった分は前回の値のまま残る（`tracks_from_works` も取れなかった作業を消さない）。
        match &works.problem {
            Some(problem) => self.set_source(&mut inner, 0, Err(problem)),
            None => self.set_source(&mut inner, 0, Ok(works.at)),
        }
    }

    /// 取得した企画のうち、変わったものを記録する。
    fn record_projects(
        &self,
        inner: &mut Inner,
        state: &StoredState,
        now: Timestamp,
        projects: Vec<ProjectSummary>,
    ) -> Result<(), StoreError> {
        for mut project in projects {
            // Active・種類・アイコン・色相は利用者が決める値なので、取得した値で上書きしない
            // （色相は今は保存の側が ID から決める。取得した値と比べて、毎回書き直さないように引き継ぐ）。
            if let Some(stored) = state.projects.iter().find(|p| p.id == project.id) {
                project.active = stored.active;
                project.icon_version = stored.icon_version.clone();
                project.hue = stored.hue;
                project.set_kinds(&stored.kinds);
            }
            if !state.projects.contains(&project) {
                let mut events = Vec::new();
                // 初めて取り込んだ企画だけに、承認の既定を保存する。前からある企画は変えない。
                if !state.projects.iter().any(|p| p.id == project.id) {
                    let approval = DotApproval::for_new_project(project.id.clone());
                    events.push(DeckEvent::DotApprovalUpdated(approval));
                }
                events.insert(0, DeckEvent::ProjectUpdated(project));
                let events = batch(inner, now, events)?;
                let count = events.len();
                let rev = inner.store.commit(now, events)?;
                self.publish(inner, rev, count)?;
            }
        }
        Ok(())
    }

    /// 観測しているだけのセッションを取得する。Deck が持つセッションは deck-agent の出来事が正しいので
    /// 上書きしない。一覧から消えたセッションは残し、時間がたてば `stale` になる。
    pub fn poll_agents(&self) -> Result<(), StoreError> {
        let fetched = self.agent_source.fetch_sessions(self.clock.now());
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        let fetched = match fetched {
            Ok(fetched) => fetched,
            Err(error) => return self.set_source(&mut inner, 1, Err(&error)),
        };
        *lock(&self.listed) = fetched.items.iter().map(|s| s.id.clone()).collect();
        let state = inner.store.state()?;
        for mut session in fetched.items {
            session.freshness = Freshness::classify(session.observed.as_ref().map(|o| o.at), now);
            let Some(before) = state.sessions.iter().find(|s| s.id == session.id) else {
                self.record(&mut inner, now, DeckEvent::SessionUpdated(session))?;
                continue;
            };
            if matches!(before.ownership, Ownership::Owned(_)) {
                continue;
            }
            // 観測の時刻と、保存先が埋める開始時刻・再起動のあとの扱いは比べない（見つけた一覧にはない）。
            let mut same_time = session.clone();
            same_time.observed = before.observed.clone();
            same_time.started_at = before.started_at;
            same_time.restart_handling = before.restart_handling.clone();
            if &same_time != before {
                self.record(&mut inner, now, DeckEvent::SessionUpdated(session))?;
            } else if let Some(observation) = session.observed
                && before.observed.as_ref() != Some(&observation)
            {
                inner.store.observe(&session.id, observation)?;
            }
        }
        self.set_source(&mut inner, 1, Ok(fetched.at))
    }

    /// Deck が持つ待機中のセッションは出来事を出さないので、持っていることを観測として記録する。
    /// しないと `STALE_AFTER_SECS` で `stale` になる。
    pub fn observe_owned(&self) -> Result<(), StoreError> {
        let runtime = lock(&self.runtime);
        let now = self.clock.now();
        let held = held_sessions(runtime.as_ref());
        let mut inner = lock(&self.inner);
        for id in held {
            let observation = SessionObservation {
                at: now,
                source: ObservationSource::StreamJson,
            };
            match inner.store.observe(&id, observation) {
                // 起動した直後で、まだ出来事を記録していないセッション。
                Ok(()) | Err(StoreError::NotFound) => {}
                Err(error) => return Err(error),
            }
        }
        self.refresh_locked(&mut inner, now)
    }

    /// 持っているセッションをすべて終わらせて、終わりを記録する。サービスを止める前に呼ぶ。
    pub fn shutdown(&self) {
        // まだスレッドに書いていない移動の理由は、メモリにしかない（#1210）。
        self.write_move_reasons();
        let mut runtime = lock(&self.runtime);
        // 利用者が終わらせた会話は、プロセスが消えていなくても終わったものにする。残すと、次の版が続きを頼む。
        runtime.finish_closing();
        // 直前までの出来事を先に記録して、終わったターンを途中と数えない。
        self.pump_locked(runtime.as_mut());
        self.stopping.store(true, Ordering::SeqCst);
        // 閉じると終わった記録になるので、ターンの途中だったものを先に残す（次の起動で続きを頼むか、dot に知らせる）。
        let held = held_sessions(runtime.as_ref());
        self.record_paused_on_stop(runtime.as_ref(), &held);
        self.record_interrupted_workers(&held);
        // 止めた会話を起こす順番を待っている発言は、メモリにしかないので、保存先へ移す（#1237）。
        self.keep_waiting_messages(runtime.as_mut());
        // 閉じると権限の確認が理由なしで取り下がるので、その前に「再起動で答えられなくなった」として閉じ、
        // 再開の判断待ちを出す（#331）。
        self.supersede_permissions_on_stop(&held);
        // まだ起動していない順番待ち（`Queued`）のセッションは、再開する会話がまだないので、終わった記録のままにする。
        // 止めた会話を起こし直す途中だったものは、上で順番待ちから外れている。
        let parked = runtime.parked_sessions();
        let queued: Vec<SessionId> = lock(&self.inner)
            .store
            .state()
            .map(|state| {
                state
                    .sessions
                    .into_iter()
                    .filter(|s| s.state == SessionState::Queued && !parked.contains(&s.id))
                    .map(|s| s.id)
                    .collect()
            })
            .unwrap_or_default();
        let codex = self.live_codex();
        // 裏の作業があると自分では終わらないので、まとめて頼んでから待つ。
        for (id, closed) in held.iter().zip(runtime.close_all(&held)) {
            if let Err(error) = closed {
                eprintln!("deck-service: {id} を終わらせられない: {error}");
            }
        }
        self.pump_locked(runtime.as_mut());
        self.settle_closed_on_stop(runtime.as_ref(), &held);
        // 入れ替えで閉じただけのセッションは、終わりではなく、次の起動で再開できるものとして残す。
        let resumable: Vec<SessionId> =
            held.into_iter().filter(|id| !queued.contains(id)).collect();
        self.save_resumable(&resumable);
        self.explain_stopped_codex(&codex);
        // メモリにためた dot への知らせを、保護中のリポジトリの分も含めて残す（#773）。次の版が、1通にまとめて
        // 渡す。
        self.keep_dot_results();
        // ブラウザは dev server を開いているので、先に止める。
        self.stop_screens();
        self.stop_previews();
        self.stop_terminals();
    }

    // ---- 書き込み ----

    /// 同じ鍵の再送には最初の結果を返す。失敗は覚えないので、再送でやり直せる。
    /// `runtime` のロックを持ったまま呼ぶので、同じ鍵の要求が同時に走ることはない。
    ///
    /// `run` が返す出来事は、鍵と応答と同じトランザクションで記録する。子プロセスへの操作のように、
    /// 呼んだ時点で済んでいるものは空で返す。
    pub(crate) fn once<T: Serialize + DeserializeOwned>(
        &self,
        key: &IdempotencyKey,
        request: String,
        run: impl FnOnce() -> Result<(T, Vec<DeckEvent>), ApiError>,
    ) -> Result<(T, bool), ApiError> {
        self.once_writing(key, request, || {
            run().map(|(response, events)| (response, events, None))
        })
    }

    /// 発言を受け付ける [`Self::once`]。`run` が順番待ちに足す行を返せば、鍵と応答と同じトランザクションで足す
    /// （別々に書くと、間で落ちたときの再送で同じ発言が2行になる。#804）。行を返さなければ、もう相手に渡した
    /// ものとして扱う。
    pub(crate) fn once_sending<T: Serialize + DeserializeOwned>(
        &self,
        key: &IdempotencyKey,
        request: String,
        run: impl FnOnce() -> Result<(T, Option<QueuedRecord>), ApiError>,
    ) -> Result<(T, bool), ApiError> {
        self.once_writing(key, request, || {
            run().map(|(response, row)| (response, Vec::new(), row.map(QueuedRow::User)))
        })
    }

    /// [`Self::once_sending`] の、bot の発言の形。`run` が返した行は `bot_outbox` に足す（#1565）。
    pub(crate) fn once_bot_sending<T: Serialize + DeserializeOwned>(
        &self,
        key: &IdempotencyKey,
        request: String,
        run: impl FnOnce() -> Result<(T, Option<NewBotMessage>), ApiError>,
    ) -> Result<(T, bool), ApiError> {
        self.once_writing(key, request, || {
            run().map(|(response, row)| (response, Vec::new(), row.map(QueuedRow::Bot)))
        })
    }

    fn once_writing<T: Serialize + DeserializeOwned>(
        &self,
        key: &IdempotencyKey,
        request: String,
        run: impl FnOnce() -> Result<(T, Vec<DeckEvent>, Option<QueuedRow>), ApiError>,
    ) -> Result<(T, bool), ApiError> {
        if let Some(response) = Self::replay(&lock(&self.inner), key, &request)? {
            return Ok((response, true));
        }
        let (response, events, row) = run()?;
        let stored = Self::remembered(request, &response).map_err(internal)?;
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        let batch = batch(&inner, now, events)?;
        let count = batch.len();
        // 厳格範囲（#246）の Open を閉じる期限・置換・夜間には、サーバー側の発行元として原因を付ける。
        let mut write = self.decision_write(
            &inner,
            batch,
            None,
            Some(deck_store::IdempotentResponse {
                key: key.clone(),
                response: stored,
            }),
            &HashMap::new(),
        )?;
        let undone = count > 0 || row.is_some();
        match row {
            Some(QueuedRow::User(row)) => write.queue.push(row),
            Some(QueuedRow::Bot(row)) => write.bot_queue.push(row),
            None => {}
        }
        match inner.store.write(now, write) {
            Ok(rev) => self.publish(&inner, rev, count)?,
            // 出来事と順番待ちの行は一緒に消えたので、断れば再送でやり直せる。
            Err(error) if undone => return Err(error.into()),
            // 子プロセスへの操作は済んでいるので、鍵を記録できなくても結果は返す。
            Err(error) => eprintln!("deck-service: 再送の鍵を記録できない: {error}"),
        }
        Ok((response, false))
    }

    /// この鍵で前に返した応答。鍵が別の要求のものなら `conflict`。
    fn replay<T: DeserializeOwned>(
        inner: &Inner,
        key: &IdempotencyKey,
        request: &str,
    ) -> Result<Option<T>, ApiError> {
        if key.0.is_empty() {
            return Err(invalid("idempotency_key が空"));
        }
        let Some(stored) = inner.store.idempotent_response(key)? else {
            return Ok(None);
        };
        let stored: Remembered = serde_json::from_str(&stored).map_err(internal)?;
        if stored.request != request {
            return Err(conflict("この idempotency_key は別の要求で使われている"));
        }
        serde_json::from_value(stored.response)
            .map(Some)
            .map_err(internal)
    }

    /// 再送の鍵と一緒に記録する値。
    fn remembered(request: String, response: &impl Serialize) -> Result<String, serde_json::Error> {
        serde_json::to_string(&Remembered {
            request,
            response: serde_json::to_value(response)?,
        })
    }

    pub(crate) fn fingerprint(
        route: impl Into<Route>,
        target: &str,
        request: &impl Serialize,
    ) -> String {
        let body = serde_json::to_string(request).unwrap_or_default();
        format!("{} {target} {body}", route.into().name())
    }
}

pub(crate) fn media_error(error: MediaError) -> ApiError {
    match error {
        MediaError::Rejected(message) => invalid(message),
        MediaError::Full(message) => api_error(ApiErrorKind::StorageFull, message),
        MediaError::Failed(message) => internal(message),
    }
}

/// 調べたファイルを、API で返すメディアの説明にする。
fn media_of(prepared: &Prepared) -> ReportMedia {
    ReportMedia {
        kind: prepared.format.kind(),
        content_type: prepared.format.content_type().into(),
        size_bytes: prepared.size_bytes,
        width: prepared.width,
        height: prepared.height,
    }
}

/// 時刻と乱数で作る ID。`prefix` は種類ごとの頭の文字。ファイルの置き場所の名前にもなる。
fn new_id(prefix: &str, now: Timestamp, random: u64) -> String {
    format!("{prefix}{:x}-{random:016x}", now.unix_secs())
}

impl Service {
    /// 保存している企画か。
    fn require_project(&self, project: &ProjectId) -> Result<(), ApiError> {
        let known = lock(&self.inner).store.state()?.projects;
        if !known.iter().any(|p| &p.id == project) {
            return Err(not_found(project));
        }
        Ok(())
    }
}

/// 「修正して承認」で添える直してほしいことの長さの上限（文字）。
const EDITS_MAX_CHARS: usize = 4000;

/// 答えの形が判断待ちの種類に合うかを確かめる。
/// 戻し方のない戻せない判断に、選択肢で答えたときの断り（#268③）。
const ROLLBACK_NEEDED_MESSAGE: &str = "戻し方のない戻せない判断なので、選んで進めることはできない。取り下げると、戻し方を付けて聞き直すようエージェントに返す";

fn check_answer(item: &AttentionItem, answer: &AttentionAnswer) -> Result<(), ApiError> {
    check_edits(item, answer)?;
    calibration::check_calibration_answer(item, answer)?;
    integrity_watch::check_integrity_answer(item, answer)?;
    measurement::check_measurement_answer(item, answer)?;
    release_candidate::check_release_answer(item, answer)?;
    track_attempts::check_attempt_answer(item, answer)?;
    start_asks::check_start_wait_answer(item, answer)?;
    if matches!(answer, AttentionAnswer::Choice(_)) && attention_timeout::refuses_proceeding(item) {
        return Err(
            ApiError::new(ApiErrorKind::Invalid, ROLLBACK_NEEDED_MESSAGE)
                .with_hint(ApiErrorHint::RollbackNeeded),
        );
    }
    let permission = item.kind == AttentionKind::Permission;
    match answer {
        AttentionAnswer::Allow(allow) if allow.remember && is_held_permission(&item.id) => {
            Err(invalid("保留の確認で許可できるのは1回だけ"))
        }
        AttentionAnswer::Allow(_) | AttentionAnswer::Deny(_) if permission => Ok(()),
        AttentionAnswer::Allow(_) | AttentionAnswer::Deny(_) => {
            Err(invalid("allow と deny は権限の確認にだけ使える"))
        }
        // 権限の確認を閉じるだけにすると、CLI が答えを待ち続ける。
        _ if permission => Err(invalid("権限の確認には allow か deny で答える")),
        AttentionAnswer::Choice(choice) => {
            let mut seen = HashMap::new();
            let in_range = choice.indexes.iter().all(|&index| {
                (index as usize) < item.options.len() && seen.insert(index, ()).is_none()
            });
            let count_ok = match choice.indexes.len() {
                0 => false,
                1 => true,
                _ => item.multi_select,
            };
            if in_range && count_ok {
                Ok(())
            } else {
                Err(invalid("選択肢の指定が正しくない"))
            }
        }
        AttentionAnswer::Text(text) if text.text.trim().is_empty() => Err(invalid("本文が空")),
        AttentionAnswer::Text(_) | AttentionAnswer::Dismiss(_) => Ok(()),
    }
}

/// 「修正して承認」の答え（`choice` の `edits`、`allow` の `edited_input`）を確かめる。直した答えを
/// 頼んだ相手に渡せない判断待ち（[`crate::attention::can_edit`] が `false`）には使わせない。
fn check_edits(item: &AttentionItem, answer: &AttentionAnswer) -> Result<(), ApiError> {
    let editable = || {
        if crate::attention::can_edit(item) {
            Ok(())
        } else {
            Err(invalid("この判断待ちは修正して答えられない"))
        }
    };
    match answer {
        AttentionAnswer::Choice(ChoiceAnswer {
            edits: Some(edits), ..
        }) => {
            editable()?;
            let edits = edits.trim();
            if edits.is_empty() || edits.chars().count() > EDITS_MAX_CHARS {
                return Err(invalid(format!(
                    "edits（直してほしいこと）は 1〜{EDITS_MAX_CHARS} 文字にする"
                )));
            }
            Ok(())
        }
        // 直した入力の段階は Deck が決めて記録する。答える側が付けるものではない。
        AttentionAnswer::Allow(AllowAnswer {
            edited_risk: Some(_),
            ..
        }) => Err(invalid(
            "edited_risk は Deck が入れる欄で、答えるときには付けない",
        )),
        AttentionAnswer::Allow(AllowAnswer {
            remember,
            edited_input: Some(edited),
            edited_risk: None,
        }) => {
            editable()?;
            if *remember {
                return Err(invalid("修正して許可するときは「以後も許可」を使えない"));
            }
            let Ok(serde_json::Value::Object(edited)) =
                serde_json::from_str::<serde_json::Value>(edited)
            else {
                return Err(invalid("edited_input は JSON のオブジェクトにする"));
            };
            // 直せるのは見せた入力の値だけ。欄を足す・消す・型を変える修正は、見せていない操作
            // （たとえば `dangerouslyDisableSandbox` を足す）になりうるので受けない。
            let original = item
                .permission
                .as_ref()
                .and_then(|p| serde_json::from_str::<serde_json::Value>(&p.input_preview).ok());
            let Some(serde_json::Value::Object(original)) = original else {
                return Err(invalid("この判断待ちは修正して答えられない"));
            };
            if same_shape_object(&original, &edited) {
                Ok(())
            } else {
                Err(invalid(
                    "直せるのは見せた入力の値だけ（欄を足す・消す・型を変えることはできない）。ほかを変えるときは拒否して出し直してもらってください",
                ))
            }
        }
        _ => Ok(()),
    }
}

/// 2つの JSON のオブジェクトが同じ欄を持ち、欄ごとの値の型が同じか。入れ子のオブジェクトは中まで、
/// 配列は要素ごとに（要素の数は変えてよい）元のどれかの要素と同じ形かを見る。
fn same_shape_object(
    original: &serde_json::Map<String, serde_json::Value>,
    edited: &serde_json::Map<String, serde_json::Value>,
) -> bool {
    original.len() == edited.len()
        && original.iter().all(|(key, before)| {
            edited
                .get(key)
                .is_some_and(|after| same_shape(before, after))
        })
}

fn same_shape(before: &serde_json::Value, after: &serde_json::Value) -> bool {
    use serde_json::Value;
    match (before, after) {
        (Value::Null, Value::Null)
        | (Value::Bool(_), Value::Bool(_))
        | (Value::Number(_), Value::Number(_))
        | (Value::String(_), Value::String(_)) => true,
        (Value::Object(before), Value::Object(after)) => same_shape_object(before, after),
        // 要素の数は変えてよい（MultiEdit の edits を減らすなど）。直した要素はどれも、元のどれかの
        // 要素と同じ形にする。
        (Value::Array(before), Value::Array(after)) => after
            .iter()
            .all(|item| before.iter().any(|shown| same_shape(shown, item))),
        _ => false,
    }
}

/// 1つの先に保存したモデルと推論の強さ。値がない項目は継承する。
#[derive(Default)]
pub(crate) struct Chosen {
    pub(crate) model: Option<String>,
    pub(crate) effort: Option<Effort>,
}

impl Chosen {
    pub(crate) fn saved(settings: &[AgentSettings], target: &SettingsTarget) -> Self {
        settings
            .iter()
            .find(|s| &s.target == target)
            .map(|s| Self {
                model: s.model.clone(),
                effort: s.effort,
            })
            .unwrap_or_default()
    }
}

/// 紐づけ先の企画。Track は `tracks` から引き、見つからなければ `None`。
pub(crate) fn project_of<'a>(
    target: &'a BindingTarget,
    tracks: &'a [Track],
) -> Option<&'a ProjectId> {
    match target {
        BindingTarget::Project(id) => Some(id),
        BindingTarget::Work(work) => Some(&work.project),
        BindingTarget::Track(id) => tracks
            .iter()
            .find(|track| &track.id == id)
            .map(|track| &track.project),
    }
}

fn session_of(target: &SettingsTarget) -> Option<&SessionId> {
    match target {
        SettingsTarget::Session(id) => Some(id),
        SettingsTarget::Project(_) => None,
    }
}

/// 起動の設定。役割は `work` か `chat`（`coordinator` は呼ぶ前に断る）。
fn launch_spec(
    role: SessionRole,
    cwd: std::path::PathBuf,
    start: StartFrom,
    prompt: Option<String>,
) -> LaunchSpec {
    let mut spec = if role == SessionRole::Chat {
        LaunchSpec::chat(cwd)
    } else {
        // 新しく始めるときも、fork・再開のときも、Deck が worktree を用意したときに記録したブランチを
        // 渡す（今 checkout されているブランチからは決めない）。別の端末で動くセッションでは
        // deck-agent が使わない。
        let push_branch = crate::workspace::push_branch_of(&cwd);
        let mut spec = LaunchSpec::work(cwd);
        spec.push_branch = push_branch;
        spec
    };
    spec.start = start;
    spec.prompt = prompt;
    spec
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PR の行は、前になかった PR が出たときと、merge されたときだけ出す。初めて取得した作業では出さない。
    #[test]
    fn a_pull_request_line_appears_only_when_it_is_new_or_merged() {
        use PrState::{Closed, Draft, Merged, Open};
        let at = Timestamp::from_unix_secs(100).unwrap();
        let work = |fetched: bool, pr: Option<(u32, PrState)>| WorkSummary {
            work: WorkRef {
                project: ProjectId("p".into()),
                repo: RepoRef {
                    owner: "o".into(),
                    name: "r".into(),
                },
                issue: IssueNumber(1),
            },
            title: "W".into(),
            column: Column::Idea,
            priority: None,
            tags: vec![],
            pr: pr.map(|(number, state)| PrRef {
                number,
                url: String::new(),
                state,
                head_sha: None,
                ci: None,
                ci_note: None,
                origin: None,
            }),
            triage: None,
            outside_author: None,
            updated_at: fetched.then_some(at),
        };
        let line = |stored: Option<WorkSummary>, pr| {
            let state = StoredState {
                works: stored.into_iter().collect(),
                ..StoredState::default()
            };
            let before = work_column::Before::of(&state);
            pr_line(&before, at, &work(true, pr)).map(|line| (line.kind, line.summary))
        };
        let opened = |n| {
            let text = format!("「W」の PR #{n} が作られた");
            Some((TimelineKind::PrOpened, text))
        };
        let merged = |n| {
            let text = format!("「W」の PR #{n} が merge された");
            Some((TimelineKind::PrMerged, text))
        };
        let kept = |old, new| line(Some(work(true, old)), new);

        assert_eq!(kept(None, Some((7, Open))), opened(7));
        assert_eq!(kept(None, Some((7, Merged))), merged(7));
        assert_eq!(kept(Some((7, Open)), Some((8, Draft))), opened(8));
        assert_eq!(kept(Some((7, Open)), Some((7, Merged))), merged(7));
        assert_eq!(kept(Some((7, Merged)), Some((8, Open))), opened(8));
        for (old, new) in [
            (Some((7, Draft)), Some((7, Open))),
            (Some((7, Open)), Some((7, Closed))),
            (Some((7, Merged)), Some((7, Merged))),
            (Some((7, Open)), None),
        ] {
            assert_eq!(kept(old, new), None, "{old:?} → {new:?}");
        }
        assert_eq!(line(None, Some((7, Open))), None, "保存にない");
        let moved = work(false, None);
        assert_eq!(
            line(Some(moved), Some((7, Merged))),
            None,
            "一度も取得していない"
        );
    }

    /// 画面に出す文には、サーバのパスと OS の生のエラーを入れない（#375）。
    #[test]
    fn shown_messages_carry_no_server_path_or_os_error() {
        assert_eq!(
            shown_message(
                "claude を /home/u/data/chat/project-deck で: No such file or directory (os error 2)"
            ),
            "claude を （サービスの PC のフォルダ） で: No such file or directory"
        );
        assert_eq!(
            shown_message("作業フォルダ /home/u/worktrees/a/b がもうない"),
            "作業フォルダ （サービスの PC のフォルダ） がもうない"
        );
        assert_eq!(
            shown_message("~/deck/x を読めない"),
            "（サービスの PC のフォルダ） を読めない"
        );
        for kept in [
            "https://github.com/sorairodesk/projectdeck/pull/1 を見る",
            "sorairodesk/projectdeck の #12",
            "Status/Priority を読む",
            "/ だけ",
            "(os error) は番号がない",
        ] {
            assert_eq!(shown_message(kept), kept);
        }
        assert_eq!(
            api_error(ApiErrorKind::Upstream, "x (os error 13)").message,
            "x"
        );
    }

    /// Codex の枠が空いていないときは、画面が見分けられる名前を付ける。枠のない設定は、待っても直らないので付けない（#90）。
    #[test]
    fn a_missing_codex_slot_is_a_conflict_with_a_name() {
        use deck_api::approval_kinds::{NO_SLOT, SLOT_HELD_IDLE};
        let held = AgentError::SlotHeldIdle(vec![SessionId("s1".into()), SessionId("s2".into())]);
        assert!(held.to_string().contains("（s1、s2）"));
        for (error, name) in [
            (AgentError::NoSlot, Some(NO_SLOT)),
            (held, Some(SLOT_HELD_IDLE)),
            (AgentError::CodexDisabled, None),
        ] {
            let failed = agent_error(error);
            assert_eq!(failed.kind, ApiErrorKind::Conflict);
            assert_eq!(failed.approval_kind.as_deref(), name);
        }
    }

    /// 作業用のセッションは、新しく始めるときも再開・fork のときも、今 checkout されているブランチ
    /// ではなく、Deck が worktree を用意したときに記録したブランチを push してよいブランチとして渡す。
    #[test]
    fn work_launches_carry_the_branch_deck_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_path_buf();
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(&cwd)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "{args:?}");
        };
        git(&["init", "--quiet", "-b", "feature/x"]);
        let id = SessionId("s".into());
        let starts = [
            StartFrom::New,
            StartFrom::Resume(id.clone()),
            StartFrom::Fork(id),
        ];
        // 記録がなければ渡さない。
        for start in starts.clone() {
            let spec = launch_spec(SessionRole::Work, cwd.clone(), start, None);
            assert_eq!(spec.push_branch, None);
        }
        std::fs::write(
            cwd.join(".git").join(crate::workspace::PUSH_BRANCH_FILE),
            "feature/x\n",
        )
        .unwrap();
        // セッションがほかのブランチに移っていても、記録のブランチを渡す（使うかは deck-agent が今の
        // ブランチと比べて決める）。
        git(&["checkout", "--quiet", "-b", "anything"]);
        for start in starts {
            let spec = launch_spec(SessionRole::Work, cwd.clone(), start, None);
            assert_eq!(spec.push_branch.as_deref(), Some("feature/x"));
        }
        let chat = launch_spec(SessionRole::Chat, cwd.clone(), StartFrom::New, None);
        assert_eq!(chat.push_branch, None);
    }
}
