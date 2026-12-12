//! 企画ごとに選ぶハーネス（#296、docs/harness.md）。
//!
//! ハーネスは AI の構成の別リポジトリ（設定の `agent_repos`）の `harnesses/<名前>/` に置く。選ぶのは
//! 利用者だけで（画面と API）、統括 bot と作業セッションの道具からは変えない。選んだハーネスは、次に
//! 起動するセッションから効く。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{IdempotencyKey, ProjectId, Timestamp};

/// 選んだハーネス：別リポジトリの名前（設定の `agent_repos` の `name`）と、ハーネスの名前（フォルダの名前）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct HarnessRef {
    pub repo: String,
    pub name: String,
}

/// 今選べるハーネス1つ（別リポジトリの今の `current` の commit で確かめたもの）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HarnessChoice {
    pub harness: HarnessRef,
    /// 確かめた commit の ID（16進）。
    pub commit: String,
    /// ハーネスに書いた短い説明。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// 企画が選んでいるハーネス。選んでいない企画は、組み込みのハーネスで動く。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectHarness {
    pub project: ProjectId,
    pub harness: HarnessRef,
    pub updated_at: Timestamp,
}

/// 選べるハーネスと、企画ごとの選択（`GET /v2/harnesses`、`POST /v2/project-harness` の応答）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HarnessesResponse {
    /// 今選べるもの（別リポジトリの設定の順、その中は名前の順）。
    pub choices: Vec<HarnessChoice>,
    /// 企画ごとの選択（企画の ID の順）。選んだハーネスが今読めなくても残す（その企画の作業は始めずに
    /// 判断待ちにする）。
    pub selected: Vec<ProjectHarness>,
}

/// 企画のハーネスを選ぶ・既定に戻す（`POST /v2/project-harness`）。選べるのは `choices` にあるものだけ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetProjectHarnessRequest {
    pub project: ProjectId,
    /// 省くと組み込みのハーネスに戻す。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<HarnessRef>,
    pub idempotency_key: IdempotencyKey,
}
