//! 準拠テストの見本の値と、Schema を書き出す型の一覧。値はすべて架空（実データではない）。

mod attention;
mod bot_control;
mod calibration;
mod devices;
mod dot;
mod ideas;
mod merge_queue;
mod projects;
mod reports;
mod sessions;
mod settings;
mod state;
mod threads;
mod tracks;
mod ui_pick;
mod vault;

use deck_api::*;
use schemars::{JsonSchema, schema_for};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// JSON の本文としてやり取りする型（ルートの要求・応答と、SSE の1件）。Schema をこの単位で書き出す。
pub fn root_schemas() -> Vec<(String, Value)> {
    let mut schemas = Vec::new();
    schemas.extend(state::root_schemas());
    schemas.extend(sessions::root_schemas());
    schemas.extend(attention::root_schemas());
    schemas.extend(dot::root_schemas());
    schemas.extend(ideas::root_schemas());
    schemas.extend(settings::root_schemas());
    schemas.extend(reports::root_schemas());
    schemas.extend(projects::root_schemas());
    schemas.extend(threads::root_schemas());
    schemas.extend(tracks::root_schemas());
    schemas.extend(devices::root_schemas());
    schemas.extend(merge_queue::root_schemas());
    schemas.extend(ui_pick::root_schemas());
    schemas.extend(vault::root_schemas());
    schemas.extend(calibration::root_schemas());
    schemas.extend(bot_control::root_schemas());
    schemas
}

fn schema<T: JsonSchema>() -> (String, Value) {
    (
        short_name::<T>(),
        serde_json::to_value(schema_for!(T)).unwrap(),
    )
}

fn short_name<T>() -> String {
    std::any::type_name::<T>()
        .rsplit("::")
        .next()
        .unwrap()
        .to_string()
}

pub struct Case {
    /// 見本のファイル名（拡張子なし）。
    pub fixture: &'static str,
    /// 合わせる Schema の型の名前。
    pub schema: &'static str,
    pub value: Value,
    /// 見本を型に読んで JSON に書き直す。
    pub round_trip: fn(&Value) -> Value,
}

/// 見本を読んで書き直す。`Value` から読むとキーが名前の順（`data` が `kind` より先）になり、
/// 書き出した文字列から読むと `kind` が先になる。隣接タグの enum の手書きの読み取り（#745）の
/// 両方の道を通すため、2回読んで同じになることも確かめる。
fn round_trip<T: Serialize + DeserializeOwned>(value: &Value) -> Value {
    let typed: T = serde_json::from_value(value.clone()).unwrap();
    let text = serde_json::to_string(&typed).unwrap();
    let again: T = serde_json::from_str(&text).unwrap();
    let first = serde_json::to_value(typed).unwrap();
    assert_eq!(
        serde_json::to_value(again).unwrap(),
        first,
        "kind が先の JSON から読むと変わる"
    );
    first
}

fn case<T: Serialize + DeserializeOwned>(fixture: &'static str, value: T) -> Case {
    let schema = Box::leak(short_name::<T>().into_boxed_str());
    Case {
        fixture,
        schema,
        value: serde_json::to_value(value).unwrap(),
        round_trip: round_trip::<T>,
    }
}

/// `constants.json`。typeshare は定数を書き出さないので、将来の Swift のテストがこの値と照合する想定。
pub fn constants() -> Value {
    json!({
        "stale_after_secs": STALE_AFTER_SECS,
        "rev_header": REV_HEADER,
        "api_prefix": API_PREFIX,
    })
}

/// `routes.json`。将来の Swift のクライアントが自分のパスと照合する想定。
pub fn routes() -> Value {
    Value::Array(
        Route::all()
            .map(|route| json!({ "name": route.name(), "method": route.method(), "path": route.path() }))
            .collect(),
    )
}

