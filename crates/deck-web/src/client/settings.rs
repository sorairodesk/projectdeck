use deck_api::{
    AgentDefaults, AgentSettings, AttentionLimits, Effort, HarnessRef, HarnessesResponse,
    NotificationAttempt, NotificationSettings, ProjectId, ROLE_MODELS_PATH, ROLE_MODELS_SCREEN,
    RoleModels, SetAgentSettingsRequest, SetAttentionLimitRequest, SetNotificationSettingsRequest,
    SetProjectHarnessRequest, SetRoleModelRequest, SettingsRoute, SettingsTarget,
};

use super::{ClientError, json_call, json_text, new_key, screen_call};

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

/// 選べるハーネスと、企画ごとの選択（`GET /v2/harnesses`）。
pub async fn fetch_harnesses() -> Result<HarnessesResponse, ClientError> {
    json_call("GET", SettingsRoute::GetHarnesses.path(), None).await
}

/// 企画のハーネスを選ぶ。`None` なら組み込みに戻す（`POST /v2/project-harness`）。
pub async fn set_project_harness(
    project: ProjectId,
    harness: Option<HarnessRef>,
) -> Result<HarnessesResponse, ClientError> {
    let body = json_text(&SetProjectHarnessRequest {
        project,
        harness,
        idempotency_key: new_key(),
    })?;
    json_call("POST", SettingsRoute::SetProjectHarness.path(), Some(body)).await
}

/// 選べる Claude のアカウントと、企画ごとの今の選択（`GET /v2/claude-accounts`、#646）。
pub async fn fetch_claude_accounts() -> Result<deck_api::ClaudeAccountsResponse, ClientError> {
    json_call("GET", SettingsRoute::GetClaudeAccounts.path(), None).await
}

/// 企画の Claude のアカウントを選ぶ（`POST /v2/project-claude-account`、#646）。`account` も
/// `default_login` もなければ、ファイルの対応に戻す。
pub async fn set_project_claude_account(
    project: ProjectId,
    account: Option<String>,
    default_login: bool,
) -> Result<deck_api::ClaudeAccountsResponse, ClientError> {
    let body = json_text(&deck_api::SetProjectClaudeAccountRequest {
        project,
        account,
        default_login,
        idempotency_key: new_key(),
    })?;
    json_call(
        "POST",
        SettingsRoute::SetProjectClaudeAccount.path(),
        Some(body),
    )
    .await
}

/// 企画ごとの判断待ちの上限と1日の目安、いま止めている企画（`GET /v2/attention-limits`、#272）。
pub async fn fetch_attention_limits() -> Result<AttentionLimits, ClientError> {
    json_call("GET", SettingsRoute::GetAttentionLimits.path(), None).await
}

/// 企画の判断待ちの上限と1日の目安を決める。両方 `None` なら設定を消して既定に戻す
/// （`POST /v2/attention-limits`）。
pub async fn set_attention_limit(
    project: ProjectId,
    hold_limit: Option<u32>,
    daily_target: Option<u32>,
) -> Result<AttentionLimits, ClientError> {
    let body = json_text(&SetAttentionLimitRequest {
        project,
        hold_limit,
        daily_target,
        idempotency_key: new_key(),
    })?;
    json_call("POST", SettingsRoute::SetAttentionLimit.path(), Some(body)).await
}

/// 判断待ちの通知（ntfy）の設定と、最後に送った結果（`GET /v2/notification-settings`）。
pub async fn fetch_notification_settings() -> Result<NotificationSettings, ClientError> {
    json_call("GET", SettingsRoute::GetNotificationSettings.path(), None).await
}

/// 答えのない判断待ちを知らせ直した回の履歴（`GET /v2/renotify-log`、#237）。新しい順。
pub async fn fetch_renotify_log() -> Result<deck_api::RenotifyLog, ClientError> {
    json_call("GET", deck_api::RENOTIFY_LOG_PATH, None).await
}

/// 通知の設定を変える（`POST /v2/notification-settings`）。省いた項目は変わらない。
pub async fn set_notification_settings(
    request: &SetNotificationSettingsRequest,
) -> Result<NotificationSettings, ClientError> {
    let body = json_text(request)?;
    json_call(
        "POST",
        SettingsRoute::SetNotificationSettings.path(),
        Some(body),
    )
    .await
}

/// 今の設定でテストの通知を1通送る（`POST /v2/notification-settings/test`）。
pub async fn test_notification() -> Result<NotificationAttempt, ClientError> {
    json_call("POST", SettingsRoute::TestNotification.path(), None).await
}

/// 役割ごとの今の既定と、どこで決まったか（`GET /v2/role-models`、#407）。
pub async fn fetch_role_models() -> Result<RoleModels, ClientError> {
    screen_call(ROLE_MODELS_PATH, ROLE_MODELS_SCREEN, None).await
}

/// 1つの役割の、画面で保存した既定を置き換える。何度送っても同じ状態になるので、鍵は付けない。
pub async fn set_role_model(request: SetRoleModelRequest) -> Result<RoleModels, ClientError> {
    let body = json_text(&request)?;
    screen_call(ROLE_MODELS_PATH, ROLE_MODELS_SCREEN, Some(body)).await
}
