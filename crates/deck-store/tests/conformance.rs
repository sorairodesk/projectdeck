//! 本物（SQLite）とテスト用（メモリ）の保存が、同じ操作に同じ結果を返すことを確かめる。

use std::path::Path;

use deck_api::*;
use deck_store::fake::MemoryStore;
use deck_store::{
    BoardItem, BoardMove, BoardRef, BoardSyncStore, CoordinatorRecord, CoordinatorSessionRecord,
    CoordinatorStore, DeckStore, EventsSince, IdempotentResponse, OUTBOX_MAX_ATTEMPTS, SqliteStore,
    StoreError, StoreLocation, StoreWrite, TimelineScope,
};

fn at(offset: i64) -> Timestamp {
    Timestamp::from_unix_secs(1_796_117_400 + offset).unwrap()
}

fn location(dir: &Path) -> StoreLocation {
    StoreLocation {
        database: dir.join("deck.sqlite3"),
        backup_dir: dir.join("backups"),
    }
}

/// JSON の見本（`tests/fixtures/api/`）にある出来事。全部の種類と、値の入った欄を通すために使う。
fn fixture(name: &str) -> DeckEvent {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/api")
        .join(format!("event_{name}.json"));
    let text = std::fs::read_to_string(&path).unwrap();
    serde_json::from_str::<EventEnvelope>(&text).unwrap().event
}

fn work_ref() -> WorkRef {
    WorkRef {
        project: ProjectId("p".into()),
        repo: RepoRef {
            owner: "o".into(),
            name: "r".into(),
        },
        issue: IssueNumber(u32::MAX),
    }
}

fn session(id: &str, ownership: Ownership) -> AgentSession {
    AgentSession {
        id: SessionId(id.into()),
        provider: Provider::ClaudeCode,
        role: None,
        ownership,
        state: SessionState::Idle,
        observed: None,
        freshness: Freshness::Unobserved,
        host: HostId("h".into()),
        cwd: None,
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

fn message(seq: u32, blocks: Vec<ContentBlock>) -> ConversationMessage {
    ConversationMessage {
        attachments: Vec::new(),
        session: SessionId("s".into()),
        seq,
        role: MessageRole::Assistant,
        blocks,
        at: at(0),
        turn_id: None,
        uuid: None,
        parent_uuid: None,
        parent_tool_use_id: None,
    }
}

fn every_block() -> Vec<ContentBlock> {
    let truncation = Some(Truncation {
        shown_chars: 0,
        total_bytes: u32::MAX,
    });
    let mut blocks = vec![
        ContentBlock::Text(TextBlock {
            text: String::new(),
        }),
        ContentBlock::Attachment(AttachmentBlock {
            block_id: BlockId("a".into()),
            media_type: "image/png".into(),
            total_bytes: 3,
        }),
        ContentBlock::Omitted(OmittedBlock {
            reason: OmitReason::Thinking,
            block_id: None,
        }),
        ContentBlock::Omitted(OmittedBlock {
            reason: OmitReason::Detail,
            block_id: Some(BlockId("o".into())),
        }),
    ];
    for truncation in [None, truncation] {
        blocks.push(ContentBlock::ToolUse(ToolUseBlock {
            block_id: BlockId("u".into()),
            tool_use_id: "t".into(),
            name: "Bash".into(),
            input_preview: "ls".into(),
            truncation: truncation.clone(),
        }));
        blocks.push(ContentBlock::ToolResult(ToolResultBlock {
            block_id: BlockId("r".into()),
            tool_use_id: "t".into(),
            is_error: truncation.is_some(),
            preview: "日本語の出力".into(),
            truncation,
        }));
    }
    blocks
}

fn attention(id: &str) -> AttentionItem {
    AttentionItem {
        id: AttentionId(id.into()),
        kind: AttentionKind::Decision,
        status: AttentionStatus::Open,
        ask: "どれにするか".into(),
        options: vec!["A".into(), "B".into()],
        multi_select: true,
        recommended: Some(0),
        work: Some(work_ref()),
        session: Some(SessionId("s".into())),
        permission: None,
        answer: None,
        created_at: at(0),
        resolved_at: None,
        deadline: None,
        on_timeout: deck_api::TimeoutDefault::Hold,
        premise: None,
        replaces: None,
        resolution: None,
        risk: None,
        high_impact: None,
        by_policy: None,
        reversal: None,
        display: None,
        suggestion: None,
    }
}

fn resolve(id: &str, answer: Option<AttentionAnswer>) -> DeckEvent {
    DeckEvent::AttentionResolved(AttentionResolved {
        id: AttentionId(id.into()),
        status: AttentionStatus::Answered,
        answer,
        resolved_at: at(5),
        resolution: None,
    })
}

/// 順に commit するまとまり。
fn github(number: u32) -> GitHubItem {
    let repo = RepoRef {
        owner: "example".into(),
        name: "project-deck".into(),
    };
    GitHubItem::new(repo, IssueNumber(number))
}

/// 見本の Track（Issue 127、PR 134、書類1つ）。
fn sample_track() -> Track {
    match fixture("track_updated") {
        DeckEvent::TrackUpdated(track) => track,
        other => panic!("{other:?}"),
    }
}

/// `id` の Track に `items` の Issue をつないだもの。
fn track(id: &str, items: &[u32]) -> Track {
    let mut track = sample_track();
    track.id = TrackId(id.into());
    track.links = items
        .iter()
        .map(|&n| TrackLink {
            item: TrackItem::Issue(github(n)),
            origin: LinkOrigin::Manual,
        })
        .collect();
    track
}

fn track_with(id: &str, items: &[u32]) -> DeckEvent {
    DeckEvent::TrackUpdated(track(id, items))
}

/// しまった Track。
fn archived_track(id: &str, items: &[u32]) -> DeckEvent {
    let mut track = track(id, items);
    track.archived_at = Some(at(20));
    DeckEvent::TrackUpdated(track)
}

fn kinds(project: &str) -> Vec<ProjectKind> {
    match project {
        "p" => vec![ProjectKind::Hardware, ProjectKind::Pcb],
        _ => vec![],
    }
}

fn batches() -> Vec<Vec<DeckEvent>> {
    let project = |id: &str, name: &str| {
        DeckEvent::ProjectUpdated(ProjectSummary {
            id: ProjectId(id.into()),
            name: name.into(),
            column: Column::Idea,
            active: true,
            icon_version: None,
            priority: None,
            tags: vec![],
            // 種類のある企画とない企画の両方が往復することを確かめる。
            kinds: kinds(id),
            tone: project_tone(&kinds(id)),
            // 色相は保存せず、読むときに ID から決める。
            hue: Some(derived_hue(&ProjectId(id.into()))),
            repos: vec![],
            updated_at: None,
        })
    };
    let work = |title: &str| {
        DeckEvent::WorkUpdated(WorkSummary {
            outside_author: Some("someone".into()),
            // 精査と保留も往復する（#163）。
            triage: Some(IdeaTriage {
                review: Some(IdeaReview {
                    recommend: IdeaRecommendation::Hold,
                    text_markdown: "良い点：速い。".into(),
                    by: Some("muse".into()),
                    at: at(5),
                    url: "c1".into(),
                    confidence: None,
                }),
                hold: Some(IdeaHold {
                    until: at(500),
                    reason: None,
                    at: at(6),
                    url: "c2".into(),
                }),
            }),
            work: work_ref(),
            title: title.into(),
            column: Column::Preview,
            priority: Some(Priority::P3),
            tags: vec![Tag("b".into()), Tag("a".into())],
            pr: Some(PrRef {
                number: 1,
                url: "u".into(),
                state: PrState::Draft,
                head_sha: None,
                ci: None,
                ci_note: Some(CiNote {
                    kind: CiNoteKind::Unreadable,
                    reason: Some("HTTP 502".into()),
                }),
                origin: Some(PrOrigin {
                    author: "sorairodesk".into(),
                    head_branch: "feature/b".into(),
                    cross_repository: false,
                }),
            }),
            updated_at: Some(at(1)),
        })
    };
    let external = Ownership::External(ExternalSession {
        source: ExternalSource::Hook,
    });
    let owned = Ownership::Owned(OwnedProcess { pid: 7 });
    let mut full = session("full", owned);
    full.role = Some(SessionRole::Coordinator);
    full.observed = Some(SessionObservation {
        at: at(2),
        source: ObservationSource::GitHub,
    });
    full.usage = Some(UsageTotal {
        // 累計は u32 を超えうるので、超える値が往復することも確かめる。
        input_tokens: i64::from(u32::MAX) + 1,
        output_tokens: 2,
        cache_read_tokens: 3,
        cost_usd: 0.125,
    });
    full.parent = Some(SessionId("s".into()));
    full.context_tokens = Some(0);
    let to_project = WorkBinding {
        target: BindingTarget::Project(ProjectId("p".into())),
        session: SessionId("s".into()),
    };
    let to_work = WorkBinding {
        target: BindingTarget::Work(work_ref()),
        session: SessionId("s".into()),
    };
    let answers = [
        None,
        Some(AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![1, 0],
            edits: None,
            reason: None,
        })),
        Some(AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![],
            edits: None,
            reason: None,
        })),
        Some(AttentionAnswer::Text(TextAnswer { text: "x".into() })),
        Some(AttentionAnswer::Allow(AllowAnswer {
            remember: true,
            edited_input: None,
            edited_risk: None,
        })),
        // 修正して選んだ・許可した中身も残る。
        Some(AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![0],
            edits: Some("題を短くして".into()),
            reason: None,
        })),
        Some(AttentionAnswer::Allow(AllowAnswer {
            remember: false,
            edited_input: Some(r#"{"command":"ls"}"#.into()),
            edited_risk: None,
        })),
        Some(AttentionAnswer::Deny(DenyAnswer {
            message: "no".into(),
        })),
        Some(AttentionAnswer::Dismiss(DismissAnswer { reason: None })),
        Some(AttentionAnswer::Dismiss(DismissAnswer {
            reason: Some("不要".into()),
        })),
        // 直した入力の段階が見せた入力と違えば、それも残る。
        Some(AttentionAnswer::Allow(AllowAnswer {
            remember: false,
            edited_input: Some(r#"{"command":"ls"}"#.into()),
            edited_risk: Some(deck_api::RiskTier::Read),
        })),
    ];
    let mut resolutions = Vec::new();
    for (index, answer) in answers.into_iter().enumerate() {
        let id = format!("answer-{index}");
        resolutions.push(DeckEvent::AttentionOpened(attention(&id)));
        resolutions.push(resolve(&id, answer));
    }
    // 期限・期限切れの既定・前提の印・出し直す前の判断待ちと、期限切れで閉じた理由も残る。
    let mut timed = attention("timed");
    timed.deadline = Some(at(4));
    timed.on_timeout = deck_api::TimeoutDefault::Proceed;
    timed.premise = Some("abc123".into());
    timed.replaces = Some(AttentionId("answer-0".into()));
    timed.risk = Some(deck_api::RiskTier::ReversibleWrite);
    timed.by_policy = Some(true);
    timed.high_impact = Some(false);
    timed.reversal = Some(deck_api::ReversalPlan {
        reversibility: deck_api::Reversibility::Windowed,
        how: Some("git revert で戻す".into()),
        until: Some(at(9)),
    });
    resolutions.push(DeckEvent::AttentionOpened(timed));
    resolutions.push(DeckEvent::AttentionResolved(AttentionResolved {
        id: AttentionId("timed".into()),
        status: AttentionStatus::Answered,
        answer: Some(AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![0],
            edits: None,
            reason: None,
        })),
        resolved_at: at(5),
        resolution: Some(deck_api::AttentionResolution::Expired),
    }));

    let names = [
        "project_updated",
        "work_updated",
        "session_updated",
        "binding_added",
        "binding_removed",
        "message_appended",
        "turn_finished",
        "attention_opened",
        "attention_resolved",
        "timeline_appended",
        "report_posted",
    ];
    let mut batches: Vec<Vec<DeckEvent>> = names.iter().map(|name| vec![fixture(name)]).collect();
    batches.push(vec![
        project("p", "一"),
        project("q", "二"),
        project("p", "一の更新"),
        work("a"),
        work("b"),
        DeckEvent::SessionUpdated(session("s", external.clone())),
        DeckEvent::SessionUpdated(full),
        DeckEvent::SessionUpdated(session("s", external)),
    ]);
    batches.push(vec![
        DeckEvent::BindingAdded(to_project.clone()),
        DeckEvent::BindingAdded(to_work.clone()),
        DeckEvent::BindingAdded(to_project.clone()),
        DeckEvent::BindingRemoved(to_work.clone()),
        DeckEvent::BindingRemoved(to_work),
    ]);
    // seq が小さい発言があとから届いても、ページは seq の順になる。
    batches.push(vec![
        DeckEvent::MessageAppended(message(5, every_block())),
        DeckEvent::MessageAppended(message(2, vec![])),
        DeckEvent::MessageAppended(message(9, vec![])),
    ]);
    // 2件目の報告（説明が空、名乗りなし、リンクが複数）も同じように読める。
    let DeckEvent::ReportPosted(mut second) = fixture("report_posted") else {
        panic!("report_posted の見本ではない");
    };
    second.id = ReportId("r-second".into());
    second.summary = String::new();
    second.author = None;
    second.media.kind = ReportMediaKind::Image;
    second.links.push(ReportLink {
        kind: ReportLinkKind::Issue,
        repo: work_ref().repo,
        number: 3,
    });
    batches.push(vec![DeckEvent::ReportPosted(second)]);
    batches.push(resolutions);
    batches.push(vec![DeckEvent::AttentionOpened(attention("open"))]);
    batches.push(vec![
        DeckEvent::SourceUpdated(SourceStatus {
            source: SourceKind::GitHub,
            state: FetchState::Failed,
            last_success_at: Some(at(1)),
            message: Some("m".into()),
            held_writes: Some(2),
        }),
        DeckEvent::SourceUpdated(SourceStatus {
            source: SourceKind::ClaudeCode,
            state: FetchState::Ok,
            last_success_at: None,
            message: None,
            held_writes: None,
        }),
    ]);
    let settings = |target: SettingsTarget, model: Option<&str>, effort: Option<Effort>| {
        DeckEvent::AgentSettingsUpdated(AgentSettings {
            target,
            model: model.map(str::to_string),
            effort,
        })
    };
    let project = || SettingsTarget::Project(ProjectId("p".into()));
    // プロジェクトと同じ ID のセッションは別の先になる。置き換えと削除も確かめる。
    let same_id = || SettingsTarget::Session(SessionId("p".into()));
    batches.push(vec![
        settings(project(), Some("opus"), Some(Effort::Xhigh)),
        settings(same_id(), None, Some(Effort::Low)),
        settings(project(), Some("fable"), None),
        settings(
            SettingsTarget::Session(SessionId("s".into())),
            Some("haiku"),
            None,
        ),
        settings(SettingsTarget::Session(SessionId("s".into())), None, None),
    ]);
    // dot の書き込みの承認。置き換えと、すべて「自動」に戻すことを確かめる。
    let approval = |project: &str, manual: &[DotWriteKind]| {
        DeckEvent::DotApprovalUpdated(DotApproval {
            project: ProjectId(project.into()),
            manual: manual.to_vec(),
        })
    };
    batches.push(vec![
        approval("p", &[DotWriteKind::CreateTrack]),
        approval("q", &[DotWriteKind::StartSession]),
        approval("p", &[DotWriteKind::MoveTrack, DotWriteKind::SendMessage]),
        approval("q", &[]),
    ]);
    batches.push(vec![]);
    // 「自動」の設定は一覧に残り、「手動」に戻した企画は消える。
    let idea_setting = |project: &str, mode: ApprovalMode| {
        DeckEvent::IdeaIssueSettingUpdated(IdeaIssueSetting {
            project: ProjectId(project.into()),
            mode,
        })
    };
    batches.push(vec![
        idea_setting("p", ApprovalMode::Auto),
        idea_setting("q", ApprovalMode::Auto),
        idea_setting("p", ApprovalMode::Manual),
    ]);
    // Track を作り、別の Track へ PR を移す。（リポジトリ、番号）の索引も作り直されることを確かめる。
    let first = sample_track();
    let mut moved = first.clone();
    moved.column = Column::Preview;
    moved.links.retain(|l| !matches!(l.item, TrackItem::Pr(_)));
    let mut second = sample_track();
    second.id = TrackId("tr-second".into());
    second.links = vec![TrackLink {
        item: TrackItem::Pr(github(134)),
        origin: LinkOrigin::Manual,
    }];
    second.tags = vec![];
    second.priority = None;
    batches.push(vec![
        DeckEvent::TrackUpdated(first.clone()),
        track_with("tr-empty", &[]),
        DeckEvent::BindingAdded(WorkBinding {
            target: BindingTarget::Track(first.id.clone()),
            session: SessionId("s".into()),
        }),
    ]);
    batches.push(vec![
        DeckEvent::TrackUpdated(moved),
        DeckEvent::TrackUpdated(second.clone()),
    ]);
    // しまった Track は一覧から外れ、つないでいた PR を別の Track に入れられる。
    let mut archived = second;
    archived.archived_at = Some(at(20));
    let mut third = archived.clone();
    third.id = TrackId("tr-third".into());
    third.archived_at = None;
    batches.push(vec![
        DeckEvent::TrackUpdated(archived),
        DeckEvent::TrackUpdated(third),
    ]);
    batches
}

