//! 取り込みや dot の補助に使う CLI。サービスの API を呼ぶだけで、依存してよい workspace の crate は
//! deck-api だけ。
//!
mod args;
mod base;
mod http;
mod report;
mod thread;

pub use base::*;
pub use report::*;
pub use thread::*;
