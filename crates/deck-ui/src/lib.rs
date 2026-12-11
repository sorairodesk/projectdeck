//! egui の Web の閲覧窓口。範囲は二層 Deck、Issue と PR の閲覧、判断待ちへの回答まで。
//! サービスの API を呼ぶだけで、依存してよい workspace の crate は deck-api だけ。
//!
//! - [`model`]：画面の状態の遷移（egui に依存しない）
//! - [`wire`]：API の要求と応答を HTTP との間で変換する
//! - [`ui`]：egui の画面
//! - `native`・`web`：[`DeckClient`] の実装（native は HTTP、WASM はブラウザの fetch）

mod base;
#[cfg(any(test, feature = "demo"))]
pub mod demo;
pub mod fake;
pub mod model;
#[cfg(not(target_arch = "wasm32"))]
pub mod native;
pub mod ui;
#[cfg(target_arch = "wasm32")]
mod web;
pub mod wire;

pub use base::*;