/// `DeckRoute.swift`（Swift のクライアントのルート）の本文。`routes.json` と同じく `Route::all()` の順（区画の順）に書く。
/// 区画ごとに `// MARK: - <区画>` と空行で区切る。case の名前は [`Route::name`] の lowerCamelCase。
pub fn swift_routes() -> String {
    let cases: Vec<(String, Route)> = Route::all()
        .map(|route| (lower_camel(route.name()), route))
        .collect();
    // 区画が変わるところで、空行と `// MARK: - <区画>` を入れて1件ずつ書く。
    let each = |out: &mut String, indent: &str, line: &dyn Fn(&str, &Route) -> String| {
        let mut lane = "";
        for (case, route) in &cases {
            if route.lane() != lane {
                if !lane.is_empty() {
                    out.push('\n');
                }
                lane = route.lane();
                out.push_str(&format!("{indent}// MARK: - {lane}\n"));
            }
            out.push_str(&format!("{indent}{}\n", line(case, route)));
        }
    };
    let switch = |out: &mut String, value: &dyn Fn(&Route) -> String| {
        out.push_str("        switch self {\n");
        each(out, "        ", &|case, route| {
            format!("case .{case}: return \"{}\"", value(route))
        });
        out.push_str("        }\n");
    };

    let mut out = String::new();
    out.push_str("// 生成したファイル。直接直さない。\n");
    out.push_str(
        "// crates/deck-api の Route から書き出す（crates/deck-api/tests/samples/mod.rs の swift_routes）。\
         `DECK_API_BLESS=1` で生成し直す。\n\n",
    );
    out.push_str("/// API のルート。`tests/fixtures/api/routes.json` と照合する想定。\n");
    out.push_str("public enum DeckRoute: CaseIterable, Sendable {\n");
    each(&mut out, "    ", &|case, _| format!("case {case}"));
    out.push_str("\n    public var name: String {\n");
    switch(&mut out, &|route| route.name().to_string());
    out.push_str("    }\n\n    public var method: String {\n");
    switch(&mut out, &|route| {
        serde_json::to_value(route.method())
            .unwrap()
            .as_str()
            .unwrap()
            .to_string()
    });
    out.push_str("    }\n\n    /// パスのひな形。`{…}` は ID で置き換える。\n");
    out.push_str("    public var template: String {\n");
    switch(&mut out, &|route| route.path().to_string());
    out.push_str("    }\n}\n");
    out
}

/// `snake_case` を `lowerCamelCase` にする。
fn lower_camel(snake: &str) -> String {
    let mut words = snake.split('_');
    let mut out = words.next().unwrap_or_default().to_string();
    for word in words {
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            out.extend(first.to_uppercase());
            out.push_str(chars.as_str());
        }
    }
    out
}

fn at(text: &str) -> Timestamp {
    Timestamp::parse_rfc3339(text).unwrap()
}

const NOW: &str = "2026-12-01T09:30:00Z";

fn work_ref() -> WorkRef {
    WorkRef {
        project: ProjectId("project-deck".into()),
        repo: RepoRef {
            owner: "example".into(),
            name: "project-deck".into(),
        },
        issue: IssueNumber(44),
    }
}

fn usage_total() -> UsageTotal {
    UsageTotal {
        input_tokens: 5_000_000_000,
        output_tokens: 3400,
        cache_read_tokens: 6_000_000_000,
        cost_usd: 1.25,
    }
}

