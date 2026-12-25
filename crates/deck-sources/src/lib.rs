//! 取得の adapter（GitHub、Claude Code、Slack。Orca は引き継ぎ用）。外へ書き込むのは
//! [`GitHubIssueWriter`]（Idea の Issue 化と、Idea の保留・見送りのコメントとラベル）と
//! [`BoardWriter`]（Track の列を GitHub Projects の Status へ）と [`MergeQueueGitHub`]（マージキュー）
//! と [`ReleaseGitHub`]（main への Draft の PR）だけで、呼ぶのは deck-service だけ。
//!
//! - GitHub: [`GitHubSource`]（`gh`）。GitHub Projects との同期は [`GitHubBoards`]。`gh` のアカウントは
//!   GitHub の owner ごとに [`GhAccounts`] で選ぶ。読み書きする企画の一覧は [`ProjectCatalog`] を共有し、
//!   動いたまま入れ替えられる。
//! - Claude Code: [`ClaudeAgentsSource`]（`claude agents --json`）と、会話の記録を読む
//!   [`TranscriptReader`]。[`ClaudeSessions`] が2つを合わせる。
//! - Orca: `OrcaCli`（Orca から Deck への引き継ぎの読み取りだけ。feature `orca-import` のときだけ入る）。
//! - Slack: [`SlackReader`]（設定で決めたチャンネルの読み取りだけ）。

mod accounts;
mod base;
mod board;
mod branch_ci;
mod catalog;
mod claude;
mod command;
pub mod conformance;
pub mod fake;
mod github;
mod issue_writer;
mod merge_queue;
#[cfg(feature = "orca-import")]
pub mod orca;
mod path_policy;
mod release;
mod repo_check;
mod sessions;
mod slack;
mod squash_body;
#[cfg(test)]
mod testing;
mod transcript;

pub use accounts::{AccountRunner, GH_CONFIG_DIR, GH_TOKEN_VARS, GhAccounts};
pub use base::*;
pub use board::GitHubBoards;
pub use branch_ci::{BranchCi, BranchRun, GitHubBranchCi, RunEnd, RunJobs};
pub use catalog::{CatalogSnapshot, ProjectCatalog};
pub use claude::{CLAUDE_CONFIG_DIR, CLAUDE_TOKEN_VARS, ClaudeAgentsSource};
pub use command::{SystemRunner, stop_commands, stopping_commands};
pub use github::{GitHubBoard, GitHubSource, ProjectConfig};
pub use issue_writer::{GitHubIssueWriter, PostedComment, write_mark};
pub use merge_queue::{
    AutoMerge, BranchState, ChecksSummary, GitHubMergeQueue, MergeQueueGitHub, OPEN_PRS_MAX,
    PrBranch, PrCommit, QueuePr, ReviewMaterial, WEB_FLOW,
};
#[cfg(feature = "orca-import")]
pub use orca::{OrcaCli, OrcaInventory, OrcaItemQuestion, OrcaTranscript};
pub use path_policy::PathPolicy;
pub use release::{
    GitHubRelease, ReleaseDraft, ReleaseGitHub, ReleaseMaterial, ReleasePr, release_branch,
};
pub use repo_check::{RepoFacts, RepoLookup, look_up_repo};
pub use sessions::ClaudeSessions;
pub use slack::{
    SLACK_API, SLACK_MAX_MESSAGES, SlackApi, SlackChannel, SlackMe, SlackMessage, SlackPage,
    SlackReader, SlackResponse, SlackTs, SlackWeb, SlackWindow, check_scopes,
};
pub use transcript::{
    EncodedAttachment, Exclusions, MAX_TRANSCRIPT_LINE, TranscriptBlock, TranscriptReader,
    TranscriptSummary, Visibility,
};
