//! 企画ごとの Claude のアカウントを画面と API で選ぶ（#646、docs/claude-accounts.md）。
//!
//! アカウントの一覧（名前と端末ごとのフォルダ）は設定の隣の `claude-accounts.json` に書く。画面と API で
//! 選ぶのは企画とアカウントの対応だけで、選んだものはファイルの対応より先に使う。選ぶのは利用者だけで
//! （画面と API）、統括 bot と作業セッションの道具からは変えない。選んだアカウントは、次に起動する
//! セッションから効く（前のセッションの再開と fork は、そのセッションを起こしたアカウントで起こす）。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{IdempotencyKey, ProjectId};

/// 企画のアカウントをどこで決めたか。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClaudeAccountSource {
    /// 画面か API で選んだ。
    Screen,
    /// `claude-accounts.json` の `projects` に書いた。
    File,
}

/// 企画の今のアカウント。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectClaudeAccount {
    pub project: ProjectId,
    /// アカウントの名前。省くと、その端末の既定のログイン（画面で「既定のログイン」を選んだ）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    pub source: ClaudeAccountSource,
}

/// 選べるアカウントと、企画ごとの今の選択（`GET /v2/claude-accounts`、`POST /v2/project-claude-account`
/// の応答）。フォルダの道のりは返さない。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClaudeAccountsResponse {
    /// `claude-accounts.json` に書いたアカウントの名前（名前の順）。ファイルがなければ空。
    pub accounts: Vec<String>,
    /// 企画ごとの今の選択（企画の ID の順）。画面で選んだか、ファイルに書いた企画だけ。ない企画は既定の
    /// ログインで動く。選んだアカウントが今のファイルになくても残す（その企画の作業は始めずに判断待ち
    /// にする）。
    pub selected: Vec<ProjectClaudeAccount>,
}

/// 企画のアカウントを選ぶ（`POST /v2/project-claude-account`）。`account` も `default_login` も
/// 省くと、画面の選択を外してファイルの対応に戻す。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetProjectClaudeAccountRequest {
    pub project: ProjectId,
    /// 選ぶアカウントの名前（[`ClaudeAccountsResponse::accounts`] にあるもの）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// 既定のログインで動かす（ファイルに書いた対応も使わない）。`account` とは一緒に送らない。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub default_login: bool,
    pub idempotency_key: IdempotencyKey,
}
