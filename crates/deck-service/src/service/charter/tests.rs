//! bot の書き込みを聞くか、どの決まりで聞かずに行うかと、越えない線。

use serde_json::json;

use super::*;
use crate::service::cloud::answer_line::{By, refusal};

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
            confidence: None,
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
            cwd: None,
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
        touches_main: None,
        by_policy: None,
        reversal: None,
        display: None,
        suggestion: None,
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

/// 通るのは、見る設定が全部の企画で「自動」のときと、「使っていいよ」の間に作業を始めるときだけ。両方なら設定の方を
/// 根拠にする。採用していない作業を始めるのと、採用を取り消した作業に送るのは、どれでも聞く。
#[test]
fn what_passes_names_the_rule_that_let_it() {
    let one = [ProjectId("p".into())];
    let two = [ProjectId("other".into()), ProjectId("p".into())];
    let projects: [Option<&[ProjectId]>; 4] = [None, Some(&[]), Some(&one), Some(&two)];
    let mut seen = std::collections::BTreeSet::new();
    for place in places() {
        let mut state = state(place);
        let adopted = matches!(
            place,
            Place::In(Column::Todo | Column::InProgress | Column::Preview)
        );
        for (approvals, ideas) in settings() {
            let manual = approvals[0].manual.clone();
            let idea_auto = ideas.first().map(|s| s.mode) == Some(ApprovalMode::Auto);
            state.dot_approvals = approvals;
            state.idea_issue_settings = ideas;
            for write in &writes() {
                // 1番の Issue だけが、比べる Track につながっている。
                let unadopted = matches!(write, DotWrite::StartSession { work, .. }
                    if !(adopted && work.issue == IssueNumber(1)));
                for gate in gates() {
                    for projects in projects {
                        // 企画 `other` は、作業の種類はどれも「自動」で、Issue を作るのは未設定（手動）。
                        let own = projects.is_some_and(|p| p.contains(&one[0]));
                        let other = projects.is_some_and(|p| p.len() == 2);
                        let by_setting = match gate {
                            Gate::Kind(kind) => {
                                projects.is_some() && !(own && manual.contains(&kind))
                            }
                            Gate::IdeaIssue => projects.is_some() && (!own || idea_auto) && !other,
                            Gate::Enqueue { auto } => auto,
                            Gate::Always => false,
                        };
                        let sends = matches!(write, DotWrite::SendMessage { .. });
                        for (go_ahead, withdrawn) in
                            [(false, false), (true, false), (false, true), (true, true)]
                        {
                            let starts = matches!(gate, Gate::Kind(DotWriteKind::StartSession));
                            let passes = by_setting || (go_ahead && starts && projects.is_some());
                            let expected = if unadopted {
                                Verdict::AskToAdopt
                            } else if sends && withdrawn && passes {
                                Verdict::AskToGoOn
                            } else if by_setting && matches!(gate, Gate::Enqueue { .. }) {
                                Verdict::Pass(ActBasis::DotEnqueue)
                            } else if by_setting {
                                Verdict::Pass(ActBasis::ProjectSetting)
                            } else if go_ahead && starts && projects.is_some() {
                                Verdict::Pass(ActBasis::GoAhead)
                            } else {
                                Verdict::Ask
                            };
                            let found =
                                judge(write, gate, projects, &state, || go_ahead, |_| withdrawn);
                            assert_eq!(
                                found, expected,
                                "{write:?} / Track {place:?} / {gate:?} / 企画 {projects:?} / 使っていいよ {go_ahead} / 取り消し {withdrawn} / {:?} / {:?}",
                                state.dot_approvals, state.idea_issue_settings,
                            );
                            seen.insert(format!("{found:?}"));
                        }
                    }
                }
            }
        }
    }
    assert_eq!(seen.len(), 6, "{seen:?}");
}

/// 種類の名前が、保存する形（`op`）とずれない。
#[test]
fn the_kind_is_named_as_it_is_stored() {
    let mut seen = std::collections::BTreeSet::new();
    for write in &writes() {
        let name = serde_json::to_value(super::op(write)).unwrap();
        assert_eq!(name, op(write));
        seen.insert(super::op(write));
    }
    assert!(seen.into_iter().eq(BotOp::ALL));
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

/// 精査を書いてよいのは、頼んだ bot の企画の Issue だけ。企画を持たない bot なら、Deck の Issue のどれでも。
#[test]
fn a_review_stays_within_the_bots_project() {
    let write = DotWrite::ReviewIdea {
        project: ProjectId("p".into()),
        track: TrackId("t".into()),
        issues: vec![issue(9)],
        confidence: None,
        recommend: IdeaRecommendation::Adopt,
        text: "精査".into(),
    };
    let text = serde_json::to_string(&write).unwrap();
    let state = state(Place::In(Column::Idea));
    let found = |dot| limit_of(&ask(Some(text.clone()), dot, None), &state, &dots());
    assert_eq!(found("dot-p"), Some(Limit::OthersIssue));
    assert_eq!(found("dot-all"), None);
}

/// Issue を足す Track が、頼んだあとでなくなっていたら、利用者を待つ。Idea の Track に足すのは待たない。
#[test]
fn an_issue_for_a_track_that_is_gone_waits() {
    let write = |track: &str| DotWrite::CreateIssue {
        project: ProjectId("p".into()),
        repo: Some(repo()),
        title: "題".into(),
        body: "本文".into(),
        idea: None,
        track: Some(TrackId(track.into())),
        adopted_track: false,
    };
    let state = state(Place::Gone);
    let found = |track: &str| {
        let item = ask(
            Some(serde_json::to_string(&write(track)).unwrap()),
            "dot-p",
            None,
        );
        limit_of(&item, &state, &dots())
    };
    assert_eq!(found("t"), Some(Limit::TrackChanged));
    assert_eq!(found("idea"), None);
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
            }
        }
    }
}