fn events(store: &dyn DeckStore, since: i64, limit: u32) -> EventsSince {
    store.events_since(Rev(since), limit).unwrap()
}

fn assert_same(sqlite: &SqliteStore, memory: &MemoryStore) {
    let state = memory.state().unwrap();
    assert_eq!(sqlite.state().unwrap(), state);
    let rev = state.rev.0;
    for since in [0, 1, rev - 1, rev, rev + 1, i64::MAX] {
        for limit in [0, 1, u32::MAX] {
            let expected = events(memory, since, limit);
            let actual = events(sqlite, since, limit);
            match (&actual, &expected) {
                // メモリの実装は oldest_kept をテストから設定する値にしているので、種類だけ比べる。
                (EventsSince::Gap { .. }, EventsSince::Gap { .. }) => {}
                _ => assert_eq!(actual, expected, "since={since} limit={limit}"),
            }
        }
    }
    let cursors = [None, Some(0), Some(2), Some(5), Some(9), Some(u32::MAX)];
    for id in ["s", "none"] {
        let session = SessionId(id.into());
        for before in cursors {
            for after in cursors {
                for limit in [0, 1, 2, 3, u32::MAX] {
                    let query = MessagePageQuery {
                        before,
                        after,
                        limit,
                        detail: Detail::Summary,
                    };
                    assert_eq!(
                        sqlite.messages(&session, &query).unwrap(),
                        memory.messages(&session, &query).unwrap(),
                        "{query:?}"
                    );
                }
            }
        }
    }
    for before in [None, Some(Rev(0)), Some(Rev(rev)), Some(Rev(i64::MAX))] {
        for limit in [0, 1, u32::MAX] {
            let query = TimelineQuery { before, limit };
            assert_eq!(
                sqlite.timeline(&query).unwrap(),
                memory.timeline(&query).unwrap()
            );
        }
    }
    for item in state.open_attention.iter().map(|a| &a.id) {
        assert_eq!(sqlite.attention(item), memory.attention(item));
    }
    for id in [
        "answer-0",
        "answer-1",
        "answer-5",
        "answer-6",
        "answer-9",
        "answer-10",
        "timed",
        "none",
    ] {
        let id = AttentionId(id.into());
        assert_eq!(sqlite.attention(&id), memory.attention(&id));
    }
    // 報告は1件ずつ読んでも、全状態の中の同じ報告と同じになる。ない ID は NotFound。
    for report in &state.reports {
        assert_eq!(sqlite.report(&report.id).as_ref(), Ok(report));
        assert_eq!(memory.report(&report.id).as_ref(), Ok(report));
    }
    let missing = ReportId("none".into());
    assert_eq!(sqlite.report(&missing), Err(StoreError::NotFound));
    assert_eq!(memory.report(&missing), Err(StoreError::NotFound));
}

#[test]
fn matches_the_memory_store_and_survives_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let mut sqlite = SqliteStore::open(location(dir.path())).unwrap();
    let mut memory = MemoryStore::default();
    assert_eq!(sqlite.state().unwrap(), memory.state().unwrap());
    assert_eq!(events(&sqlite, 0, 10), events(&memory, 0, 10));
    for (index, batch) in batches().into_iter().enumerate() {
        let time = at(index as i64);
        let expected = memory.commit(time, batch.clone());
        assert_eq!(
            sqlite.commit(time, batch),
            expected,
            "{index} 番目のまとまり"
        );
        assert!(expected.is_ok(), "{index} 番目のまとまり: {expected:?}");
    }
    assert_same(&sqlite, &memory);
    assert_timed(&sqlite);
    assert_timed(&memory);
    drop(sqlite);
    let reopened = SqliteStore::open(location(dir.path())).unwrap();
    assert_same(&reopened, &memory);
    assert_timed(&reopened);
    assert_edits(&reopened);
}