fn session_owned() -> AgentSession {
    AgentSession {
        id: SessionId("0f3c9a51-2d7e-4b8a-9c11-5e6f7a8b9c01".into()),
        provider: Provider::ClaudeCode,
        role: Some(SessionRole::Work),
        ownership: Ownership::Owned(OwnedProcess { pid: 41234 }),
        state: SessionState::WaitingPermission,
        observed: Some(SessionObservation {
            at: at("2026-12-01T09:29:50Z"),
            source: ObservationSource::StreamJson,
        }),
        freshness: Freshness::Fresh,
        host: HostId("deck-server".into()),
        cwd: Some("/home/example/worktrees/project-deck/cargo-workspace".into()),
        name: Some("段0 の実装".into()),
        model: Some("claude-sonnet-5-5".into()),
        effort: Some(Effort::High),
        permission_mode: Some("default".into()),
        cli_version: Some("2.1.333".into()),
        parent: None,
        usage: Some(usage_total()),
        context_tokens: Some(48000),
        last_message_preview: Some("Cargo.toml を書き換えてよいか確認します".into()),
        started_at: Some(at("2026-12-01T09:02:13Z")),
        restart_handling: Some(RestartHandling {
            at: at("2026-12-01T09:40:00Z"),
            action: RestartAction::Resumed,
            reason: "ターンの途中で止まったので、同じ会話の続きを頼んだ".into(),
        }),
        paused_for_update: None,
        paused_hold: None,
    }
}

fn session_external() -> AgentSession {
    AgentSession {
        id: SessionId("7a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d".into()),
        provider: Provider::ClaudeCode,
        role: None,
        ownership: Ownership::External(ExternalSession {
            source: ExternalSource::AgentsCli,
        }),
        state: SessionState::Idle,
        observed: Some(SessionObservation {
            at: at("2026-12-01T09:25:00Z"),
            source: ObservationSource::AgentsCli,
        }),
        // 09:25:00 から 09:30:00 までちょうど 300 秒なので古い。
        freshness: Freshness::Stale,
        host: HostId("deck-server".into()),
        cwd: Some("/home/example/Projects/project-deck".into()),
        name: None,
        model: None,
        effort: None,
        permission_mode: None,
        cli_version: None,
        parent: None,
        usage: None,
        context_tokens: None,
        last_message_preview: None,
        started_at: None,
        restart_handling: None,
        paused_for_update: None,
        paused_hold: None,
    }
}

fn permission_attention() -> AttentionItem {
    AttentionItem {
        id: AttentionId("att-1".into()),
        kind: AttentionKind::Permission,
        status: AttentionStatus::Open,
        ask: "Edit を Cargo.toml に使ってよいか".into(),
        options: vec![],
        multi_select: false,
        recommended: None,
        work: Some(work_ref()),
        session: Some(session_owned().id),
        permission: Some(PermissionRequest {
            request_id: "req-7".into(),
            tool_name: "Edit".into(),
            tool_use_id: Some("toolu_01".into()),
            block_id: Some(BlockId("blk-12-2".into())),
            input_preview: "{\"file_path\":\"Cargo.toml\",\"old_string\":\"[package]\"".into(),
            truncation: Some(Truncation {
                shown_chars: 48,
                total_bytes: 912,
            }),
            blocked_path: None,
            cwd: Some("/home/deck/worktrees/project-deck".into()),
            approval: None,
        }),
        answer: None,
        created_at: at("2026-12-01T09:29:50Z"),
        resolved_at: None,
        deadline: Some(at("2026-12-01T09:39:50Z")),
        on_timeout: TimeoutDefault::Cancel,
        premise: None,
        replaces: None,
        resolution: None,
        risk: Some(RiskTier::ReversibleWrite),
        high_impact: None,
        touches_main: None,
        by_policy: None,
        reversal: None,
        display: Some(AttentionDisplay {
            kind_label: "権限の確認".into(),
            title: "Edit の実行を許可しますか".into(),
            recommendation: None,
            permission_input: Some(
                "{\"file_path\":\"Cargo.toml\",\"old_string\":\"[package]\"".into(),
            ),
            answer_summary: None,
            can_remember: true,
            one_tap: false,
            can_edit: false,
            impact: None,
            missing: Vec::new(),
            explained: None,
        }),
        suggestion: None,
    }
}

