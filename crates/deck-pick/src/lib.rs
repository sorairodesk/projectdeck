//! 画面の要素を選んで修正の指示を出す部品。
//!
//! 画面の側は host 要素を1つ置いて [`mount`] を呼ぶだけにする。context の取得、選ぶ状態、指示の欄、
//! 送信はこの crate が持ち、host 要素の shadow DOM に描く。画面の側の状態には頼らない。
//!
//! 値の組み立て（[`selector`]）と欄の判断（[`base`]）は DOM を使わず、native の試験にかける。
//!
//! 画像は貼るか落とすほか、欄の「画面を撮る」でこのタブを1枚撮り、選んだ要素の周りを切り抜いて
//! 添えられる。画面共有の API を使うので、https か localhost で開いた
//! デスクトップのブラウザだけで出し、撮るたびにブラウザが許可を聞く。
//!
//! deck-web の外の、別のオリジンの画面でも使える。その場合は `page` の feature を付け、
//! 単体の bundle として読み込む入口（`page`）を使う。

pub mod base;
pub mod paths;
pub mod quote;
pub mod selector;

#[cfg(target_arch = "wasm32")]
mod capture;
#[cfg(target_arch = "wasm32")]
mod dom;
#[cfg(target_arch = "wasm32")]
pub mod embed;
#[cfg(target_arch = "wasm32")]
mod net;
#[cfg(all(target_arch = "wasm32", feature = "page"))]
pub mod page;
#[cfg(target_arch = "wasm32")]
mod picker;
#[cfg(target_arch = "wasm32")]
mod view;

#[cfg(target_arch = "wasm32")]
pub use picker::{Options, Picker, Status, mount};