/// `batches` の修正して選んだ答え（`answer-5`）と修正して許可した答え（`answer-6`、段階が下がった
/// `answer-10`）の中身が残っている。
fn assert_edits(store: &dyn DeckStore) {
    let choice = store.attention(&AttentionId("answer-5".into())).unwrap();
    assert_eq!(
        choice.answer,
        Some(AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![0],
            edits: Some("題を短くして".into()),
            reason: None,
        }))
    );
    let allow = store.attention(&AttentionId("answer-6".into())).unwrap();
    assert_eq!(
        allow.answer,
        Some(AttentionAnswer::Allow(AllowAnswer {
            remember: false,
            edited_input: Some(r#"{"command":"ls"}"#.into()),
            edited_risk: None,
        }))
    );
    let lowered = store.attention(&AttentionId("answer-10".into())).unwrap();
    assert_eq!(
        lowered.answer,
        Some(AttentionAnswer::Allow(AllowAnswer {
            remember: false,
            edited_input: Some(r#"{"command":"ls"}"#.into()),
            edited_risk: Some(deck_api::RiskTier::Read),
        }))
    );
}

/// `batches` の判断待ち `timed` の、期限・期限切れの既定・前提の印・出し直す前の判断待ちと、期限切れで
/// 閉じた理由が残っている。
fn assert_timed(store: &dyn DeckStore) {
    let timed = store
        .attention(&AttentionId("timed".into()))
        .expect("timed の判断待ちが記録にない");
    assert_eq!(timed.deadline, Some(at(4)));
    assert_eq!(timed.on_timeout, deck_api::TimeoutDefault::Proceed);
    assert_eq!(timed.premise.as_deref(), Some("abc123"));
    assert_eq!(timed.replaces, Some(AttentionId("answer-0".into())));
    assert_eq!(
        timed.resolution,
        Some(deck_api::AttentionResolution::Expired)
    );
    assert_eq!(timed.risk, Some(deck_api::RiskTier::ReversibleWrite));
    assert_eq!(timed.by_policy, Some(true));
    assert_eq!(timed.high_impact, Some(false));
    let reversal = timed.reversal.expect("戻し方が残らない");
    assert_eq!(reversal.reversibility, deck_api::Reversibility::Windowed);
    assert_eq!(reversal.how.as_deref(), Some("git revert で戻す"));
    assert_eq!(reversal.until, Some(at(9)));
}

/// 読んだ版を覚えていても、いま開いた保存と同じ状態を、同じ並びで返す（#2451）。ほかの接続が書いた分も入る。
#[test]
fn remembered_versions_read_the_same_as_a_fresh_store() {
    let dir = tempfile::tempdir().unwrap();
    let open = || SqliteStore::open(location(dir.path())).unwrap();
    let (mut store, mut other) = (open(), open());
    let work = |issue: u32, title: &str| {
        DeckEvent::WorkUpdated(WorkSummary {
            outside_author: None,
            triage: None,
            work: WorkRef {
                issue: IssueNumber(issue),
                ..work_ref()
            },
            title: title.into(),
            column: Column::Idea,
            priority: None,
            tags: vec![Tag(title.into())],
            pr: None,
            updated_at: Some(at(1)),
        })
    };
    let agent = |id: &str, state| {
        let mut session = session(id, Ownership::Owned(OwnedProcess { pid: 1 }));
        session.state = state;
        DeckEvent::SessionUpdated(session)
    };
    let steps = [
        vec![
            work(1, "a"),
            work(2, "b"),
            track_with("t1", &[1]),
            agent("s1", SessionState::Idle),
        ],
        vec![track_with("t2", &[2]), agent("s1", SessionState::Working)],
        // 前に読んだものを変える。並びは、Track は最初に作った順、作業は変わった順。
        vec![track_with("t1", &[1, 3]), work(1, "c")],
        vec![archived_track("t1", &[1, 3])],
        vec![track_with("t3", &[1]), agent("s2", SessionState::Working)],
        // しまった Track を戻すと、元の場所に戻る。
        vec![track_with("t1", &[3]), agent("s1", SessionState::Done)],
        vec![],
    ];
    for (step, events) in steps.into_iter().enumerate() {
        let writer = match step % 2 {
            0 => &mut store,
            _ => &mut other,
        };
        writer.commit(at(step as i64), events).unwrap();
        writer
            .observe(
                &SessionId("s1".into()),
                SessionObservation {
                    at: at(step as i64),
                    source: ObservationSource::AgentsCli,
                },
            )
            .unwrap();
        let newest = open();
        let fresh = newest.state().unwrap();
        for store in [&store, &other] {
            assert_eq!(store.state().unwrap(), fresh, "{step}");
            for session in &fresh.sessions {
                let at = |store: &SqliteStore| store.session_moved_at(&session.id, fresh.rev);
                assert_eq!(at(store), at(&newest), "{step}");
            }
        }
    }
    let state = store.state().unwrap();
    let ids: Vec<&str> = state.tracks.iter().map(|t| t.id.0.as_str()).collect();
    assert_eq!(ids, ["t1", "t2", "t3"]);
}

#[test]
fn unknown_timeout_and_resolution_values_do_not_break_the_state() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = SqliteStore::open(location(dir.path())).unwrap();
    let mut open = attention("open");
    open.on_timeout = deck_api::TimeoutDefault::Proceed;
    open.risk = Some(deck_api::RiskTier::Read);
    open.reversal = Some(deck_api::ReversalPlan {
        reversibility: deck_api::Reversibility::Instant,
        how: None,
        until: None,
    });
    let mut closed = attention("closed");
    closed.on_timeout = deck_api::TimeoutDefault::Cancel;
    let mut expired = resolve("closed", None);
    if let DeckEvent::AttentionResolved(resolved) = &mut expired {
        resolved.resolution = Some(deck_api::AttentionResolution::Expired);
    }
    store
        .commit(
            at(1),
            vec![
                DeckEvent::AttentionOpened(open),
                DeckEvent::AttentionOpened(closed),
                expired,
            ],
        )
        .unwrap();
    drop(store);
    // 後の版が足した値を書いたものとして、知らない値に書き換える。
    let c = rusqlite::Connection::open(dir.path().join("deck.sqlite3")).unwrap();
    c.execute(
        "UPDATE attention SET on_timeout = 'later_default', risk = 'later_tier',
             reversibility = 'later_kind'",
        [],
    )
    .unwrap();
    c.execute(
        "UPDATE attention_resolutions SET resolution = 'later_reason'",
        [],
    )
    .unwrap();
    drop(c);
    let store = SqliteStore::open(location(dir.path())).unwrap();
    let state = store.state().unwrap();
    let open = state
        .open_attention
        .iter()
        .find(|a| a.id.0 == "open")
        .unwrap();
    assert_eq!(open.on_timeout, deck_api::TimeoutDefault::Hold);
    assert_eq!(open.risk, None);
    assert_eq!(open.reversal, None);
    let closed = store.attention(&AttentionId("closed".into())).unwrap();
    assert_eq!(closed.on_timeout, deck_api::TimeoutDefault::Hold);
    assert_eq!(closed.status, AttentionStatus::Answered);
    assert_eq!(closed.resolution, None);
}

#[test]
fn closed_attention_is_newest_closed_first() {
    let dir = tempfile::tempdir().unwrap();
    let mut sqlite = SqliteStore::open(location(dir.path())).unwrap();
    let mut memory = MemoryStore::default();
    let setup = vec![
        DeckEvent::AttentionOpened(attention("first")),
        DeckEvent::AttentionOpened(attention("second")),
        DeckEvent::AttentionOpened(attention("third")),
        DeckEvent::AttentionOpened(attention("open")),
        // 開いた順と違う順に閉じる。
        resolve("second", None),
        resolve("third", None),
        resolve(
            "first",
            Some(AttentionAnswer::Text(TextAnswer { text: "x".into() })),
        ),
    ];
    memory.commit(at(0), setup.clone()).unwrap();
    sqlite.commit(at(0), setup).unwrap();
    for store in [&sqlite as &dyn DeckStore, &memory] {
        let ids = |limit| -> Vec<String> {
            let closed = store.closed_attention(limit).unwrap();
            closed.into_iter().map(|a| a.id.0).collect()
        };
        assert_eq!(ids(10), ["first", "third", "second"]);
        assert_eq!(ids(2), ["first", "third"]);
        let open = store.state().unwrap().open_attention;
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].id.0, "open");
    }
    assert_eq!(
        sqlite.closed_attention(10).unwrap(),
        memory.closed_attention(10).unwrap()
    );
}

#[test]
fn closed_attention_can_be_read_apart_by_policy() {
    let dir = tempfile::tempdir().unwrap();
    let mut sqlite = SqliteStore::open(location(dir.path())).unwrap();
    let mut memory = MemoryStore::default();
    let mut auto = attention("auto");
    auto.by_policy = Some(true);
    let mut human = attention("human");
    human.by_policy = Some(false);
    let mut open_auto = attention("open-auto");
    open_auto.by_policy = Some(true);
    let setup = vec![
        DeckEvent::AttentionOpened(attention("old")),
        DeckEvent::AttentionOpened(auto),
        DeckEvent::AttentionOpened(human),
        DeckEvent::AttentionOpened(open_auto),
        resolve("old", None),
        resolve("auto", None),
        resolve("human", None),
    ];
    memory.commit(at(0), setup.clone()).unwrap();
    sqlite.commit(at(0), setup).unwrap();
    for store in [&sqlite as &dyn DeckStore, &memory] {
        let ids = |by_policy, limit| -> Vec<String> {
            let closed = store.closed_attention_by_policy(by_policy, limit).unwrap();
            closed.into_iter().map(|a| a.id.0).collect()
        };
        // 印のない前の版のもの（NULL）と `false` は、Deck が答えたものではない。
        assert_eq!(ids(false, 10), ["human", "old"]);
        assert_eq!(ids(false, 1), ["human"]);
        assert_eq!(ids(true, 10), ["auto"]);
    }
}

#[test]
fn failures_record_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut sqlite = SqliteStore::open(location(dir.path())).unwrap();
    let mut memory = MemoryStore::default();
    let setup = vec![
        DeckEvent::MessageAppended(message(1, vec![])),
        DeckEvent::AttentionOpened(attention("open")),
        DeckEvent::AttentionOpened(attention("closed")),
        resolve("closed", None),
        track_with("tr-a", &[1, 2]),
        // しまった Track は重なりを検査しない。
        archived_track("tr-old", &[2]),
    ];
    memory.commit(at(0), setup.clone()).unwrap();
    sqlite.commit(at(0), setup).unwrap();

    let ok = fixture("project_updated");
    let bad = [
        DeckEvent::MessageDelta(MessageDelta {
            session: SessionId("s".into()),
            turn_id: None,
            text: "x".into(),
        }),
        DeckEvent::Gap(Gap {
            since: Rev(0),
            reason: String::new(),
        }),
        DeckEvent::MessageAppended(message(1, every_block())),
        DeckEvent::AttentionOpened(attention("open")),
        resolve("closed", None),
        resolve("none", None),
        // ほかの Track に入っている Issue と、同じ Issue を2回つなぐもの。
        track_with("tr-b", &[3, 2]),
        track_with("tr-b", &[3, 3]),
        track_with("tr-a", &[1, 1]),
        // しまった Track を戻すときは、検査し直す。
        track_with("tr-old", &[2]),
    ];
    for event in bad {
        let batch = vec![ok.clone(), event];
        let expected = memory.commit(at(1), batch.clone());
        let actual = sqlite.commit(at(1), batch);
        let kind = |result: &Result<Rev, StoreError>| {
            std::mem::discriminant(result.as_ref().expect_err("失敗するはず"))
        };
        assert_eq!(kind(&actual), kind(&expected), "{actual:?} {expected:?}");
        assert_same(&sqlite, &memory);
    }
}

#[test]
fn said_gists_match_the_kinds_of_the_full_messages() {
    let dir = tempfile::tempdir().unwrap();
    let mut sqlite = SqliteStore::open(location(dir.path())).unwrap();
    let mut memory = MemoryStore::default();
    let text = |text: &str| ContentBlock::Text(TextBlock { text: text.into() });
    let tool = ContentBlock::ToolUse(ToolUseBlock {
        block_id: BlockId("u".into()),
        tool_use_id: "t".into(),
        name: "Bash".into(),
        input_preview: "ls".into(),
        truncation: None,
    });
    let user = |seq: u32, blocks: Vec<ContentBlock>| ConversationMessage {
        role: MessageRole::User,
        ..message(seq, blocks)
    };
    let mut inner = message(9, vec![text("内側")]);
    inner.parent_tool_use_id = Some("t".into());
    let long_blank = " ".repeat(200);
    let messages = vec![
        user(1, vec![text("直して")]),
        message(2, vec![text("見ます"), tool.clone()]),
        message(3, vec![text("直しました")]),
        user(4, vec![text("［Deck からの作業の知らせ］終わりました")]),
        // 空白だけの長い区切りのあとの知らせの印も見る。
        user(
            5,
            vec![
                text(&long_blank),
                text("\u{3000}［Deck からの PR の知らせ］CI"),
            ],
        ),
        user(6, vec![text("［Deck からの Slack の知らせ］新しい発言")]),
        user(7, vec![text("［Deck からの答えの知らせ］A")]),
        message(8, vec![]),
        inner,
        message(10, every_block()),
        message(11, vec![text(&long_blank), text("返事")]),
    ];
    let events: Vec<DeckEvent> = messages
        .into_iter()
        .map(DeckEvent::MessageAppended)
        .collect();
    memory.commit(at(0), events.clone()).unwrap();
    sqlite.commit(at(0), events).unwrap();
    let s = SessionId("s".into());
    for store in [&sqlite as &dyn DeckStore, &memory] {
        for (before, after, limit) in [(None, None, 20), (Some(9), None, 3), (None, Some(2), 4)] {
            let query = MessagePageQuery {
                before,
                after,
                limit,
                detail: Detail::Summary,
            };
            let full = store.messages(&s, &query).unwrap();
            let gists = store.said_gists(&s, &query).unwrap();
            let expected: Vec<_> = full
                .messages
                .iter()
                .map(|m| (m.seq, m.at, m.said_kind()))
                .collect();
            let actual: Vec<_> = gists.gists.iter().map(|g| (g.seq, g.at, g.kind)).collect();
            assert_eq!(actual, expected);
            assert_eq!(gists.has_more, full.has_more);
        }
        let kinds: Vec<_> = store
            .said_gists(
                &s,
                &MessagePageQuery {
                    before: None,
                    after: None,
                    limit: 20,
                    detail: Detail::Summary,
                },
            )
            .unwrap()
            .gists
            .iter()
            .map(|g| g.kind)
            .collect();
        use SaidKind::*;
        assert_eq!(
            kinds,
            [
                Prompt,
                Tool,
                Text,
                Notice,
                Notice,
                QuietPrompt,
                Prompt,
                Other,
                Other,
                Tool,
                Text
            ]
        );
        let latest = store
            .latest_messages(&[s.clone(), SessionId("none".into())])
            .unwrap();
        assert_eq!(latest.len(), 1);
        assert_eq!(latest.get(&s), Some(&(11, at(0))));
        assert!(store.latest_messages(&[]).unwrap().is_empty());
    }
}

