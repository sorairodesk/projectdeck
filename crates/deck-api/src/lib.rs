//! Project Deck のサービス（deck-service）と画面（deck-ui、deck-cli、Swift のアプリ）が
//! 共有する API の型。
//!
//! - I/O を持たない。WASM（`wasm32-unknown-unknown`）でもビルドできる。
//! - 型には JSON Schema（schemars）と Swift の型（typeshare）を書き出すための注釈を付ける。
//! - サービスの内部だけで使う型（SQLite の行、子プロセスの設定など）は、各 crate の内部に置く。
//!
//! # 型の決まり（Swift・JS と共有するため）
//!
//! - 値を持つ enum は `#[serde(tag = "kind", content = "data")]`（隣接タグ）にし、
//!   各 variant は struct を1つ包む形にする。値を持たない enum は snake_case の文字列にする。
//!   読み取りは derive にせず、`adjacent_deserialize!`（`adjacent.rs`）で書く。derive は `data` が先に来た
//!   ときのための溜め置きを variant ごとに作り、Web の WASM を大きくするため（#745）。
//! - 整数は `u32` を使う。typeshare が `i64`・`u64` を受けず、JS の数は 2^53 までしか正確に
//!   表せないため。例外は全体の版番号 [`Rev`] とセッションの累計 [`UsageTotal`] と5時間の利用枠 [`ClaudeUsage`] のトークン数で、`i64` を 54 ビットの範囲（typeshare の `I54`）
//!   として書き出す。
//! - 時刻は [`Timestamp`]（RFC 3339、UTC、秒まで）。
//! - 値のない `Option` は JSON に書かない（`skip_serializing_if`）。読むときは欠けていれば `None`。

mod activity;
mod adjacent;
mod agent_list;
mod api;
mod approval;
mod approval_offer;
mod attachment;
mod attention;
mod attention_feedback;
pub mod attention_groups;
mod attention_seen;
mod auth;
mod board;
mod bot_control;
mod bot_view;
mod calibration;
mod card_cost;
mod checkpoint;
mod claude_accounts;
mod conversation;
mod coordinator;
mod cost_ledger;
mod decision_explanation;
mod deck;
mod delegation;
mod device;
mod diff;
mod events;
mod export;
mod external_prs;
mod freshness;
mod harness;
mod host_status;
mod icon_suggest;
mod idea;
mod idea_judgment;
mod idea_triage;
mod ids;
mod limit_resume;
mod mcp_call;
mod mcp_scope;
mod mcp_server;
mod measurement;
mod merge_queue;
mod notifications;
mod overnight;
mod percent;
mod perf;
mod pr_review;
mod pressure;
mod preview;
mod project_hue;
mod project_kind;
mod project_registry;
mod release_candidate;
mod report;
mod reversal;
mod review_scores;
mod risk;
mod role_models;
mod run_tally;
mod said;
mod schedule;
mod screen_photos;
mod search_log;
mod send_queue;
mod session;
mod settings;
mod skills;
mod slow_run;
mod start_stats;
mod steps;
mod terminal;
mod thread;
mod time;
mod time_use;
mod trace;
mod track;
mod track_places;
mod ui_pick;
mod vault;
mod waiting;
mod weekly_review;

pub use activity::*;
pub use agent_list::*;
pub use api::*;
pub use approval::*;
pub use approval_offer::*;
pub use attachment::*;
pub use attention::*;
pub use attention_feedback::*;
pub use attention_seen::*;
pub use auth::*;
pub use board::*;
pub use bot_control::*;
pub use bot_view::*;
pub use calibration::*;
pub use card_cost::*;
pub use checkpoint::*;
pub use claude_accounts::*;
pub use conversation::*;
pub use coordinator::*;
pub use cost_ledger::*;
pub use decision_explanation::*;
pub use deck::*;
pub use delegation::*;
pub use device::*;
pub use diff::*;
pub use events::*;
pub use export::*;
pub use external_prs::*;
pub use freshness::*;
pub use harness::*;
pub use host_status::*;
pub use icon_suggest::*;
pub use idea::*;
pub use idea_judgment::*;
pub use idea_triage::*;
pub use ids::*;
pub use limit_resume::*;
pub use mcp_call::*;
pub use mcp_scope::*;
pub use mcp_server::*;
pub use measurement::*;
pub use merge_queue::*;
pub use notifications::*;
pub use overnight::*;
pub use percent::*;
pub use perf::*;
pub use pr_review::*;
pub use pressure::*;
pub use preview::*;
pub use project_hue::*;
pub use project_kind::*;
pub use project_registry::*;
pub use release_candidate::*;
pub use report::*;
pub use reversal::*;
pub use review_scores::*;
pub use risk::*;
pub use role_models::*;
pub use run_tally::*;
pub use said::*;
pub use schedule::*;
pub use screen_photos::*;
pub use search_log::*;
pub use send_queue::*;
pub use session::*;
pub use settings::*;
pub use skills::*;
pub use slow_run::*;
pub use start_stats::*;
pub use steps::*;
pub use terminal::*;
pub use thread::*;
pub use time::*;
pub use time_use::*;
pub use trace::*;
pub use track::*;
pub use track_places::*;
pub use ui_pick::*;
pub use vault::*;
pub use waiting::*;
pub use weekly_review::*;