fn decision_attention() -> AttentionItem {
    AttentionItem {
        id: AttentionId("att-2".into()),
        kind: AttentionKind::Decision,
        status: AttentionStatus::Answered,
        ask: "SessionId を提供元の ID のままにするか".into(),
        options: vec!["提供元の ID のまま".into(), "Deck が別に振る".into()],
        multi_select: false,
        recommended: Some(0),
        work: Some(work_ref()),
        session: None,
        permission: None,
        answer: Some(AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![0],
            edits: None,
            reason: None,
        })),
        created_at: at("2026-12-01T08:00:00Z"),
        resolved_at: Some(at("2026-12-01T08:10:00Z")),
        deadline: Some(at("2026-12-02T08:00:00Z")),
        on_timeout: TimeoutDefault::Proceed,
        premise: Some("a1b2c3d".into()),
        replaces: None,
        resolution: None,
        risk: None,
        high_impact: Some(false),
        touches_main: Some(false),
        by_policy: None,
        reversal: None,
        display: Some(AttentionDisplay {
            kind_label: "決めてほしいこと".into(),
            title: "SessionId を提供元の ID のままにするか".into(),
            recommendation: Some("推奨：提供元の ID のまま（ほか1案）".into()),
            permission_input: None,
            answer_summary: Some("提供元の ID のまま".into()),
            can_remember: false,
            one_tap: true,
            can_edit: false,
            impact: None,
            missing: Vec::new(),
            explained: None,
        }),
        suggestion: None,
    }
}

fn project() -> ProjectSummary {
    ProjectSummary {
        id: ProjectId("project-deck".into()),
        name: "Project Deck".into(),
        column: Column::InProgress,
        active: true,
        icon_version: Some("3f9a1c0b5d2e4f6a8b7c9d0e1f2a3b4c".into()),
        priority: Some(Priority::P1),
        tags: vec![Tag("rebuild".into())],
        kinds: vec![ProjectKind::Personal, ProjectKind::Research],
        tone: project_tone(&[ProjectKind::Personal, ProjectKind::Research]),
        hue: Some(derived_hue(&ProjectId("project-deck".into()))),
        repos: vec![work_ref().repo],
        updated_at: Some(at("2026-12-01T09:00:00Z")),
    }
}