#[test]
fn tool_calls_and_outputs_are_read_by_name_and_call() {
    let dir = tempfile::tempdir().unwrap();
    let mut sqlite = SqliteStore::open(location(dir.path())).unwrap();
    let mut memory = MemoryStore::default();
    let tool = |id: &str, name: &str| {
        ContentBlock::ToolUse(ToolUseBlock {
            block_id: BlockId(id.into()),
            tool_use_id: id.into(),
            name: name.into(),
            input_preview: format!("{{\"n\":\"{id}\"}}"),
            truncation: None,
        })
    };
    let output = |id: &str, is_error: bool| {
        ContentBlock::ToolResult(ToolResultBlock {
            block_id: BlockId(format!("{id}:result")),
            tool_use_id: id.into(),
            is_error,
            preview: format!("結果 {id}"),
            truncation: None,
        })
    };
    let mut turned = message(1, vec![tool("a", "Make"), tool("b", "Bash")]);
    turned.turn_id = Some(TurnId("t1".into()));
    let mut inner = message(4, vec![tool("inner", "Make")]);
    inner.parent_tool_use_id = Some("b".into());
    let mut other = message(9, vec![tool("other", "Make")]);
    other.session = SessionId("other".into());
    let events: Vec<DeckEvent> = [
        turned,
        message(2, vec![output("b", false), output("a", true)]),
        message(3, every_block()),
        inner,
        message(5, vec![tool("c", "Change"), tool("d", "Make")]),
        message(6, vec![output("c", false)]),
        other,
    ]
    .into_iter()
    .map(DeckEvent::MessageAppended)
    .collect();
    memory.commit(at(0), events.clone()).unwrap();
    sqlite.commit(at(0), events).unwrap();
    let s = SessionId("s".into());
    for store in [&sqlite as &dyn DeckStore, &memory] {
        let calls = |after| store.tool_calls(&s, &["Make", "Change"], after).unwrap();
        let found: Vec<_> = calls(None)
            .into_iter()
            .map(|c| {
                (
                    c.seq,
                    c.turn_id.map(|t| t.0),
                    c.tool_use_id,
                    c.name,
                    c.input,
                )
            })
            .collect();
        let row = |seq: u32, turn: Option<&str>, id: &str, name: &str| {
            let input = format!("{{\"n\":\"{id}\"}}");
            (seq, turn.map(String::from), id.into(), name.into(), input)
        };
        assert_eq!(
            found,
            [
                row(1, Some("t1"), "a", "Make"),
                row(5, None, "c", "Change"),
                row(5, None, "d", "Make"),
            ]
        );
        assert_eq!(calls(Some(1)).len(), 2);
        assert!(calls(Some(5)).is_empty());
        assert!(store.tool_calls(&s, &[], None).unwrap().is_empty());

        let ids = ["a".to_owned(), "c".to_owned(), "d".to_owned()];
        let outputs = |after| store.tool_outputs(&s, &ids, after).unwrap();
        let found: Vec<_> = outputs(None)
            .into_iter()
            .map(|o| (o.seq, o.tool_use_id, o.is_error, o.text))
            .collect();
        assert_eq!(
            found,
            [
                (2, "a".into(), true, "結果 a".into()),
                (6, "c".into(), false, "結果 c".to_owned()),
            ]
        );
        assert_eq!(outputs(Some(2)).len(), 1);
    }
}

#[test]
fn response_key_is_recorded_with_the_events_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut sqlite = SqliteStore::open(location(dir.path())).unwrap();
    let mut memory = MemoryStore::default();
    let stores: [&mut dyn DeckStore; 2] = [&mut sqlite, &mut memory];
    for store in stores {
        let key = IdempotencyKey("k".into());
        assert_eq!(store.idempotent_response(&key).unwrap(), None);

        // 出来事で失敗したら、鍵も残らない。
        let failed =
            store.commit_with_response(at(0), vec![resolve("none", None)], key.clone(), "x".into());
        assert_eq!(failed, Err(StoreError::NotFound));
        assert_eq!(store.idempotent_response(&key).unwrap(), None);

        let events = vec![fixture("project_updated")];
        let rev = store
            .commit_with_response(at(0), events.clone(), key.clone(), "first".into())
            .unwrap();
        assert_eq!(rev, Rev(1));
        assert_eq!(
            store.idempotent_response(&key).unwrap().as_deref(),
            Some("first")
        );

        // 同じ鍵の2回目は、出来事も記録しない。
        let again = store.commit_with_response(at(1), events, key.clone(), "second".into());
        assert!(matches!(again, Err(StoreError::Conflict(_))));
        assert_eq!(store.state().unwrap().rev, Rev(1));
        assert_eq!(
            store.idempotent_response(&key).unwrap().as_deref(),
            Some("first")
        );

        // 出来事のない書き込み。
        let other = IdempotencyKey("other".into());
        let rev = store
            .commit_with_response(at(2), vec![], other.clone(), String::new())
            .unwrap();
        assert_eq!(rev, Rev(1));
        assert_eq!(
            store.idempotent_response(&other).unwrap().as_deref(),
            Some("")
        );
    }
}

#[test]
fn observe_changes_only_the_current_observation() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = SqliteStore::open(location(dir.path())).unwrap();
    let owned = Ownership::Owned(OwnedProcess { pid: 1 });
    store
        .commit(
            at(0),
            vec![DeckEvent::SessionUpdated(session("s", owned.clone()))],
        )
        .unwrap();
    let before = events(&store, 0, 10);
    let observation = SessionObservation {
        at: at(100),
        source: ObservationSource::StreamJson,
    };
    store
        .observe(&SessionId("s".into()), observation.clone())
        .unwrap();
    let state = store.state().unwrap();
    assert_eq!(state.rev, Rev(1));
    let mut expected = session("s", owned.clone());
    expected.observed = Some(observation.clone());
    expected.started_at = Some(at(0));
    assert_eq!(state.sessions, vec![expected]);
    assert_eq!(events(&store, 0, 10), before, "出来事の記録は変わらない");
    assert_eq!(
        store.observe(&SessionId("none".into()), observation),
        Err(StoreError::NotFound)
    );
    // 次の SessionUpdated の値が、今の観測になる。
    store
        .commit(at(1), vec![DeckEvent::SessionUpdated(session("s", owned))])
        .unwrap();
    assert_eq!(store.state().unwrap().sessions[0].observed, None);
}

/// 今の版の時点で、セッションが最後に動いた時刻。
fn moved(store: &dyn DeckStore, id: &SessionId) -> Option<Timestamp> {
    let rev = store.session_rev(id).unwrap()?;
    store.session_moved_at(id, rev).unwrap()
}

#[test]
fn session_moved_at_skips_versions_that_only_change_the_observation() {
    fn scenario(store: &mut dyn DeckStore) -> Vec<Option<Timestamp>> {
        let id = SessionId("s".into());
        let owned = Ownership::Owned(OwnedProcess { pid: 1 });
        let observed = |state: SessionState, offset: i64, freshness: Freshness| {
            let mut s = session("s", owned.clone());
            s.state = state;
            s.freshness = freshness;
            s.observed = Some(SessionObservation {
                at: at(offset),
                source: ObservationSource::StreamJson,
            });
            DeckEvent::SessionUpdated(s)
        };
        let mut log = vec![moved(store, &id)];
        // 始めた版。観測の時刻がない版は、記録した時刻にする。
        store
            .commit(
                at(5),
                vec![DeckEvent::SessionUpdated(session("s", owned.clone()))],
            )
            .unwrap();
        log.push(moved(store, &id));
        // 状態が変わった。観測の時刻を使う。
        store
            .commit(
                at(20),
                vec![observed(SessionState::Working, 10, Freshness::Fresh)],
            )
            .unwrap();
        log.push(moved(store, &id));
        // 観測だけの更新（rev を進めない）は動きではない。
        store
            .observe(
                &id,
                SessionObservation {
                    at: at(500),
                    source: ObservationSource::StreamJson,
                },
            )
            .unwrap();
        log.push(moved(store, &id));
        // 新しさだけが変わった版（観測が途切れた、戻った）も動きではない。
        store
            .commit(
                at(600),
                vec![observed(SessionState::Working, 500, Freshness::Stale)],
            )
            .unwrap();
        store
            .commit(
                at(700),
                vec![observed(SessionState::Working, 700, Freshness::Fresh)],
            )
            .unwrap();
        log.push(moved(store, &id));
        // ほかのセッションの版は混ぜない。
        store
            .commit(
                at(800),
                vec![DeckEvent::SessionUpdated(session("t", owned.clone()))],
            )
            .unwrap();
        log.push(moved(store, &id));
        // 観測だけの版がさかのぼる数より続けば、調べたうちいちばん古い版の時刻にする。
        for i in 0..deck_store::MOVE_LOOKBACK as i64 {
            let freshness = if i % 2 == 0 {
                Freshness::Stale
            } else {
                Freshness::Fresh
            };
            store
                .commit(
                    at(900 + i),
                    vec![observed(SessionState::Working, 900 + i, freshness)],
                )
                .unwrap();
        }
        log.push(moved(store, &id));
        log
    }
    let dir = tempfile::tempdir().unwrap();
    let mut sqlite = SqliteStore::open(location(dir.path())).unwrap();
    let mut memory = MemoryStore::default();
    let log = scenario(&mut sqlite);
    assert_eq!(log, scenario(&mut memory));
    assert_eq!(
        log,
        vec![
            None,
            Some(at(5)),
            Some(at(10)),
            Some(at(10)),
            Some(at(10)),
            Some(at(10)),
            Some(at(900)),
        ]
    );
}

