//! HTTP API（`deck_api::Route`）。書き込むのはこの crate だけで、deck-store・deck-sources・
//! deck-agent を束ねる実行の窓口になる。
//!
//! - [`Service`]：同期の本体。保存・子プロセス・取得元を trait 越しに使い、出来事を記録して配る。
//! - [`router`]：HTTP の層（axum）。[`serve`] で待ち受ける。
//! - [`spawn_background`]：出来事の取り出しと取得元の定期取得。
//! - [`HostMonitor`]：サービスの PC の稼働状況（`GET /v2/host-status`）を、呼ばれたときに測る。
//! - 本番の起動は `src/bin/deck-service.rs`。設定は [`FileConfig`]、作業フォルダは [`Workspaces`]。
//! - 統括 dot（`/v2/coordinators`）は [`DotSettings`] で設定する。dot が Deck を読み書きする MCP は
//!   [`mcp_router`] を loopback で待ち受ける。書き込みの承認は `POST /v2/dot-approvals` で設定する。
//! - Claude Duet の窓口（[`DuetGateway`]）：`claude remote-control` を起こして保ち、Duet から Deck を
//!   読んで dot に送れるようにする。設定は [`FileConfig`] の `duet_gateway`。
//! - クラウド接続：クラウドのエージェントに、印を付けた Track の分だけ Deck の MCP を使わせる。
//!   [`cloud_router`] を `cloud_mcp.bind` で待ち受け、トンネルの先にする。設定は [`FileConfig`] の `cloud_mcp`。
//! - プレビューの入口（[`preview_router`]）：作っているアプリの dev server を、画面の API とは別のポートで
//!   中継する（#102）。設定は [`FileConfig`] の `preview`。
//! - bot が作っているアプリの画面を開いて確かめる道具（`screen.rs`、#1225）：画面なしの Chrome を使うときだけ
//!   起こし、出口をその作業の dev server の1つのポートだけにする。まだどこからも呼ばない。
//! - Codex に渡す、企画のコードの専用の写し（[`codex_copy`]、#90）：Issue の枝だけの浅い clone を作り、控えを
//!   取る。サービスは [`codex_workshop`] を通して呼び、Codex はこの写しの中で動かす。
//! - MCP の道具の定義と返却の大きさの見積もり（`GET /v2/mcp-usage`、#144）：dot・Duet・クラウドの
//!   MCP の道具ごとに、定義と返却をトークンの数に見積もって数える。`mcp_usage.rs`。
//! - MCP の窓口で呼ばれた道具の履歴（`GET /v2/mcp-calls`、#244）：dot・Duet・クラウドの `tools/call` を
//!   1回ずつ、引数の要約・結果・所要時間・呼んだものと一緒に `<data_dir>/mcp-calls.jsonl` に残す。`mcp_calls.rs`。
//! - [`examine_config`]：起動の前に、危ない設定の組み合わせ（トークンなしの tailnet の待ち受け、だれでも
//!   書ける設定やデータなど）を調べる。`deck-service --check <設定.json>` でも出せる。

mod activity;
mod agent_config;
mod agents;
mod attention;
mod auth;
mod base;
mod client_addr;
mod clones;
mod cloud;
pub mod codex_copy;
pub mod codex_import;
mod codex_setup;
pub mod codex_workshop;
mod config;
mod coordinator;
mod devices;
mod doctor;
mod duet;
mod gh_gate;
mod harness;
mod hidden;
mod host_status;
mod http;
mod limits;
mod mcp;
mod mcp_calls;
mod mcp_servers;
mod mcp_usage;
mod media;
mod otel;
mod perf;
mod preview_proxy;
mod progress;
mod project_registry;
mod redact;
mod screen;
mod service;
mod service_lock;
mod terminal;
mod tunnel;
mod view;
mod web;
mod workspace;
mod worktree_checkpoint;
mod worktree_diff;
mod worktree_overlap;

