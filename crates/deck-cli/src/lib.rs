//! 取り込みや dot の補助に使う CLI。サービスの API を呼ぶだけで、依存してよい workspace の crate は
//! deck-api だけ。
//!
mod args;
mod base;
mod board;
mod http;
mod report;
mod review_scores;
mod search_stats;
mod thread;

pub use base::*;
pub use board::*;
pub use report::*;
pub use review_scores::*;
pub use search_stats::*;
pub use thread::*;