#[test]
fn session_moved_at_ignores_restarts_and_settings() {
    fn scenario(store: &mut dyn DeckStore) -> Vec<Option<Timestamp>> {
        let id = SessionId("s".into());
        let owned = Ownership::Owned(OwnedProcess { pid: 1 });
        let version = |state: SessionState, preview: &str, observed: Option<i64>| {
            let mut s = session("s", owned.clone());
            s.state = state;
            s.last_message_preview = Some(preview.into());
            s.observed = observed.map(|offset| SessionObservation {
                at: at(offset),
                source: ObservationSource::StreamJson,
            });
            s.freshness = if observed.is_some() {
                Freshness::Fresh
            } else {
                Freshness::Unobserved
            };
            s
        };
        let mut log = Vec::new();
        let commit = |store: &mut dyn DeckStore, offset: i64, session: AgentSession| {
            store
                .commit(at(offset), vec![DeckEvent::SessionUpdated(session)])
                .unwrap();
            moved(store, &id)
        };
        log.push(commit(
            store,
            10,
            version(SessionState::Working, "a", Some(10)),
        ));
        // サービスの再起動：状態を unknown にし、観測を消す。そのあと同じ様子を観測し直す。
        log.push(commit(
            store,
            100,
            version(SessionState::Unknown, "a", None),
        ));
        log.push(commit(
            store,
            200,
            version(SessionState::Working, "a", Some(200)),
        ));
        // 名前・モデル・推論の強さ・権限のモードは人が変える設定なので、動きに数えない。
        let mut renamed = version(SessionState::Working, "a", Some(300));
        renamed.name = Some("新しい名前".into());
        renamed.model = Some("opus".into());
        renamed.effort = Some(deck_api::Effort::High);
        renamed.permission_mode = Some("plan".into());
        log.push(commit(store, 300, renamed.clone()));
        // 発言が変われば動き。
        renamed.last_message_preview = Some("b".into());
        renamed.observed = Some(SessionObservation {
            at: at(400),
            source: ObservationSource::StreamJson,
        });
        log.push(commit(store, 400, renamed));
        log
    }
    let dir = tempfile::tempdir().unwrap();
    let mut sqlite = SqliteStore::open(location(dir.path())).unwrap();
    let mut memory = MemoryStore::default();
    let log = scenario(&mut sqlite);
    assert_eq!(log, scenario(&mut memory));
    assert_eq!(
        log,
        vec![
            Some(at(10)),
            Some(at(10)),
            Some(at(10)),
            Some(at(10)),
            Some(at(400)),
        ]
    );
}

#[test]
fn session_moved_at_answers_as_of_a_version() {
    fn scenario(store: &mut dyn DeckStore) -> Vec<Option<Timestamp>> {
        let id = SessionId("s".into());
        let owned = Ownership::Owned(OwnedProcess { pid: 1 });
        let mut first = session("s", owned.clone());
        first.state = SessionState::Working;
        let mut second = first.clone();
        second.state = SessionState::Idle;
        let before = store
            .commit(at(10), vec![DeckEvent::SessionUpdated(first)])
            .unwrap();
        store
            .commit(at(20), vec![DeckEvent::SessionUpdated(second)])
            .unwrap();
        let now = store.session_rev(&id).unwrap().unwrap();
        vec![
            store.session_moved_at(&id, Rev(0)).unwrap(),
            store.session_moved_at(&id, before).unwrap(),
            store.session_moved_at(&id, now).unwrap(),
            store.session_moved_at(&SessionId("x".into()), now).unwrap(),
        ]
    }
    let dir = tempfile::tempdir().unwrap();
    let mut sqlite = SqliteStore::open(location(dir.path())).unwrap();
    let mut memory = MemoryStore::default();
    let log = scenario(&mut sqlite);
    assert_eq!(log, scenario(&mut memory));
    assert_eq!(log, vec![None, Some(at(10)), Some(at(20)), None]);
    assert_eq!(sqlite.session_rev(&SessionId("x".into())).unwrap(), None);
}

#[test]
fn a_binding_keeps_the_time_it_was_first_added() {
    fn scenario(store: &mut dyn DeckStore) -> Vec<Option<Timestamp>> {
        let bind = |session: &str| WorkBinding {
            target: BindingTarget::Track(TrackId("t".into())),
            session: SessionId(session.into()),
        };
        let mut log = Vec::new();
        let mut commit = |store: &mut dyn DeckStore, time, event| {
            store.commit(at(time), vec![event]).unwrap();
            let state = store.state().unwrap();
            log.push(state.bound_at.get(&bind("a")).copied());
            assert_eq!(state.bound_at.len(), state.bindings.len());
        };
        commit(store, 10, DeckEvent::BindingAdded(bind("a")));
        // もう一度足しても、最初の時刻のまま。
        commit(store, 20, DeckEvent::BindingAdded(bind("a")));
        commit(store, 30, DeckEvent::BindingAdded(bind("b")));
        // 外したら消え、足し直したら、その時刻になる。
        commit(store, 40, DeckEvent::BindingRemoved(bind("a")));
        commit(store, 50, DeckEvent::BindingAdded(bind("a")));
        log
    }
    let dir = tempfile::tempdir().unwrap();
    let mut sqlite = SqliteStore::open(location(dir.path())).unwrap();
    let mut memory = MemoryStore::default();
    let log = scenario(&mut sqlite);
    assert_eq!(log, scenario(&mut memory));
    assert_eq!(
        log,
        vec![Some(at(10)), Some(at(10)), Some(at(10)), None, Some(at(50))]
    );
}

#[test]
fn a_session_starts_at_its_first_version() {
    fn scenario(store: &mut dyn DeckStore) -> Vec<(String, Option<Timestamp>)> {
        let mut a = session(
            "a",
            Ownership::External(ExternalSession {
                source: ExternalSource::Hook,
            }),
        );
        // 渡した値は使わない。
        a.started_at = Some(at(-5));
        store
            .commit(at(10), vec![DeckEvent::SessionUpdated(a.clone())])
            .unwrap();
        a.state = SessionState::Working;
        store
            .commit(at(20), vec![DeckEvent::SessionUpdated(a)])
            .unwrap();
        let b = session(
            "b",
            Ownership::External(ExternalSession {
                source: ExternalSource::Hook,
            }),
        );
        store
            .commit(at(30), vec![DeckEvent::SessionUpdated(b)])
            .unwrap();
        let mut log: Vec<_> = store
            .state()
            .unwrap()
            .sessions
            .into_iter()
            .map(|s| (s.id.0, s.started_at))
            .collect();
        let EventsSince::Events(events) = events(store, 0, 100) else {
            panic!("続きを読めない");
        };
        log.extend(events.into_iter().filter_map(|e| match e.event {
            DeckEvent::SessionUpdated(s) => Some((s.id.0, s.started_at)),
            _ => None,
        }));
        log
    }
    let dir = tempfile::tempdir().unwrap();
    let mut sqlite = SqliteStore::open(location(dir.path())).unwrap();
    let mut memory = MemoryStore::default();
    let log = scenario(&mut sqlite);
    assert_eq!(log, scenario(&mut memory));
    let started_at = |id: &str, time| (id.to_string(), Some(at(time)));
    assert_eq!(
        log,
        vec![
            started_at("a", 10),
            started_at("b", 30),
            started_at("a", 10),
            started_at("a", 10),
            started_at("b", 30),
        ]
    );
    // 開き直しても同じ（出来事から先に読んでも）。ほかのプロセスが足したセッションも、覚えになければ探す。
    drop(sqlite);
    let external = || {
        Ownership::External(ExternalSession {
            source: ExternalSource::Hook,
        })
    };
    let first_started = |store: &SqliteStore| {
        let EventsSince::Events(events) = events(store, 0, 1) else {
            panic!("続きを読めない");
        };
        match &events[0].event {
            DeckEvent::SessionUpdated(s) => s.started_at,
            other => panic!("セッションの出来事ではない: {other:?}"),
        }
    };
    let mut reopened = SqliteStore::open(location(dir.path())).unwrap();
    assert_eq!(first_started(&reopened), Some(at(10)));
    assert_eq!(
        reopened.state().unwrap().sessions[0].started_at,
        Some(at(10))
    );
    let mut other = SqliteStore::open(location(dir.path())).unwrap();
    other
        .commit(
            at(40),
            vec![DeckEvent::SessionUpdated(session("c", external()))],
        )
        .unwrap();
    // 自分で初めて書いたセッションも同じ時刻になる。
    reopened
        .commit(
            at(50),
            vec![
                DeckEvent::SessionUpdated(session("d", external())),
                DeckEvent::SessionUpdated(session("d", external())),
            ],
        )
        .unwrap();
    let started: Vec<_> = reopened
        .state()
        .unwrap()
        .sessions
        .into_iter()
        .map(|s| (s.id.0, s.started_at))
        .collect();
    assert_eq!(
        started,
        vec![
            started_at("a", 10),
            started_at("b", 30),
            started_at("c", 40),
            started_at("d", 50),
        ]
    );
}

#[test]
fn timeline_rev_and_time_come_from_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = SqliteStore::open(location(dir.path())).unwrap();
    let DeckEvent::TimelineAppended(mut entry) = fixture("timeline_appended") else {
        panic!("timeline の見本ではない");
    };
    entry.rev = Rev(999);
    entry.at = at(-999);
    store
        .commit(at(3), vec![DeckEvent::TimelineAppended(entry)])
        .unwrap();
    let page = store
        .timeline(&TimelineQuery {
            before: None,
            limit: 10,
        })
        .unwrap();
    assert_eq!((page.entries[0].rev, page.entries[0].at), (Rev(1), at(3)));
}

#[test]
fn project_timeline_keeps_the_project_and_its_sessions() {
    fn entry(project: Option<&str>, session: Option<&str>) -> DeckEvent {
        DeckEvent::TimelineAppended(TimelineEntry {
            rev: Rev(0),
            at: at(0),
            kind: TimelineKind::SessionStarted,
            summary: "架空の出来事".into(),
            work: project.map(|project| WorkRef {
                project: ProjectId(project.into()),
                ..work_ref()
            }),
            session: session.map(|session| SessionId(session.into())),
        })
    }
    fn revs(page: &TimelinePage) -> Vec<i64> {
        page.entries.iter().map(|entry| entry.rev.0).collect()
    }
    let dir = tempfile::tempdir().unwrap();
    let mut sqlite = SqliteStore::open(location(dir.path())).unwrap();
    let mut memory = MemoryStore::default();
    let stores: [&mut dyn DeckStore; 2] = [&mut sqlite, &mut memory];
    for store in stores {
        // rev 1〜6。企画 p の作業、p に紐づくセッション s1、どちらでもないもの、の順に並べる。
        for (offset, event) in [
            entry(Some("p"), None),
            entry(Some("other"), Some("s1")),
            entry(Some("other"), Some("s2")),
            entry(None, Some("s1")),
            entry(None, None),
            entry(Some("p"), Some("s2")),
        ]
        .into_iter()
        .enumerate()
        {
            store.commit(at(offset as i64), vec![event]).unwrap();
        }
        let scope = TimelineScope {
            project: ProjectId("p".into()),
            sessions: vec![SessionId("s1".into()), SessionId("none".into())],
        };
        let page = |before, limit| {
            store
                .project_timeline(&scope, &TimelineQuery { before, limit })
                .unwrap()
        };
        let all = page(None, 10);
        assert_eq!((revs(&all), all.has_more), (vec![6, 4, 2, 1], false));
        let first = page(None, 2);
        assert_eq!((revs(&first), first.has_more), (vec![6, 4], true));
        let rest = page(Some(Rev(4)), 2);
        assert_eq!((revs(&rest), rest.has_more), (vec![2, 1], false));
        // セッションを渡さなければ、作業が企画のものだけが残る。
        let works_only = store
            .project_timeline(
                &TimelineScope {
                    project: ProjectId("p".into()),
                    sessions: vec![],
                },
                &TimelineQuery {
                    before: None,
                    limit: 10,
                },
            )
            .unwrap();
        assert_eq!(revs(&works_only), vec![6, 1]);
    }
}

