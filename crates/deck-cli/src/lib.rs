//! 取り込みや dot の補助に使う CLI。サービスの API を呼ぶだけで、依存してよい workspace の crate は
//! deck-api だけ。
//!
mod args;
mod attention;
mod base;
mod board;
mod http;
mod report;
mod thread;
mod track;

pub use attention::*;
pub use base::*;
pub use board::*;
pub use report::*;
pub use thread::*;
pub use track::*;
