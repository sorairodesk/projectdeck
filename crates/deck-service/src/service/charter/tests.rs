//! 事実を `charter.rs` に寄せても、答えが前と同じこと（設計の9章の6・7）。

use serde_json::json;

use super::*;
use crate::service::cloud::answer_line::{By, refusal};

mod before;

const COLUMNS: [Column; 5] = [
    Column::Idea,
    Column::Todo,
    Column::InProgress,
    Column::Preview,
    Column::Done,
];

fn at(secs: i64) -> Timestamp {
    Timestamp::from_unix_secs(secs).unwrap()
}

fn repo() -> RepoRef {
    RepoRef {
        owner: "o".into(),
        name: "r".into(),
    }
}

fn issue(number: u32) -> GitHubItem {
    GitHubItem::new(repo(), IssueNumber(number))
}

fn work(project: &str, number: u32) -> WorkRef {
    WorkRef {
        project: ProjectId(project.into()),
        repo: repo(),
        issue: IssueNumber(number),
    }
}

/// 知っている Issue。3番だけ外の人が立てた。
fn summary(project: &str, number: u32) -> WorkSummary {
    WorkSummary {
        work: work(project, number),
        title: format!("#{number}"),
        column: Column::Idea,
        priority: None,
        tags: vec![],
        pr: None,
        updated_at: None,
        outside_author: (number == 3).then(|| "someone".into()),
        triage: None,
    }
}

fn track(project: &str, id: &str, column: Column, number: u32) -> Track {
    Track {
        id: TrackId(id.into()),
        project: ProjectId(project.into()),
        title: id.into(),
        column,
        priority: None,
        tags: vec![],
        links: vec![TrackLink {
            item: TrackItem::Issue(issue(number)),
            origin: LinkOrigin::Auto,
        }],
        created_at: at(1),
        updated_at: at(1),
        archived_at: None,
        after: vec![],
        auto_start: None,
        lanes: vec![],
        model: None,
    }
}