#[test]
fn coordinator_index_matches_and_survives_reopening() {
    fn scenario(
        store: &mut dyn DeckStore,
    ) -> (Vec<CoordinatorRecord>, Vec<CoordinatorSessionRecord>) {
        let id = CoordinatorId("project-p".into());
        let mut record = CoordinatorRecord {
            id: id.clone(),
            project: Some(ProjectId("p".into())),
            created_at: at(0),
            generation: 0,
            session: Some(SessionId("s1".into())),
            generation_started_at: Some(at(1)),
            used: true,
            context_tokens: Some(u32::MAX),
            last_handoff_at: None,
            last_handoff_file: None,
            last_error: Some("失敗".into()),
        };
        store.put_coordinator(&record).unwrap();
        let global = CoordinatorRecord {
            id: CoordinatorId("global".into()),
            project: None,
            session: None,
            used: false,
            context_tokens: None,
            generation_started_at: None,
            last_error: None,
            ..record.clone()
        };
        store.put_coordinator(&global).unwrap();
        let mut first = CoordinatorSessionRecord {
            coordinator: id.clone(),
            session: SessionId("s1".into()),
            generation: 0,
            started_at: at(1),
            ended_at: None,
            reason: None,
            handoff_file: None,
        };
        store.put_coordinator_session(&first).unwrap();
        // 引き継ぎのあと。作った時刻と企画は変わらない。
        record.generation = 1;
        record.session = Some(SessionId("s2".into()));
        record.last_handoff_at = Some(at(2));
        record.last_handoff_file = Some("0000-x.md".into());
        record.last_error = None;
        record.created_at = at(9);
        record.project = None;
        store.put_coordinator(&record).unwrap();
        first.ended_at = Some(at(2));
        first.reason = Some(HandoffReason::Tokens);
        first.handoff_file = Some("0000-x.md".into());
        store.put_coordinator_session(&first).unwrap();
        store
            .put_coordinator_session(&CoordinatorSessionRecord {
                session: SessionId("s2".into()),
                generation: 1,
                started_at: at(3),
                ended_at: None,
                reason: None,
                handoff_file: None,
                ..first.clone()
            })
            .unwrap();
        assert_eq!(store.coordinator_sessions(&id, 1).unwrap().len(), 1);
        (
            store.coordinators().unwrap(),
            store.coordinator_sessions(&id, 10).unwrap(),
        )
    }

    let dir = tempfile::tempdir().unwrap();
    let mut sqlite = SqliteStore::open(location(dir.path())).unwrap();
    let from_sqlite = scenario(&mut sqlite);
    assert_eq!(from_sqlite, scenario(&mut MemoryStore::default()));
    let (coordinators, sessions) = from_sqlite;
    assert_eq!(coordinators.len(), 2);
    assert_eq!(coordinators[0].created_at, at(0));
    assert_eq!(coordinators[0].project, Some(ProjectId("p".into())));
    assert_eq!(sessions[0].session, SessionId("s2".into()));
    assert_eq!(sessions[1].reason, Some(HandoffReason::Tokens));
    assert_eq!(sqlite.state().unwrap().rev, Rev(0));

    drop(sqlite);
    let reopened = SqliteStore::open(location(dir.path())).unwrap();
    assert_eq!(reopened.coordinators().unwrap(), coordinators);
}

#[test]
fn board_outbox_matches_and_drops_stale_results() {
    fn scenario(store: &mut dyn DeckStore) -> Vec<String> {
        let mut log = Vec::new();
        let issue = github(127);
        let pr = github(134);
        // owner は小文字にそろう。同じ PR が2つの board に入っても別の行になる。
        let (two, three) = (BoardRef::new("Example", 2), BoardRef::new("example", 3));
        let item =
            |board: &BoardRef, item: &GitHubItem, status: Option<Column>, offset: i64| BoardItem {
                board: board.clone(),
                item: item.clone(),
                project_item_id: format!("PVTI_{offset}"),
                status,
                github_updated_at: at(offset),
            };
        let mv = |board: &BoardRef, item: &GitHubItem, column: Column| BoardMove {
            board: board.clone(),
            item: item.clone(),
            column,
            label: None,
        };
        store.put_board_item(&item(&two, &pr, None, 0)).unwrap();
        store
            .put_board_item(&item(&two, &issue, Some(Column::Todo), 1))
            .unwrap();
        store
            .put_board_item(&item(&two, &pr, Some(Column::Done), 2))
            .unwrap();
        store
            .put_board_item(&item(&three, &pr, Some(Column::Idea), 3))
            .unwrap();
        log.push(format!("{:?}", store.board_items().unwrap()));

        let rev = store
            .write(
                at(10),
                StoreWrite {
                    events: vec![DeckEvent::TrackUpdated(sample_track())],
                    moves: vec![
                        mv(&two, &issue, Column::InProgress),
                        mv(&two, &pr, Column::InProgress),
                        mv(&three, &pr, Column::InProgress),
                    ],
                    response: None,

                    ..StoreWrite::default()
                },
            )
            .unwrap();
        log.push(format!("{rev:?} {:?}", store.outbox().unwrap()));
        let first = store.outbox().unwrap();
        let (old_issue, pr_entry) = (first[0].clone(), first[1].clone());

        // 送っている間に同じ項目を積み直すと、古い seq の結果では消えず、書き換わらない。
        let again = StoreWrite {
            moves: vec![mv(&two, &issue, Column::Preview)],
            ..StoreWrite::default()
        };
        store.write(at(11), again).unwrap();
        log.push(format!("{}", store.finish_outbox(&old_issue).unwrap()));
        log.push(format!(
            "{}",
            store.retry_outbox(&old_issue, at(99), "old").unwrap()
        ));
        log.push(format!(
            "{}",
            store.retry_outbox(&pr_entry, at(100), "boom").unwrap()
        ));
        log.push(format!("{:?}", store.outbox().unwrap()));
        let newest = store.outbox().unwrap();
        let newest = newest.iter().find(|e| e.item == issue).unwrap();
        log.push(format!("{}", store.finish_outbox(newest).unwrap()));

        // 再送の鍵と列の移動を一緒に書く。同じ鍵の2回目は、移動も積まない。
        let key = IdempotencyKey("move".into());
        let keyed = || StoreWrite {
            moves: vec![mv(&two, &issue, Column::Done)],
            response: Some(IdempotentResponse {
                key: key.clone(),
                response: "ok".into(),
            }),
            ..StoreWrite::default()
        };
        log.push(format!("{:?}", store.write(at(12), keyed())));
        log.push(format!("{:?}", store.idempotent_response(&key).unwrap()));
        log.push(format!("{:?}", store.write(at(13), keyed())));
        log.push(format!("{:?}", store.outbox().unwrap()));

        // 出来事が断られたら、outbox にも積まない。
        let failed = store.write(
            at(14),
            StoreWrite {
                events: vec![track_with("tr-other", &[127])],
                moves: vec![mv(&two, &issue, Column::Idea)],
                response: None,

                ..StoreWrite::default()
            },
        );
        log.push(format!("{failed:?}"));
        log.push(format!("{:?}", store.outbox().unwrap()));

        // 失敗している待ちを積み直すと、回数・次に送る時刻・理由を引き継ぐ。諦めた待ちは数え直す。
        let waiting = |store: &mut dyn DeckStore| {
            let entries = store.outbox().unwrap();
            entries
                .into_iter()
                .find(|e| e.board == two && e.item == pr)
                .unwrap()
        };
        let move_pr = |column: Column| StoreWrite {
            moves: vec![mv(&two, &pr, column)],
            ..StoreWrite::default()
        };
        store.write(at(15), move_pr(Column::Preview)).unwrap();
        let carried = waiting(store);
        assert_eq!(
            (carried.attempts, carried.next_at, carried.enqueued_at),
            (1, at(100), at(15))
        );
        assert_eq!(carried.last_error.as_deref(), Some("boom"));
        for _ in carried.attempts..OUTBOX_MAX_ATTEMPTS {
            let entry = waiting(store);
            store.retry_outbox(&entry, at(200), "still").unwrap();
        }
        store.write(at(16), move_pr(Column::Done)).unwrap();
        let fresh = waiting(store);
        assert_eq!(
            (fresh.attempts, fresh.next_at, fresh.last_error),
            (0, at(16), None)
        );
        log
    }

    let dir = tempfile::tempdir().unwrap();
    let mut sqlite = SqliteStore::open(location(dir.path())).unwrap();
    let mut memory = MemoryStore::default();
    let from_sqlite = scenario(&mut sqlite);
    assert_eq!(from_sqlite, scenario(&mut memory));
    assert_eq!(from_sqlite[2], "false");
    assert_eq!(from_sqlite[3], "false");
    assert_eq!(from_sqlite[4], "true");
    assert_eq!(from_sqlite[6], "true");
    assert!(from_sqlite[7].starts_with("Ok("), "{}", from_sqlite[7]);
    assert_eq!(from_sqlite[8], r#"Some("ok")"#);
    assert!(from_sqlite[9].contains("Conflict"), "{}", from_sqlite[9]);
    assert!(from_sqlite[11].contains("Conflict"), "{}", from_sqlite[11]);
    assert_eq!(from_sqlite[10], from_sqlite[12]);
    let items = sqlite.board_items().unwrap();
    assert_eq!(items.len(), 3);
    assert!(items.iter().all(|i| i.board.owner() == "example"));
    let outbox = sqlite.outbox().unwrap();
    assert_eq!(outbox.len(), 3);
    assert!(
        outbox
            .iter()
            .any(|e| e.item == github(127) && e.column == Column::Done)
    );
    assert_same(&sqlite, &memory);
    drop(sqlite);
    let reopened = SqliteStore::open(location(dir.path())).unwrap();
    assert_eq!(reopened.outbox().unwrap(), memory.outbox().unwrap());
    assert_eq!(
        reopened.board_items().unwrap(),
        memory.board_items().unwrap()
    );
}

#[test]
fn board_outbox_keeps_the_label_until_a_move_says_otherwise() {
    fn scenario(store: &mut dyn DeckStore) -> Vec<Option<bool>> {
        let board = BoardRef::new("example", 2);
        let issue = github(127);
        let write =
            |store: &mut dyn DeckStore, offset: i64, column: Column, label: Option<bool>| {
                let moves = vec![BoardMove {
                    board: board.clone(),
                    item: issue.clone(),
                    column,
                    label,
                }];
                let write = StoreWrite {
                    moves,
                    ..StoreWrite::default()
                };
                store.write(at(offset), write).unwrap();
                store.outbox().unwrap()[0].label
            };
        let mut log = Vec::new();
        // 付ける待ちを、ラベルに触らない書き直しで積み直しても、付けるまま。
        log.push(write(store, 1, Column::Todo, Some(true)));
        log.push(write(store, 2, Column::Todo, None));
        // 諦めた待ちからも引き継ぐ。
        for _ in 0..OUTBOX_MAX_ATTEMPTS {
            let entry = store.outbox().unwrap()[0].clone();
            store.retry_outbox(&entry, at(3), "boom").unwrap();
        }
        log.push(write(store, 4, Column::Todo, None));
        // 外す操作が来れば、外すに変わる。
        log.push(write(store, 5, Column::Idea, Some(false)));
        let entry = store.outbox().unwrap()[0].clone();
        store.finish_outbox(&entry).unwrap();
        // 送り終えたあとの待ちは引き継がない。
        log.push(write(store, 6, Column::Idea, None));
        log
    }

    let dir = tempfile::tempdir().unwrap();
    let mut sqlite = SqliteStore::open(location(dir.path())).unwrap();
    let mut memory = MemoryStore::default();
    let from_sqlite = scenario(&mut sqlite);
    assert_eq!(from_sqlite, scenario(&mut memory));
    assert_eq!(
        from_sqlite,
        vec![Some(true), Some(true), Some(true), Some(false), None]
    );
    drop(sqlite);
    let reopened = SqliteStore::open(location(dir.path())).unwrap();
    assert_eq!(reopened.outbox().unwrap(), memory.outbox().unwrap());
}

/// ラベルだけを済みにすると、列の待ちは残り、失敗の数え直しですぐ送れる。積み直した待ちには触らない。
#[test]
fn board_outbox_settles_only_the_label() {
    fn scenario(store: &mut dyn DeckStore) -> Vec<String> {
        let write = |store: &mut dyn DeckStore, offset: i64, column: Column| {
            let write = StoreWrite {
                moves: vec![BoardMove {
                    board: BoardRef::new("example", 2),
                    item: github(127),
                    column,
                    label: Some(true),
                }],
                ..StoreWrite::default()
            };
            store.write(at(offset), write).unwrap();
            store.outbox().unwrap()[0].clone()
        };
        let mut log = Vec::new();
        let old = write(store, 1, Column::Todo);
        let entry = write(store, 2, Column::InProgress);
        store.retry_outbox(&entry, at(500), "boom").unwrap();
        for entry in [&old, &entry] {
            log.push(format!("{}", store.settle_outbox_label(entry).unwrap()));
            log.push(format!("{:?}", store.outbox().unwrap()));
        }
        log
    }

    let dir = tempfile::tempdir().unwrap();
    let mut sqlite = SqliteStore::open(location(dir.path())).unwrap();
    let mut memory = MemoryStore::default();
    let log = scenario(&mut sqlite);
    assert_eq!(log, scenario(&mut memory));
    assert_eq!((log[0].as_str(), log[2].as_str()), ("false", "true"));
    let left = &sqlite.outbox().unwrap()[0];
    assert_eq!(left.column, Column::InProgress);
    assert_eq!((left.label, left.attempts), (None, 0));
    assert_eq!((left.next_at, &left.last_error), (at(2), &None));
}

fn handling(action: deck_api::RestartAction, reason: &str, time: i64) -> deck_api::RestartHandling {
    deck_api::RestartHandling {
        at: at(time),
        action,
        reason: reason.into(),
    }
}

#[test]
fn a_restart_handling_stays_until_a_newer_one_is_recorded() {
    use deck_api::RestartAction;
    fn scenario(store: &mut dyn DeckStore) -> Vec<Option<deck_api::RestartHandling>> {
        let mut a = session("a", Ownership::Owned(OwnedProcess { pid: 1 }));
        store
            .commit(at(10), vec![DeckEvent::SessionUpdated(a.clone())])
            .unwrap();
        a.restart_handling = Some(handling(RestartAction::DotNotified, "dot に知らせた", 20));
        store
            .commit(at(20), vec![DeckEvent::SessionUpdated(a.clone())])
            .unwrap();
        // 扱いを渡さない版（ふつうの状態の変化）でも、前の扱いを持つ。
        a.restart_handling = None;
        a.state = SessionState::Working;
        store
            .commit(at(30), vec![DeckEvent::SessionUpdated(a.clone())])
            .unwrap();
        a.restart_handling = Some(handling(RestartAction::Resumed, "続きを頼んだ", 40));
        store
            .commit(at(40), vec![DeckEvent::SessionUpdated(a.clone())])
            .unwrap();
        // 前に読んだ古い扱いを渡しても、巻き戻らない。
        a.restart_handling = Some(handling(RestartAction::DotNotified, "dot に知らせた", 20));
        store
            .commit(at(50), vec![DeckEvent::SessionUpdated(a)])
            .unwrap();
        let mut log = vec![store.state().unwrap().sessions[0].restart_handling.clone()];
        let EventsSince::Events(events) = events(store, 0, 100) else {
            panic!("続きを読めない");
        };
        log.extend(events.into_iter().filter_map(|e| match e.event {
            DeckEvent::SessionUpdated(s) => Some(s.restart_handling),
            _ => None,
        }));
        log
    }
    let dir = tempfile::tempdir().unwrap();
    let mut sqlite = SqliteStore::open(location(dir.path())).unwrap();
    let mut memory = MemoryStore::default();
    let log = scenario(&mut sqlite);
    assert_eq!(log, scenario(&mut memory));
    let notified = Some(handling(RestartAction::DotNotified, "dot に知らせた", 20));
    let resumed = Some(handling(RestartAction::Resumed, "続きを頼んだ", 40));
    assert_eq!(
        log,
        vec![
            resumed.clone(),
            None,
            notified.clone(),
            notified,
            resumed.clone(),
            resumed
        ]
    );
}

/// 更新のための一時停止はサービスが返すときに埋める。渡しても保存せず、状態と出来事のどちらでも省く。
#[test]
fn a_pause_for_update_is_not_stored() {
    fn scenario(store: &mut dyn DeckStore) {
        let mut a = session("a", Ownership::Owned(OwnedProcess { pid: 1 }));
        a.paused_for_update = Some(at(10));
        store
            .commit(at(10), vec![DeckEvent::SessionUpdated(a)])
            .unwrap();
        assert_eq!(store.state().unwrap().sessions[0].paused_for_update, None);
        let EventsSince::Events(events) = events(store, 0, 100) else {
            panic!("続きを読めない");
        };
        let [event] = events.as_slice() else {
            panic!("出来事が1つでない: {events:?}");
        };
        let DeckEvent::SessionUpdated(read) = &event.event else {
            panic!("セッションの出来事でない: {event:?}");
        };
        assert_eq!(read.paused_for_update, None);
    }
    let dir = tempfile::tempdir().unwrap();
    scenario(&mut SqliteStore::open(location(dir.path())).unwrap());
    scenario(&mut MemoryStore::default());
}

#[test]
fn an_unknown_restart_action_reads_as_no_handling() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = SqliteStore::open(location(dir.path())).unwrap();
    let mut a = session("a", Ownership::Owned(OwnedProcess { pid: 1 }));
    a.restart_handling = Some(handling(
        deck_api::RestartAction::Left,
        "何もしなかった",
        10,
    ));
    store
        .commit(at(10), vec![DeckEvent::SessionUpdated(a)])
        .unwrap();
    drop(store);
    // 後の版が足した扱いを書いたものとして、知らない値に書き換える。
    let c = rusqlite::Connection::open(dir.path().join("deck.sqlite3")).unwrap();
    c.execute(
        "UPDATE session_restart_handlings SET action = 'later_action'",
        [],
    )
    .unwrap();
    drop(c);
    let store = SqliteStore::open(location(dir.path())).unwrap();
    assert_eq!(store.state().unwrap().sessions[0].restart_handling, None);
}