pub use agent_config::{
    AgentPlugins, AgentRepoConfig, AgentSkills, ResolvedPlugins, ResolvedReview, UsedAgentConfig,
};
pub use auth::{ApiToken, TailscaleIdentity};
pub use base::*;
pub use client_addr::{ClientAddr, ClientAddressListener, LINE_TIMEOUT, PROXY_V1_FEATURE};
pub use cloud::{CLOUD_MCP_PATH, cloud_router};
pub use config::{
    BoardSettings, CloudMcpConfig, CoordinatorSettings, DeviceConfig, DuetGatewayConfig,
    FileConfig, LegacyOrcaSettings, MergeQueueSettings, PreviewConfig, ProjectSettings,
    TailscaleIdentityConfig,
};
pub use config::{
    CLAUDE_ACCOUNTS_FILE, CLAUDE_PRICES_FILE, CONFIG_SIDE_FILES, ClaudeAccounts,
    SECOND_REVIEW_FILE, SecondReviewSettings, load_claude_accounts, load_claude_prices,
    load_second_review,
};
// Codex を使う設定（設定の隣の codex.json、#90）。
pub use codex_setup::{
    CODEX_FILE, CodexGate, CodexPort, CodexSettings, load_codex, pooled_runtime,
};
pub use coordinator::{DotSettings, GLOBAL_COORDINATOR};
pub use devices::{DeviceSettings, Devices, RemoteDevice, WorkHostError};
pub use harness::{
    HARNESS_FEATURE, HarnessFile, LoadedHarness, check_harnesses, harness_schema, load_harness,
};
// 会話の中の `gh` の名義の関門（service/gh_gate.rs）。
pub use gh_gate::{GH_IDENTITIES_FILE, GhIdentities, load_gh_identities};
// 作っているアプリのプレビューを、Deck を通して見る入口（#102）。
pub use preview_proxy::{PREVIEW_FEATURE, preview_router, spawn_preview_proxy};
// 起動の前に、危ない設定の組み合わせを調べる。
pub use doctor::{Finding, Level as FindingLevel, examine as examine_config, has_refusal};
pub use duet::{
    DEFAULT_DUET_NAME, DEFAULT_DUET_PERMISSION_MODE, DUET_PERMISSION_MODES, DuetGateway,
    DuetGatewaySettings,
};
pub use host_status::{
    AccountUsage, ClaudeBlockLeft, ClaudePrice, HostMonitor, HostProbe, HostSample, ProcRow,
    SystemProbe, per_mtok,
};
pub use http::{router, router_with_web, serve, spawn_background};
pub use mcp::{DUET_MCP_PATH, mcp_router};
pub use mcp_usage::MCP_USAGE_PATH;
pub use otel::{
    AGENT_TRACES_OFF_FILE, TraceReceiver, agent_traces_enabled, new_trace_secret, trace_router,
};
pub use service::{IdeaJudging, ReleaseDesk};
// 企画のアイコンの提案（service/icon_suggest.rs）。
pub use service::{
    BoardLauncher, BoardReview, BoardReviewConfig, CloudAccess, CloudBoard, CloudBoardConfig,
    CloudReads, CommandLauncher, DeckReports, Deployer, Deps, DiffPlaces, MergeQueue, QueueRepo,
    RunningRelease, SecondReview, Service, SlackAccess, Subscription, SystemDeployer, TokenCheck,
};
pub use service::{IconSuggest, RepoAbout};
// 画面から足した企画（service/project_registry.rs）と、その手元の clone（service/project_clones.rs、#419）。
pub use service::{CloneSettings, DeckClones, ProjectRegistry, RepoRules};
pub use service_lock::{ServiceLock, hold_service_lock};
// ハーネスの作業の追記・プラグイン・権限のモードを起動の設定に重ねる（deck-eval も使う）。
pub use service::apply_work_harness;
pub use service::{
    Admission, AdmissionBasis, AdmissionEffect, PressureReply, Principal, PriorityState,
};
// CI の直しの止めどころ（service/fix_loop.rs）。
pub use service::{CheckResults, FailedChecks, FixLoop, FixLoopSettings, GhFailedChecks};
pub use service::{
    DECISION_EXPLANATION_BUILD, PRESENTATION_REQUIRED, SCOPE_NOT_SUPPORTED, SCOPE_ROUTE_CONFLICT,
    is_unprocessable,
};
pub use service::{DRAIN_MAX_SECS, DRAIN_PATH};
// bot 一時停止（#773）の外部口と操作者。
pub use service::{
    BotActor, HandoffPort, HostObserver, InertProof, LabelObservation, LocalLinuxHost,
    PartitionRegistry, RunObservation, RunSetup, UnwiredHandoffPort, UnwiredHostObserver,
};
// bot が作っているアプリの画面を開く道具（service/screen.rs）。
pub use service::check_screen_settings;
// 作業セッションを許可待ちで止めずに進める企画（service/work_autonomy.rs）。
pub use service::{WORK_AUTONOMY_FILE, WorkAutonomySettings, load_work_autonomy};
pub use workspace::{Shell, Workspaces};
// 判断待ちをスマホに知らせる。
pub use config::NtfyConfig;
pub use devices::notifications::{Notifications, RenotifyPolicy};
pub use devices::push::{Ntfy, NtfySettings, spawn_push};
