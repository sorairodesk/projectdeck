//! 取り込みや dot の補助に使う CLI。サービスの API を呼ぶだけで、依存してよい workspace の crate は
//! deck-api だけ。
//!
mod args;
mod attention;
mod attention_stats;
mod base;
mod board;
mod completion;
mod cost;
mod export;
mod http;
mod idea;
mod mcp_calls;
mod measurement;
mod overnight;
mod perf;
mod queue;
mod report;
mod review_scores;
mod search;
mod search_stats;
mod thread;
mod track;
mod weekly;

pub use attention::*;
pub use attention_stats::*;
pub use base::*;
pub use board::*;
pub use completion::*;
pub use cost::*;
pub use export::*;
pub use idea::*;
pub use mcp_calls::*;
pub use measurement::*;
pub use overnight::*;
pub use perf::*;
pub use queue::*;
pub use report::*;
pub use review_scores::*;
pub use search::*;
pub use search_stats::*;
pub use thread::*;
pub use track::*;
pub use weekly::*;
