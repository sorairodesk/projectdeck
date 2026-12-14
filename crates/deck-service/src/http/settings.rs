//! `Settings` の区画の HTTP の振り分け。

use super::*;

pub(super) fn dispatch(
    service: &Arc<Service>,
    route: SettingsRoute,
    req: &Req,
) -> Result<Response, ApiError> {
    let Req {
        headers, payload, ..
    } = *req;
    match route {
        SettingsRoute::SetAgentSettings => {
            json(service.set_agent_settings(body(headers, payload)?)?)
        }
        SettingsRoute::GetAgentDefaults => with_etag(headers, &service.agent_defaults()),
        SettingsRoute::GetHarnesses => with_etag(headers, &service.harnesses()?),
        SettingsRoute::SetProjectHarness => {
            json(service.set_project_harness(body(headers, payload)?)?)
        }
        SettingsRoute::GetClaudeAccounts => json(service.claude_accounts()?),
        SettingsRoute::SetProjectClaudeAccount => {
            json(service.set_project_claude_account(body(headers, payload)?)?)
        }
        SettingsRoute::GetNotificationSettings => json(service.notification_settings()?),
        SettingsRoute::SetNotificationSettings => {
            json(service.set_notification_settings(body(headers, payload)?)?)
        }
        SettingsRoute::TestNotification => json(service.test_notification()?),
        SettingsRoute::GetOvernight => json(service.overnight()),
        SettingsRoute::SetOvernight => json(service.set_overnight(body(headers, payload)?)?),
        SettingsRoute::GetOvernightSummary => json(service.overnight_summary()?),
        SettingsRoute::GetAttentionLimits => json(service.attention_limits()?),
        SettingsRoute::SetAttentionLimit => {
            json(service.set_attention_limit(body(headers, payload)?)?)
        }
        SettingsRoute::ListMcpServers => json(service.mcp_servers()),
        SettingsRoute::SetMcpServer => json(service.set_mcp_server(body(headers, payload)?)?),
        SettingsRoute::DeleteMcpServer => json(service.delete_mcp_server(body(headers, payload)?)?),
        SettingsRoute::TestMcpServer => json(service.test_mcp_server(body(headers, payload)?)?),
        SettingsRoute::PreviewMcpImport => {
            json(service.preview_mcp_import(body(headers, payload)?)?)
        }
        SettingsRoute::ImportMcpServers => {
            json(service.import_mcp_servers(body(headers, payload)?)?)
        }
    }
}
