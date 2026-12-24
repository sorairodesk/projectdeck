//! 企画ごと・セッションごとの、モデルと推論の強さ（effort）の設定（`POST /v2/agent-settings`）。
//!
//! 適用の順は、セッションの設定、企画の設定、役割ごとの既定である。値がない項目は下の段を使う。
//! 保存しても Agent は起動せず、動いているセッションのモデルは変わらない。次に起動（開始・fork）する
//! ときに使う。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{IdempotencyKey, ProjectId, SessionId};

/// 推論の強さ（`claude --effort` に渡す値）。指定しなければ Claude Code の既定のままにする。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Effort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl Effort {
    pub const ALL: [Effort; 5] = [
        Effort::Low,
        Effort::Medium,
        Effort::High,
        Effort::Xhigh,
        Effort::Max,
    ];

    /// `claude --effort` に渡す値。JSON の値と同じ。
    pub fn as_str(self) -> &'static str {
        match self {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::Xhigh => "xhigh",
            Effort::Max => "max",
        }
    }
}

/// 設定を持つ先。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum SettingsTarget {
    Project(ProjectId),
    Session(SessionId),
}
crate::adjacent::adjacent_deserialize!(SettingsTarget, content = "data", {
    "project" => Project(ProjectId),
    "session" => Session(SessionId),
});

/// 1つの先に保存した設定。`model` も `effort` もない値は、設定を消した（すべて継承に戻した）ことを表し、
/// スナップショットの一覧には入らない。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentSettings {
    pub target: SettingsTarget,
    /// `claude --model` に渡す別名か ID。省くと継承する。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 省くと継承する。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
}

impl AgentSettings {
    pub fn is_empty(&self) -> bool {
        self.model.is_none() && self.effort.is_none()
    }
}

/// 1つの先の設定を、この内容に置き換える（`POST /v2/agent-settings`）。省いた項目は継承に戻す。
/// モデルが使えるかは、ここでは確かめず、起動のときに `claude` が確かめる。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetAgentSettingsRequest {
    pub target: SettingsTarget,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    pub idempotency_key: IdempotencyKey,
}

/// 1つの役割の既定。起動の要求にも、セッションと企画の設定にもない項目に使う。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RoleDefault {
    /// `claude --model` に渡す別名か ID。
    pub model: String,
    /// 省くと `--effort` を渡さず、Claude Code の既定になる。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
}

/// 選べるモデル1つと、そのモデルで選べる推論の強さ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelChoice {
    /// `claude --model` に渡す別名か ID。
    pub model: String,
    pub efforts: Vec<Effort>,
}

/// 役割ごとの既定と、画面で選べる値（`GET /v2/agent-defaults`）。役割ごとの既定は、画面で保存すると変わる
/// （[`crate::RoleModels`]、#407）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentDefaults {
    /// 普通の会話用（[`crate::SessionRole::Chat`]）。
    pub chat: RoleDefault,
    /// 作業用（[`crate::SessionRole::Work`]）。
    pub work: RoleDefault,
    /// 統括の dot（[`crate::SessionRole::Coordinator`]）。
    pub coordinator: RoleDefault,
    /// 選べるモデル。画面はこの一覧を出し、自分の一覧を持たない。保存の要求はこの一覧に限らない。
    pub models: Vec<ModelChoice>,
    /// モデルを指定しないとき（継承するとき）に選べる推論の強さ。
    pub efforts: Vec<Effort>,
}