/// 前の版（扱いの表を知らない V31 のコード）でも、扱いを足した保存先を読み書きでき、新しい版で開き直すと
/// 扱いが残る（`docs/data-compat.md`）。
#[test]
fn the_previous_version_reads_and_writes_a_store_with_restart_handlings() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = session("a", Ownership::Owned(OwnedProcess { pid: 1 }));
    a.restart_handling = Some(handling(
        deck_api::RestartAction::Left,
        "何もしなかった",
        10,
    ));
    {
        let mut store = SqliteStore::open(location(dir.path())).unwrap();
        store
            .commit(at(10), vec![DeckEvent::SessionUpdated(a.clone())])
            .unwrap();
    }
    {
        let mut previous = SqliteStore::create_up_to_version(location(dir.path()), 31).unwrap();
        assert_eq!(previous.state().unwrap().sessions.len(), 1);
        a.state = SessionState::Working;
        a.restart_handling = None;
        previous
            .commit(at(20), vec![DeckEvent::SessionUpdated(a)])
            .unwrap();
    }
    let store = SqliteStore::open(location(dir.path())).unwrap();
    let now = &store.state().unwrap().sessions[0];
    assert_eq!(now.state, SessionState::Working);
    assert_eq!(
        now.restart_handling,
        Some(handling(
            deck_api::RestartAction::Left,
            "何もしなかった",
            10
        ))
    );
}

#[test]
fn finished_turns_are_read_by_the_time_they_ended() {
    fn turn(session: &str, cost_usd: f64) -> DeckEvent {
        DeckEvent::TurnFinished(TurnFinished {
            session: SessionId(session.into()),
            turn_id: None,
            is_error: false,
            stop_reason: Some("end_turn".into()),
            duration_ms: 1_000,
            usage: Usage {
                input_tokens: 10,
                output_tokens: 20,
                cache_read_tokens: 30,
                cost_usd,
            },
            models: Vec::new(),
        })
    }
    fn scenario(store: &mut dyn DeckStore) -> Vec<(Timestamp, String, f64)> {
        store.commit(at(10), vec![turn("a", 0.5)]).unwrap();
        store
            .commit(at(20), vec![turn("b", 0.25), turn("a", 0.125)])
            .unwrap();
        store.commit(at(30), vec![turn("a", 1.0)]).unwrap();
        // 始まりは含み、終わりは含まない。
        store
            .finished_turns(at(10), at(30))
            .unwrap()
            .into_iter()
            .map(|(at, turn)| (at, turn.session.0, turn.usage.cost_usd))
            .collect()
    }
    let dir = tempfile::tempdir().unwrap();
    let mut sqlite = SqliteStore::open(location(dir.path())).unwrap();
    let mut memory = MemoryStore::default();
    let turns = scenario(&mut sqlite);
    assert_eq!(turns, scenario(&mut memory));
    assert_eq!(
        turns,
        vec![
            (at(10), "a".into(), 0.5),
            (at(20), "b".into(), 0.25),
            (at(20), "a".into(), 0.125),
        ]
    );
    assert!(sqlite.finished_turns(at(31), at(40)).unwrap().is_empty());

    // 版の後ろだけを読む口は、時刻で読んだ全部と同じ並びで、読んだ版の後は空。
    let all = sqlite.finished_turns_after(Rev(0)).unwrap();
    assert_eq!(all, memory.finished_turns_after(Rev(0)).unwrap());
    assert_eq!(all.len(), 4);
    let (second, last) = (all[1].0, all[3].0);
    assert_eq!(sqlite.finished_turns_after(second).unwrap(), all[2..]);
    assert!(sqlite.finished_turns_after(last).unwrap().is_empty());
}

#[test]
fn the_models_of_a_finished_turn_are_kept_in_order() {
    fn turn(models: &[&str]) -> DeckEvent {
        DeckEvent::TurnFinished(TurnFinished {
            session: SessionId("s".into()),
            turn_id: None,
            is_error: false,
            stop_reason: None,
            duration_ms: 0,
            usage: Usage {
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: 0,
                cost_usd: 0.0,
            },
            models: models.iter().map(ToString::to_string).collect(),
        })
    }
    fn scenario(store: &mut dyn DeckStore) -> Vec<Vec<String>> {
        store
            .commit(at(10), vec![turn(&["main", "helper"]), turn(&[])])
            .unwrap();
        store
            .finished_turns(at(0), at(20))
            .unwrap()
            .into_iter()
            .map(|(_, turn)| turn.models)
            .collect()
    }
    let dir = tempfile::tempdir().unwrap();
    let mut sqlite = SqliteStore::open(location(dir.path())).unwrap();
    let kept = scenario(&mut sqlite);
    assert_eq!(kept, scenario(&mut MemoryStore::default()));
    assert_eq!(
        kept,
        vec![vec!["main".to_string(), "helper".into()], vec![]]
    );
}

#[test]
fn track_columns_start_with_the_column_before_the_period() {
    fn moved(id: &str, column: Column) -> DeckEvent {
        let mut track = track(id, &[]);
        track.column = column;
        DeckEvent::TrackUpdated(track)
    }
    fn scenario(store: &mut dyn DeckStore) -> Vec<(Timestamp, String, Column)> {
        store.commit(at(5), vec![moved("a", Column::Todo)]).unwrap();
        store
            .commit(at(8), vec![moved("a", Column::InProgress)])
            .unwrap();
        store
            .commit(at(9), vec![moved("old", Column::Done)])
            .unwrap();
        store
            .commit(
                at(20),
                vec![moved("a", Column::Preview), moved("b", Column::Todo)],
            )
            .unwrap();
        store
            .commit(at(30), vec![moved("a", Column::Done)])
            .unwrap();
        // 期間の前の最後の版は時刻を始めに直して先に、終わりの時刻の版は入れない。
        store
            .track_columns(at(10), at(30))
            .unwrap()
            .into_iter()
            .map(|row| (row.at, row.track.0, row.column))
            .collect()
    }
    let dir = tempfile::tempdir().unwrap();
    let mut sqlite = SqliteStore::open(location(dir.path())).unwrap();
    let mut memory = MemoryStore::default();
    let rows = scenario(&mut sqlite);
    assert_eq!(rows, scenario(&mut memory));
    assert_eq!(
        rows,
        vec![
            (at(10), "a".into(), Column::InProgress),
            (at(10), "old".into(), Column::Done),
            (at(20), "a".into(), Column::Preview),
            (at(20), "b".into(), Column::Todo),
        ]
    );
}

