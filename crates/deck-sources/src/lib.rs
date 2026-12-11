//! 取得の adapter（GitHub、Claude Code、Orca、Slack）。外へ書き込むのは [`GitHubIssueWriter`]（Idea の Issue 化）
//! と [`BoardWriter`]（Track の列を GitHub Projects の Status へ）と [`MergeQueueGitHub`]（マージキュー）
//! だけで、呼ぶのは deck-service だけ。
//!
//! - GitHub: [`GitHubSource`]（`gh`）。GitHub Projects との同期は [`GitHubBoards`]。`gh` のアカウントは
//!   GitHub の owner ごとに [`GhAccounts`] で選ぶ。
//! - Claude Code: [`ClaudeAgentsSource`]（`claude agents --json`）と、会話の記録を読む
//!   [`TranscriptReader`]。[`ClaudeSessions`] が2つを合わせる。
//! - Orca: [`OrcaCli`]（Orca の窓の読み取りだけ）。
//! - Slack: [`SlackReader`]（設定で決めたチャンネルの読み取りだけ）。

mod accounts;
mod base;
mod board;
mod claude;
mod command;
pub mod conformance;
pub mod fake;
mod github;
mod issue_writer;
mod merge_queue;
mod orca;
mod sessions;
mod slack;
#[cfg(test)]
mod testing;
mod transcript;

pub use accounts::{AccountRunner, GH_CONFIG_DIR, GH_TOKEN_VARS, GhAccounts};
pub use base::*;
pub use board::GitHubBoards;
pub use claude::ClaudeAgentsSource;
pub use command::{SystemRunner, stop_commands};
pub use github::{GitHubBoard, GitHubSource, ProjectConfig};
pub use issue_writer::GitHubIssueWriter;
pub use merge_queue::{GitHubMergeQueue, MergeQueueGitHub, QueuePr, ReviewMaterial};
pub use orca::{OrcaCli, OrcaInventory, OrcaItemQuestion, OrcaPolicy, OrcaTranscript};
pub use sessions::ClaudeSessions;
pub use slack::{
    SLACK_API, SLACK_MAX_MESSAGES, SlackApi, SlackChannel, SlackMe, SlackMessage, SlackPage,
    SlackReader, SlackResponse, SlackTs, SlackWeb, SlackWindow, check_scopes,
};
pub use transcript::{
    EncodedAttachment, Exclusions, MAX_TRANSCRIPT_LINE, TranscriptBlock, TranscriptReader,
    TranscriptSummary, Visibility,
};
