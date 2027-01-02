//! Claude Code のセッションを `claude -p --input-format stream-json --output-format stream-json`
//! の子プロセスとして起動・送信・中断する。呼ぶのは deck-service だけ。
//!
//! - [`ClaudeRuntime`]：[`AgentRuntime`] の実装。子プロセスごとに stdout を読むスレッドを1つ持つ。
//! - [`ProcessCliLauncher`]：本物の実行役（既定は `claude`）を起動する [`CliLauncher`]。
//! - [`Executor`]・[`ExecutorSession`]：実行役（コーディングエージェントの CLI）ごとの違い。今は
//!   [`ClaudeCodeExecutor`] だけ（#90）。
//! - [`LaunchSpec::work`]・[`LaunchSpec::chat`]・[`LaunchSpec::coordinator`]：作業用、普通の会話用、
//!   統括 dot の起動の設定。
//! - [`Dot`]：統括 dot の定期整理（引き継ぎ、プロセスの再開）。
//!   記憶と引き継ぎの Markdown は [`DotFiles`]。
//! - [`IdeaDrafter`]：Idea の一言から Issue の下書きを作る。本物は [`ClaudeIdeaDrafter`]。
//! - [`IdeaJudge`]：Idea の一覧をまとめて読み、Todo に上げるかの勧めを出す。本物は [`ClaudeIdeaJudge`]。
//! - [`PrReviewer`]：マージキューの前の独立レビュー。PR の差分を読み、merge してよい内容かを判断する。
//!   本物は [`ClaudePrReviewer`]。2人目（別の会社のモデル）は [`AntigravityPrReviewer`]。
//! - [`classify_tool`]・[`RiskPolicy`]：権限の確認をリスクの段階に分け、段階ごとに自動で許可するか、
//!   聞くか、断るかを決める。
//! - [`WorkAutonomy`]：作業セッションの戻せる操作を、利用者に聞かずに進める決まり（#810、企画ごと）。
//! - [`otel`]：Claude Code 自身のトレース（OpenTelemetry）を Deck へ送らせ、受けたものを読む（#524）。
//! - [`WeeklyPicker`]：週の振り返りから、来週の判断に効く材料を根拠つきで選ぶ（#230）。本物は
//!   [`ClaudeWeeklyPicker`]。
//! - [`IconSuggester`]：企画の README と概要から、アイコンの図柄と色を選ぶ（#169）。本物は
//!   [`ClaudeIconSuggester`]。
//! - [`ProcessPool`]：同時に動かすプロセスの数を抑え、無操作のプロセスを止める [`AgentRuntime`]。

mod account;
mod approval;
mod autonomy;
mod base;
mod check;
mod cli_version;
mod codex;
mod dot;
mod draft;
mod exec_cgroup;
mod executor;
pub mod fake;
mod icon_suggest;
mod idea_judge;
mod input;
mod machine;
mod memory;
pub mod otel;
mod pause;
mod permit;
mod pool;
mod process;
mod rate_limit;
mod review;
mod review_antigravity;
mod risk;
mod routed;
mod runtime;
mod skills;
mod spec;
mod stamp;
mod stop_port;
#[cfg(test)]
mod testing;
mod trace;
mod weekly_pick;
mod workdir;

pub use account::*;
pub use approval::*;
pub use autonomy::{
    KEEP_CWD_ENV, Sandbox, Verdict, WorkAutonomy, autonomy_guide, hold_scene, odd_cargo_settings,
};
pub use base::*;
pub use check::*;
pub use cli_version::{CliVersion, Probe as CliVersionProbe};
pub use codex::*;
pub use dot::*;
pub use draft::*;
pub use exec_cgroup::{
    ENABLE_ENV as EXEC_CGROUP_ENV, ExecCgroup, ExecMode, ExecPaths, FakeKernel, ProcessState,
    ServiceProcess, TreeState, observe_process, observe_tree,
};
pub use executor::*;
pub use icon_suggest::*;
pub use idea_judge::*;
pub use input::WRITE_LIMIT;
pub use memory::{DotFiles, dot_dir_name};
pub use pause::{
    BackgroundTask, OVERTAKEN, PauseKind, PauseStop, PauseView, RunningTool, WaitingMessages,
};
pub use permit::{Held, Permit, StartPermit};
pub use pool::*;
pub use process::*;
pub use rate_limit::*;
pub use review::*;
pub use review_antigravity::*;
pub use risk::*;
pub use routed::*;
pub use runtime::*;
pub use spec::*;
pub use stamp::*;
pub use stop_port::*;
pub use weekly_pick::*;
pub use workdir::{both_paths, overlaps};
