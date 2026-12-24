//! 役割ごとの既定のモデルと推論の強さを、画面から変えるところ（#407）。
//!
//! 起動のときの順は、会話・Track・企画・ハーネスの指定、画面で保存した値、設定ファイル、組み込みの既定。変えられるのは
//! Deck の画面を開いている人だけで、書き込みには [`crate::SCREEN_HEADER`] が要る。
//!
//! 今は Web 版だけが使うので、型は Swift に書き出さず（typeshare なし）、ルートも [`crate::Route`] に入れない。
//! 今の既定そのものは [`crate::AgentDefaults`] にも出る。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{Effort, SessionRole};

/// 今の既定（`GET`）と、1つの役割の保存した値の置き換え（`POST`、本文は [`SetRoleModelRequest`]）。応答は
/// どちらも [`RoleModels`]。
pub const ROLE_MODELS_PATH: &str = "/v2/role-models";
/// `/v2/role-models` での [`crate::SCREEN_HEADER`] の値。
pub const ROLE_MODELS_SCREEN: &str = "role-models";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RoleModels {
    /// 会話用・作業用・統括の順。
    pub roles: Vec<RoleModel>,
    /// 保存したファイルを読めない。画面で保存した値は使わず、書き換えも断る。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unreadable: bool,
    /// この相手には変えられないわけ。変えられるなら省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only: Option<String>,
}

/// 1つの役割の、今の既定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RoleModel {
    pub role: SessionRole,
    /// 今の既定のモデル。
    pub model: String,
    /// `model` がどこで決まったか。
    pub source: RoleModelSource,
    /// 画面で保存した推論の強さ。設定ファイルでは決められないので、省くと `--effort` を渡さない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// 画面で保存した値を外したときのモデル。
    pub base_model: String,
    /// `base_model` がどこで決まったか（`config` か `built_in`）。
    pub base_source: RoleModelSource,
}

/// 役割の既定のモデルを決めたところ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RoleModelSource {
    /// 画面で保存した値。
    Screen,
    /// サービスの設定ファイル（`chat_model`・`work_model`・`coordinator_model`）。
    Config,
    /// 組み込みの既定。
    BuiltIn,
}

/// 1つの役割の保存した値を、この内容に置き換える。省いた項目は、保存した値を外す。どちらも省くと、その役割は
/// 設定ファイル（なければ組み込み）の既定に戻る。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetRoleModelRequest {
    pub role: SessionRole,
    /// `claude --model` に渡す別名か ID。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
}
