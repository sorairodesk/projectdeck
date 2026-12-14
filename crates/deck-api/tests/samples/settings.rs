//! settings の見本。値はすべて架空。

use deck_api::*;
use serde_json::Value;

use super::{
    Case, at, case, decision_attention, envelope, permission_attention, schema, session_settings,
};

pub fn cases() -> Vec<Case> {
    vec![
        case(
            "event_agent_settings_updated",
            envelope(1214, DeckEvent::AgentSettingsUpdated(session_settings())),
        ),
        case(
            "set_agent_settings_request",
            SetAgentSettingsRequest {
                target: SettingsTarget::Project(ProjectId("project-deck".into())),
                model: Some("opus".into()),
                effort: Some(Effort::Xhigh),
                idempotency_key: IdempotencyKey("9b2d6c1e-settings-0001".into()),
            },
        ),
        case("agent_settings", session_settings()),
        case(
            "harnesses_response",
            HarnessesResponse {
                choices: vec![HarnessChoice {
                    harness: hackathon(),
                    commit: "0123456789abcdef0123456789abcdef01234567".into(),
                    description: Some("ハッカソン用".into()),
                }],
                selected: vec![ProjectHarness {
                    project: ProjectId("project-deck".into()),
                    harness: hackathon(),
                    updated_at: at("2026-12-01T09:30:00Z"),
                }],
            },
        ),
        case(
            "set_project_harness_request",
            SetProjectHarnessRequest {
                project: ProjectId("project-deck".into()),
                harness: Some(hackathon()),
                idempotency_key: IdempotencyKey("9b2d6c1e-harness-0001".into()),
            },
        ),
        case(
            "claude_accounts_response",
            ClaudeAccountsResponse {
                accounts: vec!["lab".into(), "work".into()],
                selected: vec![
                    ProjectClaudeAccount {
                        project: ProjectId("basketstar".into()),
                        account: Some("lab".into()),
                        source: ClaudeAccountSource::Screen,
                    },
                    ProjectClaudeAccount {
                        project: ProjectId("project-deck".into()),
                        account: None,
                        source: ClaudeAccountSource::Screen,
                    },
                    ProjectClaudeAccount {
                        project: ProjectId("thesis".into()),
                        account: Some("work".into()),
                        source: ClaudeAccountSource::File,
                    },
                ],
            },
        ),
        case(
            "set_project_claude_account_request",
            SetProjectClaudeAccountRequest {
                project: ProjectId("basketstar".into()),
                account: Some("lab".into()),
                default_login: false,
                idempotency_key: IdempotencyKey("9b2d6c1e-account-0001".into()),
            },
        ),
        case(
            "attention_limits",
            AttentionLimits {
                default_hold_limit: DEFAULT_ATTENTION_HOLD_LIMIT,
                limits: vec![ProjectAttentionLimit {
                    project: ProjectId("project-deck".into()),
                    hold_limit: 5,
                    daily_target: Some(20),
                    updated_at: at("2026-12-01T09:30:00Z"),
                }],
                held: vec![HeldProject {
                    project: ProjectId("project-deck".into()),
                    open: 6,
                    limit: 5,
                    since: Some(at("2026-12-01T09:40:00Z")),
                }],
            },
        ),
        case(
            "set_attention_limit_request",
            SetAttentionLimitRequest {
                project: ProjectId("project-deck".into()),
                hold_limit: Some(5),
                daily_target: Some(20),
                idempotency_key: IdempotencyKey("9b2d6c1e-limit-0001".into()),
            },
        ),
        case(
            "notification_settings",
            NotificationSettings {
                enabled: true,
                server: "https://ntfy.sh".into(),
                topic: Some("deck-7f3a9c".into()),
                uses_token: false,
                detail: false,
                click: Some("http://100.64.0.10:18765/web/".into()),
                delay_secs: 10,
                renotify_after_minutes: 240,
                renotify_max: 2,
                changed_on_screen: true,
                last: Some(NotificationAttempt {
                    at: at("2026-12-01T09:31:00Z"),
                    test: true,
                    ok: false,
                    error: Some("curl が 6 で終わった: Could not resolve host".into()),
                }),
            },
        ),
        case(
            "notification_attempt",
            NotificationAttempt {
                at: at("2026-12-01T09:32:00Z"),
                test: true,
                ok: true,
                error: None,
            },
        ),
        case(
            "overnight_mode",
            OvernightMode {
                active: Some(OvernightSpan {
                    since: at("2026-12-01T14:30:00Z"),
                    until: at("2026-12-01T23:00:00Z"),
                }),
                last: Some(OvernightSpan {
                    since: at("2026-11-30T15:10:00Z"),
                    until: at("2026-11-30T22:40:00Z"),
                }),
            },
        ),
        case(
            "overnight_summary",
            OvernightSummary {
                night: OvernightSpan {
                    since: at("2026-11-30T15:10:00Z"),
                    until: at("2026-11-30T22:40:00Z"),
                },
                waiting: vec![],
                decided: vec![permission_attention()],
                undo: vec![OvernightUndo {
                    attention: permission_attention().id,
                    how: "作業のセッションがした変更は、その作業のブランチで Git の revert で戻せます。"
                        .into(),
                }],
                declined: vec![],
                timed_out: vec![decision_attention()],
                notices: vec![],
            },
        ),
        case(
            "set_overnight_request",
            SetOvernightRequest {
                on: true,
                until: Some(at("2026-12-01T23:00:00Z")),
            },
        ),
        case(
            "set_notification_settings_request",
            SetNotificationSettingsRequest {
                enabled: Some(true),
                topic: Some("deck-7f3a9c".into()),
                click: Some(String::new()),
                delay_secs: Some(30),
                ..Default::default()
            },
        ),
        case(
            "mcp_server_list",
            McpServerList {
                servers: vec![
                    McpServer {
                        name: "example-files".into(),
                        transport: McpTransport::Stdio,
                        command: Some("npx".into()),
                        args: vec!["-y".into(), "example-mcp-server".into()],
                        url: None,
                        env: vec!["EXAMPLE_API_KEY".into()],
                        headers: vec![],
                        last_test: Some(mcp_server_test()),
                    },
                    McpServer {
                        name: "example-remote".into(),
                        transport: McpTransport::Http,
                        command: None,
                        args: vec![],
                        url: Some("https://mcp.example.com/mcp".into()),
                        env: vec![],
                        headers: vec!["Authorization".into()],
                        last_test: None,
                    },
                ],
            },
        ),
        case(
            "set_mcp_server_request",
            SetMcpServerRequest {
                name: "example-remote".into(),
                previous_name: Some("example-remote".into()),
                transport: McpTransport::Http,
                command: None,
                args: vec![],
                url: Some("https://mcp.example.com/mcp".into()),
                env: vec![],
                headers: vec![
                    McpSecretEntry {
                        name: "Authorization".into(),
                        value: None,
                    },
                    McpSecretEntry {
                        name: "X-Example".into(),
                        value: Some("${EXAMPLE_VALUE}".into()),
                    },
                ],
            },
        ),
        case(
            "mcp_server_name_request",
            McpServerNameRequest {
                name: "example-files".into(),
            },
        ),
        case("mcp_server_test", mcp_server_test()),
        case(
            "mcp_import_request",
            McpImportRequest {
                source: McpImportSource::Pasted,
                text: Some(r#"{"mcpServers":{"github":{"command":"npx"}}}"#.into()),
                keys: vec!["0/github".into()],
            },
        ),
        case(
            "mcp_import_preview",
            McpImportPreview {
                candidates: vec![
                    McpImportCandidate {
                        key: "0/github".into(),
                        name: "github".into(),
                        origin: "貼った設定".into(),
                        transport: Some(McpTransport::Stdio),
                        target: "npx -y @modelcontextprotocol/server-github".into(),
                        env: vec!["GITHUB_TOKEN".into()],
                        headers: vec![],
                        exists: true,
                        problem: None,
                    },
                    McpImportCandidate {
                        key: "0/old".into(),
                        name: "old".into(),
                        origin: "貼った設定".into(),
                        transport: None,
                        target: "https://example.com/sse".into(),
                        env: vec![],
                        headers: vec![],
                        exists: false,
                        problem: Some("sse のつなぎ方はまだ扱えない".into()),
                    },
                ],
            },
        ),
        case(
            "agent_defaults",
            AgentDefaults {
                chat: RoleDefault {
                    model: "sonnet".into(),
                    effort: None,
                },
                work: RoleDefault {
                    model: "sonnet".into(),
                    effort: None,
                },
                coordinator: RoleDefault {
                    model: "opus".into(),
                    effort: Some(Effort::High),
                },
                models: vec![ModelChoice {
                    model: "opus".into(),
                    efforts: vec![Effort::Low, Effort::Medium, Effort::High],
                }],
                efforts: Effort::ALL.to_vec(),
            },
        ),
    ]
}

fn mcp_server_test() -> McpServerTest {
    McpServerTest {
        at: at("2026-12-01T09:00:00Z"),
        ok: true,
        duration_ms: 840,
        server_name: Some("example-mcp-server".into()),
        server_version: Some("1.2.0".into()),
        protocol_version: Some("2025-06-18".into()),
        tools: vec!["read_file".into(), "list_directory".into()],
        tool_count: 2,
        error: None,
    }
}

fn hackathon() -> HarnessRef {
    HarnessRef {
        repo: "skills".into(),
        name: "hackathon".into(),
    }
}

pub fn root_schemas() -> Vec<(String, Value)> {
    vec![
        schema::<HarnessesResponse>(),
        schema::<SetProjectHarnessRequest>(),
        schema::<ClaudeAccountsResponse>(),
        schema::<SetProjectClaudeAccountRequest>(),
        schema::<AttentionLimits>(),
        schema::<SetAttentionLimitRequest>(),
        schema::<AgentDefaults>(),
        schema::<SetAgentSettingsRequest>(),
        schema::<AgentSettings>(),
        schema::<NotificationSettings>(),
        schema::<NotificationAttempt>(),
        schema::<SetNotificationSettingsRequest>(),
        schema::<OvernightMode>(),
        schema::<SetOvernightRequest>(),
        schema::<OvernightSummary>(),
        schema::<McpServerList>(),
        schema::<SetMcpServerRequest>(),
        schema::<McpServerNameRequest>(),
        schema::<McpServerTest>(),
        schema::<McpImportRequest>(),
        schema::<McpImportPreview>(),
    ]
}