fn track_card() -> TrackCard {
    let repo = work_ref().repo;
    TrackCard {
        track: Track {
            id: TrackId("tr6a1f0000-0123456789abcdef".into()),
            project: ProjectId("project-deck".into()),
            title: "dot と Track の型と保存".into(),
            column: Column::InProgress,
            priority: Some(Priority::P1),
            tags: vec![Tag("foundation".into())],
            links: vec![
                TrackLink {
                    item: TrackItem::Issue(GitHubItem::new(repo.clone(), IssueNumber(127))),
                    origin: LinkOrigin::Auto,
                },
                TrackLink {
                    item: TrackItem::Pr(GitHubItem::new(repo, IssueNumber(134))),
                    origin: LinkOrigin::Auto,
                },
                TrackLink {
                    item: TrackItem::Doc(DocItem {
                        path: "dot-track/design.md".into(),
                    }),
                    origin: LinkOrigin::Manual,
                },
            ],
            created_at: at("2026-12-01T09:00:00Z"),
            updated_at: at("2026-12-01T09:20:00Z"),
            archived_at: None,
            after: vec![TrackId("tr6a1e0000-fedcba9876543210".into())],
            auto_start: Some(AutoStart {
                prompt: Some("Issue を実装して Draft PR を作る".into()),
                started: Some(AutoStarted {
                    at: at("2026-12-01T09:10:00Z"),
                    session: Some(SessionId("0f3c9a51-2d7e-4b8a-9c11-5e6f7a8b9c01".into())),
                    error: None,
                }),
            }),
            lanes: vec!["tracks".into(), "api".into()],
            model: Some("opus".into()),
        },
        activity: Some(SessionState::WaitingPermission),
        freshness: Freshness::Fresh,
        observed_at: Some(at("2026-12-01T09:19:00Z")),
        moved_at: Some(at("2026-12-01T09:18:00Z")),
        done_at: None,
        running_since: Some(at("2026-12-01T09:05:00Z")),
        slow_at: Some(at("2026-12-01T09:35:00Z")),
        open_attention: 1,
        pr: Some(PrRef {
            number: 134,
            url: "https://github.com/example/project-deck/pull/134".into(),
            state: PrState::Draft,
            head_sha: None,
            ci: None,
            ci_note: None,
            origin: None,
        }),
        sort_key: "0-1-8000000000".into(),
        display: CardDisplay {
            tags: vec!["foundation".into()],
            issue: Some(CardIssue {
                number: IssueNumber(127),
                work: Some(work_ref()),
                url: "https://github.com/example/project-deck/issues/127".into(),
            }),
            issues: vec![CardIssue {
                number: IssueNumber(127),
                work: Some(work_ref()),
                url: "https://github.com/example/project-deck/issues/127".into(),
            }],
            pr: Some(CardPr {
                label: "Draft #134".into(),
                url: "https://github.com/example/project-deck/pull/134".into(),
                ci: Some(CardBadge {
                    label: "CI 成功".into(),
                    tone: CardTone::Working,
                }),
            }),
            agent: CardBadge {
                label: "Agent・許可待ち".into(),
                tone: CardTone::Waiting,
            },
            stale_agent: CardBadge {
                label: "Agent・未確認".into(),
                tone: CardTone::Waiting,
            },
            queue: Some(CardBadge {
                label: "キュー 2番目".into(),
                tone: CardTone::Working,
            }),
            enqueue: None,
            order: Some(CardOrder {
                after: vec![CardOrderTrack {
                    track: TrackId("tr6a1e0000-fedcba9876543210".into()),
                    title: "保存の版を足す".into(),
                    done: true,
                }],
                next: vec![],
                badge: Some(CardBadge {
                    label: "前の Track の merge 後に自動で開始".into(),
                    tone: CardTone::Working,
                }),
            }),
            planned_lanes: vec!["tracks".into(), "api".into()],
            lane_overlaps: vec![CardLaneOverlap {
                track: TrackId("tr6a1d0000-0011223344556677".into()),
                title: "契約 PR：Track に区画を足す".into(),
                lanes: vec!["api".into()],
            }],
            proposed_by: Some("Muse".into()),
            idea: None,
            run: Some(CardRun {
                cost_state: CardCostState::Partial,
                cost_label: "API換算 $1.23以上".into(),
                cost_micro_usd: Some(1_230_000),
                missing: vec!["Codex の実行は費用が分かりません".into()],
                model_label: Some("Opus 5.5 ほか1".into()),
                models: vec!["Opus 5.5".into(), "Sonnet 5.5".into()],
            }),
        },
        lane_lock: Some(LaneLock {
            held: vec!["tracks".into()],
            waiting: vec![LaneHolder {
                lane: "api".into(),
                track: TrackId("tr6a1d0000-0011223344556677".into()),
                title: "契約 PR：Track に区画を足す".into(),
            }],
        }),
        sessions: vec![
            CardSession {
                session: SessionId("0f3c9a51-2d7e-4b8a-9c11-5e6f7a8b9c01".into()),
                name: Some("Track の型".into()),
                state: SessionState::WaitingPermission,
                started_at: Some(at("2026-12-01T09:10:00Z")),
            },
            CardSession {
                session: SessionId("7a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d".into()),
                name: None,
                state: SessionState::Done,
                started_at: Some(at("2026-12-01T08:30:00Z")),
            },
        ],
    }
}

