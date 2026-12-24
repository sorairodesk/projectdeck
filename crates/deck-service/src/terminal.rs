//! 作業場所で開くターミナル（#170）の土台。
//!
//! ここは部品だけ。開かせてよいかと、いつ閉じるかをまとめて決めるのは `service/terminals.rs`、口（API と
//! WebSocket）は `http/terminals.rs`。画面は deck-web の `view/terminal.rs` と `terminal/`。OS に触れるのは [`pty`] と、ファイルを
//! 読み書きする [`settings`]・[`log`] だけで、ほかは呼ぶ側が集めた事実と今の時刻を受け取って、決まりどおりの
//! 答えを返す。
//!
//! - [`settings`]：全体とエージェントの分のスイッチ。既定は無効。
//! - [`access`]：要求が人のものかトークンのものかと、相手の端末に触れてよいか。
//! - [`limits`]：PC ごとの同時の数。
//! - [`lifecycle`]：いつ知らせ、いつ閉じるか。
//! - [`ring`]：つなぎ直しに使う、溜めた出力。
//! - [`mod@env`]：シェルに渡す環境変数。
//! - [`pty`]：擬似端末につないだシェル。起こす、読む、打つ、閉じる。
//! - [`log`]：いつ・だれが・どこで開いて閉じたかの記録。中身は残さない。
//!
//! 中心になる決まりは2つ。人もエージェントも、今の認証を通っていれば追加の確認なしで開ける。
//! ただし、トークンの要求は、人が開いた端末を見ることも打つこともできない。

pub mod access;
pub mod env;
pub mod lifecycle;
pub mod limits;
pub mod log;
pub mod pty;
pub mod ring;
pub mod settings;