/// 会話の役割と、Track の自動の開始で始めたかは、全部を読まずに聞いても、全状態から求めた値と同じ（#1809）。
#[test]
fn the_start_of_a_session_matches_the_whole_state() {
    fn auto(id: &str, session: Option<&str>) -> Track {
        let mut track = track(id, &[]);
        track.archived_at = None;
        track.auto_start = Some(AutoStart {
            prompt: None,
            started: Some(AutoStarted {
                at: at(3),
                session: session.map(|id| SessionId(id.into())),
                error: session.is_none().then(|| "始められない".into()),
            }),
        });
        track
    }
    fn with_role(id: &str, role: Option<SessionRole>) -> DeckEvent {
        let owned = Ownership::Owned(OwnedProcess { pid: 1 });
        let mut session = session(id, owned);
        session.role = role;
        DeckEvent::SessionUpdated(session)
    }
    fn scenario(store: &mut dyn DeckStore) -> Vec<(Option<SessionRole>, bool)> {
        // 前の版の役割と、前の版の自動の開始は使わない。
        let mut waiting = auto("again", None);
        waiting.auto_start.as_mut().unwrap().started = None;
        let shelved = Track {
            archived_at: Some(at(20)),
            ..auto("shelved", Some("shelved"))
        };
        let batches = [
            vec![
                with_role("dot", Some(SessionRole::Work)),
                with_role("work", None),
                with_role("plain", Some(SessionRole::Coordinator)),
                with_role("again", None),
                with_role("shelved", None),
                DeckEvent::TrackUpdated(auto("again", Some("again"))),
                DeckEvent::TrackUpdated(auto("shelved", Some("shelved"))),
            ],
            vec![
                with_role("dot", Some(SessionRole::Coordinator)),
                with_role("plain", None),
                DeckEvent::TrackUpdated(auto("work", Some("work"))),
                DeckEvent::TrackUpdated(auto("failed", None)),
                // 会話の記録より先に、始めた印だけが付くことがある。
                DeckEvent::TrackUpdated(auto("early", Some("early"))),
                DeckEvent::TrackUpdated(waiting),
                DeckEvent::TrackUpdated(shelved),
            ],
        ];
        for batch in batches {
            store.commit(at(5), batch).unwrap();
        }
        let state = store.state().unwrap();
        ["dot", "work", "plain", "again", "shelved", "early", "none"]
            .into_iter()
            .map(|id| {
                let id = SessionId(id.into());
                let start = store.session_start(&id).unwrap();
                let known = state.sessions.iter().find(|s| s.id == id);
                assert_eq!(start.role, known.and_then(|s| s.role), "{id}");
                let auto = state.tracks.iter().filter_map(|t| t.auto_start.as_ref());
                let mut started = auto.filter_map(|a| a.started.as_ref());
                let by_auto = started.any(|s| s.session.as_ref() == Some(&id));
                assert_eq!(start.auto_started, by_auto, "{id}");
                (start.role, start.auto_started)
            })
            .collect()
    }
    let dir = tempfile::tempdir().unwrap();
    let mut sqlite = SqliteStore::open(location(dir.path())).unwrap();
    let mut memory = MemoryStore::default();
    let rows = scenario(&mut sqlite);
    assert_eq!(rows, scenario(&mut memory));
    assert_eq!(
        rows,
        [
            (Some(SessionRole::Coordinator), false),
            (None, true),
            (None, false),
            (None, false),
            (None, false),
            (None, true),
            (None, false),
        ]
    );
}

/// 設定 API の応答の控え（#272）：同じ主体・経路・企画・キーの控えがすでにあれば、2回目の確定は全体が
/// 失敗し、設定・旧設定・監査・控えのどれも変わらない。本物と MemoryStore で同じであること。
#[test]
fn a_second_commit_with_the_same_settings_reply_key_fails_whole_in_both_stores() {
    use deck_store::{IdempotentResponse, PressureAudit, PressureCommit, SettingsIdempotency};

    fn scenario(store: &mut dyn DeckStore) -> Vec<String> {
        let project = ProjectId("p".into());
        let commit = |generation: u64, hold: u32, operation: &str| PressureCommit {
            project: project.clone(),
            record: PressureRecord {
                generation,
                ..Default::default()
            },
            legacy: Some(Some((hold, None))),
            idempotency: Some(SettingsIdempotency {
                principal: "u".into(),
                route: "PUT".into(),
                project: project.clone(),
                key: IdempotencyKey("k".into()),
                fingerprint: format!("fp{generation}"),
                status: 200,
                headers: "{}".into(),
                body: format!("body{generation}"),
            }),
            older_version_reply: Some(IdempotentResponse {
                key: IdempotencyKey(format!("older{generation}")),
                response: "{}".into(),
            }),
            audit: vec![PressureAudit {
                at: at(1),
                project: project.clone(),
                operation: operation.into(),
                principal: "u".into(),
                generation,
                detail: String::new(),
            }],
            at: at(1),
            expect: None,
        };
        let mut log = Vec::new();
        store.commit_pressure(commit(1, 6, "first")).unwrap();
        // 2回目：同じキー。Io（主キー違反）で全体が失敗する。
        let second = store.commit_pressure(commit(2, 7, "second"));
        log.push(format!(
            "second is Io: {}",
            matches!(second, Err(StoreError::Io(_)))
        ));
        log.push(format!(
            "{:?}",
            store
                .pressure_record(&project)
                .unwrap()
                .map(|r| r.generation)
        ));
        log.push(format!(
            "{:?}",
            store
                .state()
                .unwrap()
                .attention_limits
                .iter()
                .map(|l| l.hold_limit)
                .collect::<Vec<_>>()
        ));
        log.push(format!(
            "{:?}",
            store
                .pressure_audit(&project)
                .unwrap()
                .iter()
                .map(|a| a.operation.clone())
                .collect::<Vec<_>>()
        ));
        let saved = store
            .settings_idempotency("u", "PUT", &project, &IdempotencyKey("k".into()))
            .unwrap()
            .map(|r| r.body);
        log.push(format!("{saved:?}"));
        for key in ["older1", "older2"] {
            let row = store.idempotent_response(&IdempotencyKey(key.into()));
            log.push(format!("{:?}", row.unwrap()));
        }
        log
    }

    let dir = tempfile::tempdir().unwrap();
    let from_sqlite = scenario(&mut SqliteStore::open(location(dir.path())).unwrap());
    let from_memory = scenario(&mut MemoryStore::default());
    assert_eq!(from_sqlite, from_memory);
    assert_eq!(
        from_memory[5..],
        [r#"Some("{}")"#, "None"],
        "失敗した確定は、前の版が読む従来の表にも残らない"
    );
    assert_eq!(from_memory[0], "second is Io: true");
    assert_eq!(from_memory[1], "Some(1)");
    assert_eq!(from_memory[2], "[6]");
    assert_eq!(from_memory[3], r#"["first"]"#);
    assert_eq!(from_memory[4], r#"Some("body1")"#);
}

/// 注意予算の控えと監査の片付け（#783）：境の時刻より前のものだけを全企画から消し、設定・旧設定・従来の表は残す。
#[test]
fn pruning_removes_only_the_old_settings_replies_and_audits_in_both_stores() {
    use deck_store::{IdempotentResponse, PressureAudit, PressureCommit, SettingsIdempotency};

    fn scenario(store: &mut dyn DeckStore) -> Vec<String> {
        let projects = ["p", "q"].map(|id| ProjectId(id.into()));
        for project in &projects {
            for (generation, secs) in [(1, 99), (2, 100), (3, 101)] {
                store
                    .commit_pressure(PressureCommit {
                        project: project.clone(),
                        record: PressureRecord {
                            generation,
                            ..Default::default()
                        },
                        legacy: Some(Some((6, None))),
                        idempotency: Some(SettingsIdempotency {
                            principal: "u".into(),
                            route: "PUT".into(),
                            project: project.clone(),
                            key: IdempotencyKey(format!("k{secs}")),
                            fingerprint: "fp".into(),
                            status: 200,
                            headers: "{}".into(),
                            body: format!("body{secs}"),
                        }),
                        older_version_reply: Some(IdempotentResponse {
                            key: IdempotencyKey(format!("{}{secs}", project.0)),
                            response: "{}".into(),
                        }),
                        audit: vec![PressureAudit {
                            at: at(secs),
                            project: project.clone(),
                            operation: format!("op{secs}"),
                            principal: "u".into(),
                            generation,
                            detail: String::new(),
                        }],
                        at: at(secs),
                        expect: None,
                    })
                    .unwrap();
            }
        }
        let mut log = vec![
            format!("{}", store.prune_pressure(at(100)).unwrap()),
            format!("{}", store.prune_pressure(at(100)).unwrap()),
        ];
        for project in &projects {
            let replies: Vec<_> = [99, 100, 101]
                .iter()
                .filter_map(|secs| {
                    let key = IdempotencyKey(format!("k{secs}"));
                    store
                        .settings_idempotency("u", "PUT", project, &key)
                        .unwrap()
                })
                .map(|saved| saved.body)
                .collect();
            let audits: Vec<_> = store
                .pressure_audit(project)
                .unwrap()
                .into_iter()
                .map(|audit| audit.operation)
                .collect();
            let record = store.pressure_record(project).unwrap().unwrap();
            let older = store
                .idempotent_response(&IdempotencyKey(format!("{}99", project.0)))
                .unwrap();
            log.push(format!(
                "{replies:?} {audits:?} {} {older:?}",
                record.generation
            ));
        }
        log.push(format!("{}", store.state().unwrap().attention_limits.len()));
        log
    }

    let dir = tempfile::tempdir().unwrap();
    let from_sqlite = scenario(&mut SqliteStore::open(location(dir.path())).unwrap());
    assert_eq!(from_sqlite, scenario(&mut MemoryStore::default()));
    let kept = r#"["body100", "body101"] ["op100", "op101"] 3 Some("{}")"#;
    assert_eq!(from_sqlite, ["4", "0", kept, kept, "2"]);
}

/// 前の版が読む従来の表の行（#272）：同じ鍵の行がもうあれば、上書きせず、確定も失敗させない。
#[test]
fn an_older_version_reply_never_replaces_a_row_with_the_same_key_in_both_stores() {
    use deck_store::{IdempotentResponse, PressureCommit};

    fn scenario(store: &mut dyn DeckStore) {
        let project = ProjectId("p".into());
        let key = IdempotencyKey("k".into());
        for (generation, response) in [(1, "first"), (2, "second")] {
            store
                .commit_pressure(PressureCommit {
                    project: project.clone(),
                    record: PressureRecord {
                        generation,
                        ..Default::default()
                    },
                    legacy: None,
                    idempotency: None,
                    older_version_reply: Some(IdempotentResponse {
                        key: key.clone(),
                        response: response.into(),
                    }),
                    audit: Vec::new(),
                    at: at(1),
                    expect: None,
                })
                .unwrap();
        }
        let record = store.pressure_record(&project).unwrap().unwrap();
        assert_eq!(record.generation, 2, "2回目の確定も成功する");
        assert_eq!(
            store.idempotent_response(&key).unwrap().as_deref(),
            Some("first")
        );
    }

    let dir = tempfile::tempdir().unwrap();
    scenario(&mut SqliteStore::open(location(dir.path())).unwrap());
    scenario(&mut MemoryStore::default());
}