fn work() -> WorkSummary {
    WorkSummary {
        outside_author: None,
        triage: None,
        work: work_ref(),
        title: "段0：Cargo workspace と deck-api".into(),
        column: Column::InProgress,
        priority: Some(Priority::P1),
        tags: vec![],
        pr: Some(PrRef {
            number: 50,
            url: "https://github.com/example/project-deck/pull/50".into(),
            state: PrState::Draft,
            head_sha: Some("0123456789abcdef0123456789abcdef01234567".into()),
            ci: Some(CiState::Passed),
            ci_note: None,
            origin: Some(PrOrigin {
                author: "sorairodesk".into(),
                head_branch: "feature/cargo-workspace".into(),
                cross_repository: false,
            }),
        }),
        updated_at: Some(at("2026-12-01T09:20:00Z")),
    }
}

fn envelope(rev: i64, event: DeckEvent) -> EventEnvelope {
    EventEnvelope {
        rev: Rev(rev),
        at: at(NOW),
        event,
    }
}

fn timeline_entry() -> TimelineEntry {
    TimelineEntry {
        rev: Rev(1203),
        at: at("2026-12-01T09:20:00Z"),
        kind: TimelineKind::PrOpened,
        summary: "#44 の Draft PR を開いた".into(),
        work: Some(work_ref()),
        session: Some(session_owned().id),
    }
}

fn session_settings() -> AgentSettings {
    AgentSettings {
        target: SettingsTarget::Session(session_owned().id),
        model: Some("fable".into()),
        effort: None,
    }
}

fn idea_issue_setting() -> IdeaIssueSetting {
    IdeaIssueSetting {
        project: ProjectId("project-deck".into()),
        mode: ApprovalMode::Auto,
    }
}

fn dot_approval() -> DotApproval {
    DotApproval {
        project: ProjectId("project-deck".into()),
        manual: vec![DotWriteKind::StartSession, DotWriteKind::SendMessage],
    }
}

/// Issue にしたが、Idea 列に入れられていない Idea（任意の欄をすべて持つ形）。
fn merge_queue_entry() -> MergeQueueEntry {
    MergeQueueEntry {
        id: MergeQueueEntryId("mq6930f1a0-1f2e3d4c5b6a7980".into()),
        project: ProjectId("project-deck".into()),
        pr: GitHubItem::new(
            RepoRef {
                owner: "example".into(),
                name: "project-deck".into(),
            },
            IssueNumber(134),
        ),
        title: "看板の並びを保存する".into(),
        url: "https://github.com/example/project-deck/pull/134".into(),
        base: "develop".into(),
        head_sha: "3f2a9c1d0b8e7f6a5c4d3e2f1a0b9c8d7e6f5a4b".into(),
        state: MergeQueueState::Waiting,
        position: 1,
        enqueued_at: at("2026-12-01T09:10:00Z"),
        updated_at: at("2026-12-01T09:20:00Z"),
        requested_by: None,
        updating_from: Some("1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b".into()),
        merge_sha: None,
        message: Some("develop を取り込んだので CI を待っている".into()),
    }
}

fn merge_queue_merged() -> MergeQueueEntry {
    MergeQueueEntry {
        id: MergeQueueEntryId("mq6930f0c2-0a1b2c3d4e5f6071".into()),
        project: ProjectId("project-deck".into()),
        pr: GitHubItem::new(
            RepoRef {
                owner: "example".into(),
                name: "project-deck".into(),
            },
            IssueNumber(131),
        ),
        title: "dot の承認を企画ごとに分ける".into(),
        url: "https://github.com/example/project-deck/pull/131".into(),
        base: "develop".into(),
        head_sha: "9e8d7c6b5a4f3e2d1c0b9a8f7e6d5c4b3a2f1e0d".into(),
        state: MergeQueueState::Merged,
        position: 0,
        enqueued_at: at("2026-12-01T09:00:00Z"),
        updated_at: at("2026-12-01T09:18:00Z"),
        requested_by: Some(CoordinatorId("projectdeck-dot".into())),
        updating_from: None,
        merge_sha: Some("5d4c3b2a1f0e9d8c7b6a5f4e3d2c1b0a9f8e7d6c".into()),
        message: Some("develop に merge した。develop の CI を待っている".into()),
    }
}

