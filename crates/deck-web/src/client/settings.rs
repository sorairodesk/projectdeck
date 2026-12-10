use deck_api::{
    AgentDefaults, AgentSettings, Effort, SetAgentSettingsRequest, SettingsRoute, SettingsTarget,
};

use super::{ClientError, json_call, json_text, new_key};

/// 役割ごとの既定と、選べるモデルと推論の強さ（`GET /v2/agent-defaults`）。
pub async fn fetch_agent_defaults() -> Result<AgentDefaults, ClientError> {
    json_call("GET", SettingsRoute::GetAgentDefaults.path(), None).await
}

/// 企画かセッションの設定を保存する（`POST /v2/agent-settings`）。両方 `None` なら継承に戻る。
pub async fn set_agent_settings(
    target: SettingsTarget,
    model: Option<String>,
    effort: Option<Effort>,
) -> Result<AgentSettings, ClientError> {
    let body = json_text(&SetAgentSettingsRequest {
        target,
        model,
        effort,
        idempotency_key: new_key(),
    })?;
    json_call("POST", SettingsRoute::SetAgentSettings.path(), Some(body)).await
}