fn session(id: &str, role: SessionRole) -> AgentSession {
    AgentSession {
        id: SessionId(id.into()),
        provider: Provider::ClaudeCode,
        role: Some(role),
        ownership: Ownership::Owned(OwnedProcess { pid: 0 }),
        state: SessionState::Idle,
        observed: None,
        freshness: Freshness::Stale,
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

/// 比べる Track `t`（#1 をつないでいる）の様子。
#[derive(Debug, Clone, Copy)]
enum Place {
    In(Column),
    /// しまった印の付いたまま一覧にある（ふつうは出ない）。
    Archived,
    Gone,
}

fn places() -> Vec<Place> {
    let mut places: Vec<Place> = COLUMNS.map(Place::In).to_vec();
    places.extend([Place::Archived, Place::Gone]);
    places
}

/// 送り先のセッションの、結び先の組。
fn bindings() -> Vec<(&'static str, SessionRole, Vec<BindingTarget>)> {
    let to_track = |id: &str| BindingTarget::Track(TrackId(id.into()));
    let to_work = |project: &str, number| BindingTarget::Work(work(project, number));
    let to_project = |id: &str| BindingTarget::Project(ProjectId(id.into()));
    let work = SessionRole::Work;
    vec![
        ("track", work, vec![to_track("t")]),
        ("work", work, vec![to_work("p", 1)]),
        ("both", work, vec![to_work("p", 1), to_track("t")]),
        ("two", work, vec![to_track("t"), to_track("idea")]),
        ("project", work, vec![to_project("p")]),
        ("mixed", work, vec![to_track("t"), to_project("p")]),
        ("other", work, vec![to_track("t"), to_project("other")]),
        ("elsewhere", work, vec![to_work("other", 9)]),
        ("far", work, vec![to_track("far")]),
        ("lost", work, vec![to_track("t"), to_track("しまった")]),
        ("unbound", work, vec![]),
        ("chat", SessionRole::Chat, vec![to_track("t")]),
    ]
}

fn state(place: Place) -> StoredState {
    let mut tracks = vec![
        track("p", "idea", Column::Idea, 2),
        track("other", "far", Column::Todo, 9),
    ];
    match place {
        Place::In(column) => tracks.push(track("p", "t", column, 1)),
        Place::Archived => {
            let mut archived = track("p", "t", Column::Todo, 1);
            archived.archived_at = Some(at(1));
            tracks.push(archived);
        }
        Place::Gone => {}
    }
    let sessions = bindings();
    StoredState {
        tracks,
        works: vec![
            summary("p", 1),
            summary("p", 2),
            summary("p", 3),
            summary("p", 4),
            summary("other", 9),
        ],
        sessions: sessions
            .iter()
            .map(|(id, role, _)| session(id, *role))
            .collect(),
        bindings: sessions
            .into_iter()
            .flat_map(|(id, _, targets)| {
                targets.into_iter().map(|target| WorkBinding {
                    target,
                    session: SessionId(id.into()),
                })
            })
            .collect(),
        ..StoredState::default()
    }
}

/// 書き込みの7種と、Deck の不具合の報告。中身で答えが変わるものは、変わる分だけ並べる。
fn writes() -> Vec<DotWrite> {
    let project = || ProjectId("p".into());
    let t = || TrackId("t".into());
    let mut writes = Vec::new();
    for column in COLUMNS {
        writes.push(DotWrite::CreateTrack {
            project: project(),
            title: "題".into(),
            column,
            priority: None,
            tags: vec![],
            links: vec![],
            lanes: vec![],
            model: None,
        });
        for to in COLUMNS {
            writes.push(DotWrite::MoveTrack {
                project: project(),
                track: t(),
                title: "題".into(),
                from: column,
                to,
                reason: None,
            });
        }
    }
    // 1番は `t` の、2番は Idea の Track の、4番は Track のない Issue。99番は Deck が知らない。
    for started in [work("p", 1), work("p", 2), work("p", 4), work("p", 99)] {
        writes.push(DotWrite::StartSession {
            track: t(),
            work: started,
            prompt: "やる".into(),
            model: None,
            effort: None,
            lanes: None,
            host: None,
        });
    }
    let sessions = bindings().into_iter().map(|(id, _, _)| id);
    for session in sessions.chain(["知らない"]) {
        writes.push(DotWrite::SendMessage {
            session: SessionId(session.into()),
            text: "続けて".into(),
        });
    }
    for (track, adopted_track) in [(None, false), (Some(t()), false), (Some(t()), true)] {
        writes.push(DotWrite::CreateIssue {
            project: project(),
            repo: Some(repo()),
            title: "題".into(),
            body: "本文".into(),
            idea: None,
            track,
            adopted_track,
        });
    }
    for issues in [
        vec![],
        vec![issue(1)],
        vec![issue(1), issue(2)],
        vec![issue(1), issue(3)],
        vec![issue(9)],
        vec![issue(99)],
    ] {
        writes.push(DotWrite::ReviewIdea {
            project: project(),
            track: t(),
            issues,
            recommend: IdeaRecommendation::Adopt,
            text: "精査".into(),
        });
    }
    writes.push(DotWrite::EnqueuePr {
        project: project(),
        pr: issue(5),
        requested_by: CoordinatorId("dot-p".into()),
    });
    writes.push(DotWrite::ReportDeckIssue {
        project: project(),
        repo: repo(),
        title: "題".into(),
        body: "本文".into(),
    });
    writes
}

/// 企画の承認の設定の、すべての組（種類ごとの手動・自動 × Idea から Issue を作るとき）。
fn settings() -> Vec<(Vec<DotApproval>, Vec<IdeaIssueSetting>)> {
    let mut settings = Vec::new();
    for bits in 0..1 << DotWriteKind::ALL.len() {
        let manual = DotWriteKind::ALL
            .into_iter()
            .enumerate()
            .filter(|(n, _)| bits & (1 << n) != 0)
            .map(|(_, kind)| kind)
            .collect();
        for mode in [None, Some(ApprovalMode::Auto), Some(ApprovalMode::Manual)] {
            let project = ProjectId("p".into());
            settings.push((
                vec![DotApproval {
                    project: project.clone(),
                    manual: Vec::clone(&manual),
                }],
                mode.map(|mode| IdeaIssueSetting { project, mode })
                    .into_iter()
                    .collect(),
            ));
        }
    }
    settings
}

fn gates() -> Vec<Gate> {
    let mut gates: Vec<Gate> = DotWriteKind::ALL.into_iter().map(Gate::Kind).collect();
    gates.extend([
        Gate::IdeaIssue,
        Gate::Enqueue { auto: true },
        Gate::Enqueue { auto: false },
        Gate::Always,
    ]);
    gates
}

fn ask(preview: Option<String>, dot: &str, risk: Option<RiskTier>) -> AttentionItem {
    AttentionItem {
        id: AttentionId("dot-write:1-0".into()),
        kind: AttentionKind::Permission,
        status: AttentionStatus::Open,
        ask: "bot が書こうとしています".into(),
        options: vec![],
        multi_select: false,
        recommended: None,
        work: None,
        session: Some(SessionId(format!("session-{dot}"))),
        permission: preview.map(|input_preview| PermissionRequest {
            request_id: dot.into(),
            tool_name: "x".into(),
            tool_use_id: None,
            block_id: None,
            input_preview,
            truncation: None,
            blocked_path: None,
            approval: None,
        }),
        answer: None,
        created_at: at(1),
        resolved_at: None,
        deadline: None,
        on_timeout: TimeoutDefault::Hold,
        premise: None,
        replaces: None,
        resolution: None,
        risk,
        high_impact: None,
        by_policy: None,
        reversal: None,
        display: None,
    }
}

/// 企画 `p` の bot と、企画を持たない全体の bot。
fn dots() -> Vec<CoordinatorRecord> {
    [("dot-p", Some("p")), ("dot-all", None)]
        .map(|(id, project)| CoordinatorRecord {
            id: CoordinatorId(id.into()),
            project: project.map(|p| ProjectId(p.into())),
            created_at: at(1),
            generation: 0,
            session: Some(SessionId(format!("session-{id}"))),
            generation_started_at: None,
            used: false,
            context_tokens: None,
            last_handoff_at: None,
            last_handoff_file: None,
            last_error: None,
        })
        .to_vec()
}

/// 操作の名前（`op`）。どの操作でも両方の答えが出る組を試したかを確かめる。
fn op(write: &DotWrite) -> String {
    serde_json::to_value(write).unwrap()["op"]
        .as_str()
        .unwrap()
        .into()
}

fn risks() -> [Option<RiskTier>; 4] {
    [
        None,
        Some(RiskTier::Read),
        Some(RiskTier::ReversibleWrite),
        Some(RiskTier::Irreversible),
    ]
}

/// bot が頼んだとき：操作 × Track の列 × 見る設定（`dot_enqueue` を含む）× 企画の設定 × 使っていいよ。
#[test]
fn what_the_bot_asks_is_judged_as_before() {
    let one = [ProjectId("p".into())];
    let two = [ProjectId("other".into()), ProjectId("p".into())];
    let projects: [Option<&[ProjectId]>; 4] = [None, Some(&[]), Some(&one), Some(&two)];
    let mut seen = std::collections::BTreeSet::new();
    for place in places() {
        let mut state = state(place);
        for (approvals, ideas) in settings() {
            state.dot_approvals = approvals;
            state.idea_issue_settings = ideas;
            for write in &writes() {
                for gate in gates() {
                    for projects in projects {
                        for go_ahead in [false, true] {
                            let old = before::judge(write, gate, projects, &state, go_ahead);
                            let new = judge(write, gate, projects, &state, || go_ahead);
                            assert_eq!(
                                new, old,
                                "{write:?} / Track {place:?} / {gate:?} / 企画 {projects:?} / 使っていいよ {go_ahead} / {:?} / {:?}",
                                state.dot_approvals, state.idea_issue_settings,
                            );
                            seen.insert((op(write), format!("{old:?}")));
                        }
                    }
                }
            }
        }
    }
    for write in &writes() {
        for verdict in ["Pass", "Ask"] {
            let seen = seen.contains(&(op(write), verdict.into()));
            assert!(seen, "{} が {verdict} になる組を試していない", op(write));
        }
    }
    assert!(seen.contains(&("start_session".into(), "AskToAdopt".into())));
}

/// 夜の答えと、窓口からの答え：操作 × Track の列 × 頼んだ bot × 段階。断るわけの文も同じ。
#[test]
fn what_may_be_answered_for_the_user_is_the_same_as_before() {
    let night = By::Overnight { ends: at(30_000) };
    let mut seen = std::collections::BTreeSet::new();
    for place in places() {
        let state = state(place);
        for write in &writes() {
            assert_eq!(risk(write), before::risk(write), "{write:?}");
            let preview = serde_json::to_string(write).unwrap();
            for dot in ["dot-p", "dot-all", "知らない"] {
                for risk in risks() {
                    let item = ask(Some(preview.clone()), dot, risk);
                    for by in [By::Gateway, night] {
                        let old = before::refusal(&item, &state, &dots(), by);
                        let new = refusal(&item, &state, &dots(), by, at(1000));
                        assert_eq!(
                            new, old,
                            "{write:?} / Track {place:?} / {dot} / {risk:?} / {by:?}"
                        );
                        seen.insert((op(write), old.is_none()));
                    }
                }
            }
        }
    }
    for write in &writes() {
        assert!(seen.contains(&(op(write), false)), "{}", op(write));
        // キューに入れるのと Deck の不具合の報告は、いつも利用者を待つ。
        let always_waits = matches!(
            write,
            DotWrite::EnqueuePr { .. } | DotWrite::ReportDeckIssue { .. }
        );
        assert_eq!(
            seen.contains(&(op(write), true)),
            !always_waits,
            "{}",
            op(write)
        );
    }
}

/// 判断待ちに添える段階が、企画の設定で見せる段階（deck-api）とずれない。
#[test]
fn the_risk_matches_the_one_shown_in_the_settings() {
    for write in &writes() {
        let shown = match op(write).as_str() {
            "create_track" => DotWriteKind::CreateTrack.risk(),
            "move_track" => DotWriteKind::MoveTrack.risk(),
            "start_session" => DotWriteKind::StartSession.risk(),
            "send_message" => DotWriteKind::SendMessage.risk(),
            _ => RiskTier::Irreversible,
        };
        assert_eq!(risk(write), shown, "{}", op(write));
    }
}

/// 承認待ちを頼んだ bot は、頼んだ ID で見つからなければ、付いたセッションで見つける。
#[test]
fn the_project_is_found_by_the_request_or_the_session() {
    let state = state(Place::In(Column::Todo));
    let send = DotWrite::SendMessage {
        session: SessionId("track".into()),
        text: "続けて".into(),
    };
    let mut item = ask(Some(serde_json::to_string(&send).unwrap()), "dot-p", None);
    assert_eq!(limit_of(&item, &state, &dots()), None);
    item.permission.as_mut().unwrap().request_id = "古い ID".into();
    assert_eq!(
        limit_of(&item, &state, &dots()),
        None,
        "セッションで見つける"
    );
    item.session = None;
    let unknown = limit_of(&item, &state, &dots());
    assert_eq!(unknown, Some(Limit::NotOwnWork), "企画が分からない");
}

/// 知らない種類、中身を読めないものは、聞く側になる。
#[test]
fn what_cannot_be_read_waits_for_the_user() {
    let state = state(Place::In(Column::Todo));
    let unreadable = [
        None,
        Some(String::new()),
        Some("{".into()),
        Some(json!({"op": "まだ知らない種類"}).to_string()),
        Some(json!({"op": "send_message", "session": "track"}).to_string()),
        Some(json!({"session": "track", "text": "続けて"}).to_string()),
        Some(
            json!({"op": "move_track", "project": "p", "track": "t", "title": "t",
                "from": "todo", "to": "まだ知らない列"})
            .to_string(),
        ),
    ];
    for preview in unreadable {
        for risk in risks() {
            let item = ask(preview.clone(), "dot-p", risk);
            assert_eq!(
                limit_of(&item, &state, &dots()),
                Some(Limit::Unreadable),
                "{preview:?}"
            );
            for by in [By::Gateway, By::Overnight { ends: at(30_000) }] {
                let new = refusal(&item, &state, &dots(), by, at(1000));
                assert!(new.is_some(), "{preview:?} / {risk:?} / {by:?}");
                assert_eq!(new, before::refusal(&item, &state, &dots(), by));
            }
        }
    }
}
