//! Deck 内 bot の一時停止（#773、設計書 v3.2）。
//!
//! - [`scope`]：作業範囲の正規化・競合・被覆（純粋）。
//! - [`state`]・[`machine`]：永続する制御状態と、4状態の遷移（純粋）。
//! - [`ledger`]：外部発行台帳・別承認・grant・閲覧委任の型。
//! - [`ports`]：GitHub・ホストへの口（配線がなければ失敗する既定つき）。
//! - [`boots`]：Service の起動の記録と、前の Service の実行が残っていないかの判定。
//! - [`close`]：結果の分からない書き込みを、所有者が確かめて閉じる口。
//! - [`keep`]：終わった台帳の行を消す条件。
//! - [`floor`]：この版の表を知らない版に、保存先を開かせてはいけない間の決まり。
//! - [`ops`]：`Service` への組み込み（読み込み・フェンス・コマンド・停止の進行）。
//! - [`gate`]：起動・送信の門と、ロックを取らずに読める局面・保護範囲の写し。
//! - [`issuance`]：外部発行の前後に挟む台帳の記録と、照合・回収。
//! - [`ideas`]：足すとよいテストの案の行と、台帳とのつなぎ。
//! - [`tools`]：統括 bot の道具（Issue の作成・コメント・ラベル・看板の列）の書き込みの入口。
//! - [`writes`]：マージキューの定期の処理の書き込み（外す操作と Issue の作成を含む）の入口と、その照合。
//!
//! 停止対象は Deck 内の統括 bot と、統括 bot が所有する開発の起動・再開・指示・新規判断・書き込みだけ。
//! deck-agent 全体・Deck サービス・登録済み実行役・外部エージェント・独立した読み取りは止めない。

mod boots;
mod close;
mod floor;
pub(crate) mod gate;
pub(crate) mod ideas;
mod issuance;
mod keep;
pub(crate) mod ledger;
pub(crate) mod machine;
mod ops;
pub mod ports;
pub mod scope;
pub(crate) mod state;
mod tools;
mod writes;

pub(in crate::service) use boots::LeftBehind;
pub(crate) use issuance::{IssueResult, IssueTarget, IssueTicket};
pub use ops::BotActor;
pub(crate) use ops::{BotRuntime, Opening};
pub(crate) use ops::{fenced, held, is_pause_refusal};
pub use scope::PartitionRegistry;
pub(crate) use tools::{ToolSet, ToolTarget, issue_failed};
pub(crate) use writes::{FollowUp, NewIssue, NotCreated, Tracked, Withdraw, WriteOp, WriteTarget};
