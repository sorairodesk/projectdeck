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
            "set_pressure_policy_request",
            pressure_request(),
        ),
        case("attention_pressure_policy_snapshot", pressure_snapshot()),
        case("attention_pressure_response", pressure_response()),
        case(
            "attention_pressure_query",
            AttentionPressureQuery {
                project: ProjectId("project-deck".into()),
            },
        ),
        case(
            "pressure_error_body",
            PressureFailure::new(
                PressureErrorCode::InvalidPressurePolicy,
                "l1_trigger は 1 以上にする（0 は不可。削除は null）",
            )
            .body(),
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
        schema::<SetPressurePolicyRequest>(),
        schema::<AttentionPressurePolicySnapshot>(),
        schema::<AttentionPressureResponse>(),
        schema::<AttentionPressureQuery>(),
        schema::<PressureErrorBody>(),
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

/// 数値欄は省略／null／値の3状態を持つ。見本は、値・明示 null・省略を1つずつ含める。
fn pressure_request() -> SetPressurePolicyRequest {
    SetPressurePolicyRequest {
        l1_trigger: Patch::Value(5),
        l1_release_below_or_at: Patch::Null,
        l2_trigger: Patch::Value(8),
        confirmed_hold_limit: Patch::Value(10),
        accept_adjacent_threshold: false,
        ..SetPressurePolicyRequest::new(Mode::Enforce, "9b2d6c1e-pressure-0001")
    }
}

fn pressure_policy() -> PressurePolicy {
    PressurePolicy {
        mode: Mode::Observe,
        l1: Some(StagePolicy {
            trigger: 5,
            release_below_or_at: Some(3),
            release_source: Some(ReleaseSource::Default),
        }),
        l2: None,
        l3: StagePolicy {
            trigger: 10,
            release_below_or_at: None,
            release_source: None,
        },
        effective_hold_limit: 10,
        daily_target: Some(20),
        max_concurrent_auto_generations: None,
    }
}

fn pressure_snapshot() -> AttentionPressurePolicySnapshot {
    AttentionPressurePolicySnapshot {
        project: ProjectId("project-deck".into()),
        config_generation: 3,
        policy: pressure_policy(),
        needs_hold_limit_confirmation: true,
        blocked_stages: vec![Stage::L2],
    }
}

fn pressure_response() -> AttentionPressureResponse {
    let now = at("2026-12-18T10:00:00Z");
    let count = |value: u64| MetricReading::complete(value, MetricUnit::Count, now);
    let reason = PressureReason {
        reason_code: ReasonCode::QueuePressure,
        scope: ReasonScope::NewPolicy,
        effect: ReasonEffect::Warn,
        stage: Some(Stage::L1),
        metric: Some(MetricName::AdmissionCount),
        observed: Some(6),
        threshold: Some(MetricThreshold {
            op: CompareOp::Gte,
            value: 5,
        }),
        since: Some(at("2026-12-18T09:50:00Z")),
        release: ReleaseCondition {
            kind: ReleaseKind::Metric,
            metric: Some(MetricName::AdmissionCount),
            threshold: Some(MetricThreshold {
                op: CompareOp::Lte,
                value: 3,
            }),
            action: None,
            expires_at: None,
            text: "判断待ち＋予約が 3 件以下になれば再判定".into(),
        },
    };
    let not_supported = PressureReason {
        reason_code: ReasonCode::GeneratorNotSupported,
        scope: ReasonScope::Capability,
        effect: ReasonEffect::Info,
        stage: None,
        metric: None,
        observed: None,
        threshold: None,
        since: None,
        release: ReleaseCondition {
            kind: ReleaseKind::Capability,
            metric: None,
            threshold: None,
            action: Some(ReleaseAction::VerifyGenerator),
            expires_at: None,
            text: "生成経路の接続・認可を検証できていない".into(),
        },
    };
    AttentionPressureResponse {
        schema_version: 1,
        project: ProjectId("project-deck".into()),
        config_generation: 3,
        observed_at: now,
        next_check_at: None,
        policy: pressure_policy(),
        active_stage: Stage::L0,
        would_stage: Some(Stage::L1),
        metrics: PressureMetrics {
            open_count: count(6),
            reserved_count: count(0),
            admission_count: count(6),
            oldest_open_age_s: MetricReading {
                value: Some(600),
                unit: MetricUnit::Seconds,
                ..count(0)
            },
            generated_today: MetricReading::unavailable(MetricUnit::Count),
            resolved_by_user_today: MetricReading {
                coverage_start: Some(at("2026-12-18T00:00:00Z")),
                coverage_end: Some(at("2026-12-19T00:00:00Z")),
                ..count(4)
            },
            active_auto_generations: MetricReading::unavailable(MetricUnit::Count),
            day_start: at("2026-12-18T00:00:00Z"),
            day_end: at("2026-12-19T00:00:00Z"),
            offset_secs: 0,
        },
        generators: vec![GeneratorStatus {
            kind: GeneratorKind::Survey,
            effect: GeneratorEffect::NotSupported,
            would_hold: Some(true),
            reasons: vec![not_supported.clone()],
        }],
        legacy_start_hold: LegacyHoldStatus {
            active: Some(false),
            reasons: vec![],
        },
        blocked_stages: vec![],
        research: ResearchStatus {
            requested: None,
            effective: ResearchEffect::NotSupported,
        },
        reasons: vec![reason, not_supported],
    }
}
