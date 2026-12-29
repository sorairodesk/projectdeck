use deck_api::*;

use super::*;

fn repo() -> RepoRef {
    RepoRef {
        owner: "o".into(),
        name: "r".into(),
    }
}

fn work_ref(issue: u32) -> WorkRef {
    WorkRef {
        project: ProjectId("p".into()),
        repo: repo(),
        issue: IssueNumber(issue),
    }
}

/// Issue `issue` の作業。PR は `pr`。
fn work(issue: u32, pr: u32) -> WorkSummary {
    WorkSummary {
        outside_author: None,
        triage: None,
        work: work_ref(issue),
        title: format!("作業{issue}"),
        column: Column::InProgress,
        priority: None,
        tags: vec![],
        pr: Some(PrRef {
            number: pr,
            url: String::new(),
            state: PrState::Open,
            head_sha: None,
            ci: None,
            ci_note: None,
            origin: None,
        }),
        updated_at: None,
    }
}

/// 作業フォルダ `cwd` のセッション。
fn session(id: &str, cwd: &str, owned: bool, role: SessionRole) -> AgentSession {
    AgentSession {
        id: SessionId(id.into()),
        provider: Provider::ClaudeCode,
        role: Some(role),
        ownership: match owned {
            true => Ownership::Owned(OwnedProcess { pid: 1 }),
            false => Ownership::External(ExternalSession {
                source: ExternalSource::Hook,
            }),
        },
        state: SessionState::Done,
        observed: None,
        freshness: Freshness::Fresh,
        host: HostId("host".into()),
        cwd: Some(cwd.into()),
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

fn bind(session: &str, issue: u32) -> WorkBinding {
    WorkBinding {
        target: BindingTarget::Work(work_ref(issue)),
        session: SessionId(session.into()),
    }
}

fn pr(number: u32, branch: &str, from_fork: bool) -> QueuePr {
    QueuePr {
        number,
        title: format!("PR {number}"),
        url: String::new(),
        state: PrState::Open,
        base: "develop".into(),
        head_sha: format!("h{number}"),
        labels: vec![],
        merge_sha: None,
        body: String::new(),
        from_fork,
        head_branch: branch.into(),
        author: "sorairodesk".into(),
        auto_merge: false,
    }
}

/// 作業フォルダ `/ws/<名前>` の push してよいブランチを `feature/<名前>` とみなす。
fn branch_of(session: &AgentSession) -> Option<String> {
    let name = session.cwd.as_deref()?.strip_prefix("/ws/")?;
    Some(format!("feature/{name}"))
}

/// Issue 1 をつないだ、列 `column` の Track。
fn track(column: Column) -> Track {
    let at = Timestamp::from_unix_secs(1_796_117_400).unwrap();
    Track {
        id: TrackId("t".into()),
        project: ProjectId("p".into()),
        title: "Track".into(),
        column,
        priority: None,
        tags: vec![],
        links: vec![TrackLink {
            item: TrackItem::Issue(GitHubItem::new(repo(), IssueNumber(1))),
            origin: LinkOrigin::Auto,
        }],
        created_at: at,
        updated_at: at,
        archived_at: None,
        after: vec![],
        auto_start: None,
        lanes: vec![],
        model: None,
    }
}

/// Issue 1 の作業（PR #10）に、`sessions` を紐づけた状態。Issue 1 は採用した（Todo の）Track にある。
fn state(sessions: Vec<AgentSession>) -> StoredState {
    StoredState {
        works: vec![work(1, 10)],
        bindings: sessions.iter().map(|s| bind(&s.id.0, 1)).collect(),
        sessions,
        tracks: vec![track(Column::Todo)],
        ..StoredState::default()
    }
}

fn check(state: &StoredState, pr: &QueuePr) -> Result<(), String> {
    deck_pr(state, &repo(), pr, &branch_of)
}

#[test]
fn a_pr_from_the_branch_of_a_deck_work_session_passes() {
    let state = state(vec![session("s", "/ws/a", true, SessionRole::Work)]);
    assert_eq!(check(&state, &pr(10, "feature/a", false)), Ok(()));
}

/// 外の人が fork から同じ名前のブランチで出した PR は、ブランチが合っても通さない。
#[test]
fn a_pr_from_a_fork_never_passes() {
    let state = state(vec![session("s", "/ws/a", true, SessionRole::Work)]);
    let error = check(&state, &pr(10, "feature/a", true)).unwrap_err();
    assert!(error.contains("fork"), "{error}");
}

/// 同じリポジトリでも、作業セッションのブランチと違うブランチの PR（手で出した PR など）は通さない。
#[test]
fn a_pr_from_another_branch_does_not_pass() {
    let state = state(vec![session("s", "/ws/a", true, SessionRole::Work)]);
    let error = check(&state, &pr(10, "feature/other", false)).unwrap_err();
    assert!(error.contains("feature/other"), "{error}");
}

/// 作業セッションがつながっていない PR、Deck が持たないセッションや会話のセッションだけがつながった
/// PR、push してよいブランチを読めない（別の端末の）セッションは通さない。
#[test]
fn a_pr_without_a_readable_deck_work_session_does_not_pass() {
    let none = StoredState {
        works: vec![work(1, 10)],
        ..StoredState::default()
    };
    assert!(check(&none, &pr(10, "feature/a", false)).is_err());
    let external = state(vec![session("s", "/ws/a", false, SessionRole::Work)]);
    assert!(check(&external, &pr(10, "feature/a", false)).is_err());
    let chat = state(vec![session("s", "/ws/a", true, SessionRole::Chat)]);
    assert!(check(&chat, &pr(10, "feature/a", false)).is_err());
    let remote = state(vec![session("s", "/remote/a", true, SessionRole::Work)]);
    assert!(check(&remote, &pr(10, "feature/a", false)).is_err());
}

/// 別の作業の PR は、その作業のセッションのブランチでなければ通さない。
#[test]
fn only_the_sessions_of_the_pr_s_own_work_count() {
    let mut state = state(vec![session("s", "/ws/a", true, SessionRole::Work)]);
    state.works.push(work(2, 20));
    assert!(check(&state, &pr(20, "feature/a", false)).is_err());
}

/// Track に紐づいた作業セッションも数える（Issue の作業ではなく Track に紐づけて始めたとき）。
#[test]
fn a_session_bound_to_the_track_counts() {
    let mut state = state(vec![session("s", "/ws/a", true, SessionRole::Work)]);
    state.bindings = vec![WorkBinding {
        target: BindingTarget::Track(TrackId("t".into())),
        session: SessionId("s".into()),
    }];
    state.tracks = vec![track(Column::InProgress)];
    assert_eq!(check(&state, &pr(10, "feature/a", false)), Ok(()));
}

/// 利用者が採用した Track（Todo・作業中・Preview）の PR だけを通す。Idea のまま（採用されていない）、
/// もう Done、しまった Track、Track のない PR は、作業セッションのブランチでも通さない。
#[test]
fn only_a_pr_of_an_adopted_track_passes() {
    let session = || session("s", "/ws/a", true, SessionRole::Work);
    let pr = pr(10, "feature/a", false);
    for column in [Column::Todo, Column::InProgress, Column::Preview] {
        let mut state = state(vec![session()]);
        state.tracks = vec![track(column)];
        assert_eq!(check(&state, &pr), Ok(()), "{column:?}");
    }
    for column in [Column::Idea, Column::Done] {
        let mut state = state(vec![session()]);
        state.tracks = vec![track(column)];
        let error = check(&state, &pr).unwrap_err();
        assert!(error.contains("採用"), "{column:?}: {error}");
    }
    // 断りは bot にも返る。題の中のかっこと改行で、Deck の文に見せかけさせない（#1659）。
    let (title, shown) = crate::service::quoted::TRICKY;
    let mut tricky = state(vec![session()]);
    tricky.tracks = vec![track(Column::Idea)];
    tricky.tracks[0].title = title.into();
    let error = check(&tricky, &pr).unwrap_err();
    assert!(error.contains(&format!("Track「{shown}」が")), "{error}");
    let mut archived = state(vec![session()]);
    archived.tracks[0].archived_at = Some(archived.tracks[0].updated_at);
    let error = check(&archived, &pr).unwrap_err();
    assert!(error.contains("Track につながっていない"), "{error}");
    let mut none = state(vec![session()]);
    none.tracks.clear();
    let error = check(&none, &pr).unwrap_err();
    assert!(error.contains("Track につながっていない"), "{error}");
}

/// PR を手でつないだ Track と、作業の Issue の Track が別なら、どちらも採用済みのときだけ通す。
#[test]
fn every_track_of_the_pr_must_be_adopted() {
    let session = || session("s", "/ws/a", true, SessionRole::Work);
    let pr = pr(10, "feature/a", false);
    let mut other = track(Column::Idea);
    other.id = TrackId("u".into());
    other.title = "PR を手でつないだ".into();
    other.links = vec![TrackLink {
        item: TrackItem::Pr(GitHubItem::new(repo(), IssueNumber(10))),
        origin: LinkOrigin::Manual,
    }];
    let mut state = state(vec![session()]);
    state.tracks.push(other.clone());
    let error = check(&state, &pr).unwrap_err();
    assert!(error.contains("PR を手でつないだ"), "{error}");
    state.tracks[1].column = Column::InProgress;
    assert_eq!(check(&state, &pr), Ok(()));
}

/// リポジトリの名前の大文字小文字が違っても、つないだ PR の Track を見落とさない。
#[test]
fn the_repo_name_is_compared_without_case() {
    let session = || session("s", "/ws/a", true, SessionRole::Work);
    let mut state = state(vec![session()]);
    let mut upper = track(Column::Idea);
    upper.id = TrackId("u".into());
    upper.links = vec![TrackLink {
        item: TrackItem::Pr(GitHubItem::new(
            RepoRef {
                owner: "O".into(),
                name: "R".into(),
            },
            IssueNumber(10),
        )),
        origin: LinkOrigin::Manual,
    }];
    state.tracks.push(upper);
    assert!(check(&state, &pr(10, "feature/a", false)).is_err());
}

/// Track を Todo に上げれば読み始める PR だけに、次の一手を出す。上げるだけでは始まらない PR には出さない（#2209）。
#[test]
fn only_a_pr_that_starts_once_its_track_is_raised_waits_for_it() {
    use super::super::adoption::{all_adopted, starts_once_adopted};
    use super::super::*;

    let config = QueueRepo {
        project: ProjectId("p".into()),
        repo: repo(),
        base: "develop".into(),
        label: "queue".into(),
        dot_enqueue_auto: false,
        auto_enqueue: true,
        agent_review: true,
        review_drafts: true,
        review_parallel: 1,
        catch_up: false,
        dependency_labels: false,
    };
    let gate = |state: &StoredState, _: &RepoRef, pr: &QueuePr| check(state, pr);
    let starts = |state: &StoredState, config: &QueueRepo, pr: &QueuePr| {
        let found = starts_once_adopted(&gate, state, &all_adopted(state), config, pr);
        found.map(|waits| waits.next_step())
    };
    let ours = pr(10, "feature/a", false);
    let draft = QueuePr {
        state: PrState::Draft,
        ..ours.clone()
    };
    let mut idea = state(vec![session("s", "/ws/a", true, SessionRole::Work)]);
    idea.tracks = vec![track(Column::Idea)];
    let raise = Some("Todo に上げると始まる");
    assert_eq!(starts(&idea, &config, &ours), raise);
    assert_eq!(starts(&idea, &config, &draft), raise);
    let unread = QueueRepo {
        review_drafts: false,
        ..config.clone()
    };
    let ready = Some("Todo に上げて、PR を Ready にすると始まる");
    assert_eq!(starts(&idea, &unread, &draft), ready);

    // 自動の流れのない設定、別のブランチ、fork、merge 先の違う PR、止めてある PR。
    let manual = QueueRepo {
        auto_enqueue: false,
        ..config.clone()
    };
    assert_eq!(starts(&idea, &manual, &ours), None);
    let elsewhere = QueuePr {
        base: "main".into(),
        ..ours.clone()
    };
    let stopped = QueuePr {
        labels: vec!["hold".into()],
        ..ours.clone()
    };
    let (branch, fork) = (pr(10, "fix", false), pr(10, "feature/a", true));
    for pr in [branch, fork, elsewhere, stopped] {
        assert_eq!(starts(&idea, &config, &pr), None, "{pr:?}");
    }

    // 採用済み、Done の Track もつながる、Deck の作業がつながっていない。
    let with = |change: &dyn Fn(&mut StoredState)| {
        let mut state = idea.clone();
        change(&mut state);
        starts(&state, &config, &ours)
    };
    assert_eq!(with(&|s| s.tracks = vec![track(Column::Todo)]), None);
    assert_eq!(with(&|s| s.tracks.push(track(Column::Done))), None);
    assert_eq!(with(&|s| s.bindings.clear()), None);

    // キューにあるか、今の head を入れたか差し戻した PR。
    let item = GitHubItem::new(repo(), IssueNumber(10));
    let at = Timestamp::from_unix_secs(1_796_117_400).unwrap();
    let entry = |state, head: &str| MergeQueueEntry {
        id: MergeQueueEntryId("e".into()),
        project: ProjectId("p".into()),
        pr: item.clone(),
        title: String::new(),
        url: String::new(),
        base: "develop".into(),
        head_sha: head.into(),
        state,
        position: 1,
        requested_by: None,
        enqueued_at: at,
        updated_at: at,
        updating_from: None,
        merge_sha: None,
        message: None,
    };
    for (state, head, expected) in [
        (MergeQueueState::Waiting, "old", None),
        (MergeQueueState::Failed, "h10", None),
        (MergeQueueState::Failed, "old", raise),
    ] {
        let entry = entry(state, head);
        assert_eq!(with(&|s| s.merge_queue = vec![entry.clone()]), expected);
    }
    for (state, head, expected) in [
        (PrReviewState::Declined, "h10", None),
        (PrReviewState::Held, "h10", None),
        (PrReviewState::Declined, "old", raise),
        (PrReviewState::Closed, "h10", raise),
    ] {
        let review = PrReview {
            id: PrReviewId("r".into()),
            project: ProjectId("p".into()),
            pr: item.clone(),
            title: String::new(),
            url: String::new(),
            base: "develop".into(),
            head_sha: head.into(),
            state,
            review: None,
            judgment: None,
            entry: None,
            message: None,
            text_print: None,
            basis: None,
            started_at: at,
            updated_at: at,
        };
        assert_eq!(with(&|s| s.pr_reviews = vec![review.clone()]), expected);
    }
}