/// 独立レビューを通し、決まりで見送った件（任意の欄をすべて持つ形）。
fn pr_review_held() -> PrReview {
    PrReview {
        id: PrReviewId("rv6930f1b0-2a3b4c5d6e7f8091".into()),
        project: ProjectId("project-deck".into()),
        pr: GitHubItem::new(
            RepoRef {
                owner: "example".into(),
                name: "project-deck".into(),
            },
            IssueNumber(136),
        ),
        title: "通知をまとめる".into(),
        url: "https://github.com/example/project-deck/pull/136".into(),
        base: "develop".into(),
        head_sha: "7b6a5f4e3d2c1b0a9f8e7d6c5b4a3f2e1d0c9b8a".into(),
        state: PrReviewState::Held,
        review: Some("目的どおりの小さな変更で、テストもある。".into()),
        // Swift には書き出さない欄なので、実機の試験と共有する例には入れない。
        basis: None,
        judgment: Some("本文に #134 のあとで入れるとあり、#134 がまだ merge されていない。".into()),
        entry: None,
        message: Some("bot が今は入れないと判断した。少しして判断し直す".into()),
        text_print: Some("9f86d081884c7d65".into()),
        started_at: at("2026-12-01T09:12:00Z"),
        updated_at: at("2026-12-01T09:16:00Z"),
    }
}

/// レビューを通り、bot がキューに入れた件。
fn pr_review_enqueued() -> PrReview {
    PrReview {
        id: PrReviewId("rv6930f0a0-1a2b3c4d5e6f7081".into()),
        project: ProjectId("project-deck".into()),
        pr: GitHubItem::new(
            RepoRef {
                owner: "example".into(),
                name: "project-deck".into(),
            },
            IssueNumber(134),
        ),
        title: "看板の並びを保存する".into(),
        url: "https://github.com/example/project-deck/pull/134".into(),
        base: "develop".into(),
        head_sha: "1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b".into(),
        state: PrReviewState::Enqueued,
        review: Some("問題は見当たらない。".into()),
        basis: None,
        judgment: Some("今入れてよい。".into()),
        entry: Some(MergeQueueEntryId("mq6930f1a0-1f2e3d4c5b6a7980".into())),
        message: Some("キューに入れた".into()),
        text_print: None,
        started_at: at("2026-12-01T09:02:00Z"),
        updated_at: at("2026-12-01T09:10:00Z"),
    }
}

fn thread_list_item() -> ThreadListItem {
    ThreadListItem {
        id: ThreadId("th-00000000-0000".into()),
        project: ProjectId("project-deck".into()),
        title: "架空のスレッド".into(),
        post_count: 2,
        created_at: at("2026-12-01T09:00:00Z"),
        last_post_at: at("2026-12-01T10:00:00Z"),
        latest_post_id: ThreadPostId("tp-00000000-0001".into()),
        latest_media: Some(ReportMedia {
            kind: ReportMediaKind::Image,
            content_type: "image/png".into(),
            size_bytes: 204_800,
            width: 1920,
            height: 1080,
        }),
        anchor: ThreadAnchor {
            channel: ChannelRef::Project(ProjectId("project-deck".into())),
            message: None,
        },
        session: Some(SessionId("th-session-00000000-0001".into())),
    }
}

pub fn cases() -> Vec<Case> {
    let mut cases = Vec::new();
    cases.extend(state::cases());
    cases.extend(sessions::cases());
    cases.extend(attention::cases());
    cases.extend(dot::cases());
    cases.extend(ideas::cases());
    cases.extend(settings::cases());
    cases.extend(reports::cases());
    cases.extend(projects::cases());
    cases.extend(threads::cases());
    cases.extend(tracks::cases());
    cases.extend(devices::cases());
    cases.extend(merge_queue::cases());
    cases.extend(ui_pick::cases());
    cases.extend(vault::cases());
    cases.extend(calibration::cases());
    cases.extend(bot_control::cases());
    cases
}
