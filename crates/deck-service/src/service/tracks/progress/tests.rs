use super::*;

fn at(secs: i64) -> Timestamp {
    Timestamp::from_unix_secs(secs).unwrap()
}

fn repo() -> RepoRef {
    RepoRef {
        owner: "o".into(),
        name: "r".into(),
    }
}

fn item(number: u32) -> GitHubItem {
    GitHubItem::new(repo(), IssueNumber(number))
}

fn work_ref(issue: u32) -> WorkRef {
    WorkRef {
        project: ProjectId("p".into()),
        repo: repo(),
        issue: IssueNumber(issue),
    }
}

fn work(issue: u32, pr: Option<(u32, PrState)>) -> WorkSummary {
    WorkSummary {
        outside_author: None,
        triage: None,
        work: work_ref(issue),
        title: format!("#{issue}"),
        column: Column::Todo,
        priority: None,
        tags: vec![],
        pr: pr.map(|(number, state)| PrRef {
            number,
            url: format!("https://github.com/o/r/pull/{number}"),
            state,
            head_sha: None,
            ci: None,
            ci_note: None,
            origin: None,
        }),
        updated_at: None,
    }
}

fn track(id: &str, column: Column, issue: u32) -> Track {
    Track {
        id: TrackId(id.into()),
        project: ProjectId("p".into()),
        title: id.into(),
        column,
        priority: None,
        tags: vec![],
        links: vec![TrackLink {
            item: TrackItem::Issue(item(issue)),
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
        ownership: Ownership::Owned(OwnedProcess { pid: 1 }),
        state: SessionState::Working,
        observed: None,
        freshness: Freshness::Fresh,
        host: HostId("host".into()),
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

fn entry(id: &str, pr: u32, state: MergeQueueState, message: Option<&str>) -> MergeQueueEntry {
    MergeQueueEntry {
        id: MergeQueueEntryId(id.into()),
        project: ProjectId("p".into()),
        pr: item(pr),
        title: "t".into(),
        url: String::new(),
        base: "develop".into(),
        head_sha: "abc".into(),
        state,
        position: 0,
        enqueued_at: at(1),
        updated_at: at(1),
        requested_by: None,
        updating_from: None,
        merge_sha: None,
        message: message.map(str::to_string),
    }
}

fn state(tracks: Vec<Track>, works: Vec<WorkSummary>) -> StoredState {
    StoredState {
        tracks,
        works,
        ..StoredState::default()
    }
}

/// 最初の回を覚えさせてから、`next` の記録で新しく出た節目。
fn fresh(memory: &mut ProgressMemory, next: &StoredState) -> Vec<Milestone> {
    memory.take_new(milestones(next))
}

fn texts(found: &[Milestone]) -> Vec<String> {
    found.iter().filter_map(|m| m.text.clone()).collect()
}

#[test]
fn the_first_run_only_remembers() {
    let mut memory = ProgressMemory::default();
    let now = state(
        vec![track("t", Column::Todo, 1)],
        vec![work(1, Some((10, PrState::Open)))],
    );
    assert!(fresh(&mut memory, &now).is_empty());
    // 同じ記録では、次の回も何も出ない。
    assert!(fresh(&mut memory, &now).is_empty());
}

#[test]
fn a_work_session_starts_the_track() {
    let mut memory = ProgressMemory::default();
    let before = state(vec![track("t", Column::Todo, 1)], vec![work(1, None)]);
    fresh(&mut memory, &before);
    let mut now = before.clone();
    now.sessions = vec![
        session("s", SessionRole::Work),
        session("c", SessionRole::Coordinator),
    ];
    now.bindings = vec![
        WorkBinding {
            target: BindingTarget::Work(work_ref(1)),
            session: SessionId("s".into()),
        },
        // 作業でないセッションの紐づけは節目にしない。
        WorkBinding {
            target: BindingTarget::Track(TrackId("t".into())),
            session: SessionId("c".into()),
        },
    ];
    let found = fresh(&mut memory, &now);
    assert_eq!(texts(&found), ["作業のセッションを始めた"]);
    let refs: Vec<&Milestone> = found.iter().collect();
    assert_eq!(advanced(&now.tracks[0], &refs), Some(Column::InProgress));
}

/// 前の Track が終わって、自動の開始が続きを送った。
fn auto_started(track: &mut Track, session: &str, secs: i64) {
    track.auto_start = Some(AutoStart {
        prompt: None,
        started: Some(AutoStarted {
            at: at(secs),
            session: Some(SessionId(session.into())),
            error: None,
        }),
    });
}

#[test]
fn an_auto_start_into_a_session_it_already_had_moves_the_track_to_in_progress() {
    let mut memory = ProgressMemory::default();
    // 待たされて Todo に戻った Track。作業のセッションはもう持っている。
    let mut before = state(vec![track("t", Column::Todo, 1)], vec![work(1, None)]);
    before.sessions = vec![session("s", SessionRole::Work)];
    before.bindings = vec![WorkBinding {
        target: BindingTarget::Track(TrackId("t".into())),
        session: SessionId("s".into()),
    }];
    before.tracks[0].auto_start = Some(AutoStart {
        prompt: None,
        started: None,
    });
    fresh(&mut memory, &before);
    assert!(fresh(&mut memory, &before).is_empty());

    let mut now = before.clone();
    auto_started(&mut now.tracks[0], "s", 100);
    let found = fresh(&mut memory, &now);
    assert_eq!(texts(&found), ["前の Track が終わったので、作業を続けた"]);
    let refs: Vec<&Milestone> = found.iter().collect();
    assert_eq!(advanced(&now.tracks[0], &refs), Some(Column::InProgress));
    // 次の回には出ない（利用者が手で戻した列は戻さない）。
    assert!(fresh(&mut memory, &now).is_empty());

    // 始められなかったときは節目にしない。
    let mut failed = before.clone();
    failed.tracks[0].auto_start = Some(AutoStart {
        prompt: None,
        started: Some(AutoStarted {
            at: at(200),
            session: None,
            error: Some("送れない".into()),
        }),
    });
    assert!(fresh(&mut memory, &failed).is_empty());
}

#[test]
fn an_auto_start_with_a_new_session_is_one_line() {
    let mut memory = ProgressMemory::default();
    let before = state(vec![track("t", Column::Todo, 1)], vec![work(1, None)]);
    fresh(&mut memory, &before);
    let mut now = before.clone();
    now.sessions = vec![session("s", SessionRole::Work)];
    now.bindings = vec![WorkBinding {
        target: BindingTarget::Track(TrackId("t".into())),
        session: SessionId("s".into()),
    }];
    auto_started(&mut now.tracks[0], "s", 100);
    let found = fresh(&mut memory, &now);
    assert_eq!(texts(&found), ["作業のセッションを始めた"]);
    let refs: Vec<&Milestone> = found.iter().collect();
    assert_eq!(advanced(&now.tracks[0], &refs), Some(Column::InProgress));
}

#[test]
fn a_draft_pr_moves_to_in_progress_and_ready_moves_to_preview() {
    let mut memory = ProgressMemory::default();
    let before = state(vec![track("t", Column::Todo, 1)], vec![work(1, None)]);
    fresh(&mut memory, &before);

    let draft = state(
        vec![track("t", Column::Todo, 1)],
        vec![work(1, Some((10, PrState::Draft)))],
    );
    let found = fresh(&mut memory, &draft);
    assert_eq!(texts(&found), ["PR #10 を Draft で作った"]);
    let refs: Vec<&Milestone> = found.iter().collect();
    assert_eq!(advanced(&draft.tracks[0], &refs), Some(Column::InProgress));

    let ready = state(
        vec![track("t", Column::InProgress, 1)],
        vec![work(1, Some((10, PrState::Open)))],
    );
    let found = fresh(&mut memory, &ready);
    assert_eq!(texts(&found), ["PR #10 を Ready にした"]);
    let refs: Vec<&Milestone> = found.iter().collect();
    assert_eq!(advanced(&ready.tracks[0], &refs), Some(Column::Preview));

    // 利用者が手で作業中に戻したら、次の節目まで戻さない。
    let back = state(
        vec![track("t", Column::InProgress, 1)],
        vec![work(1, Some((10, PrState::Open)))],
    );
    assert!(fresh(&mut memory, &back).is_empty());
}

#[test]
fn a_pr_made_ready_at_once_is_one_line() {
    let mut memory = ProgressMemory::default();
    let before = state(vec![track("t", Column::Todo, 1)], vec![work(1, None)]);
    fresh(&mut memory, &before);
    let now = state(
        vec![track("t", Column::Todo, 1)],
        vec![work(1, Some((10, PrState::Open)))],
    );
    let found = fresh(&mut memory, &now);
    assert_eq!(texts(&found), ["PR #10 を作った"]);
    let refs: Vec<&Milestone> = found.iter().collect();
    assert_eq!(advanced(&now.tracks[0], &refs), Some(Column::Preview));
}

#[test]
fn idea_and_later_columns_do_not_move() {
    let found = [Milestone {
        key: "k".into(),
        track: TrackId("t".into()),
        text: None,
        advance: Some(Column::Preview),
        merged_into: None,
    }];
    let refs: Vec<&Milestone> = found.iter().collect();
    assert_eq!(advanced(&track("t", Column::Idea, 1), &refs), None);
    assert_eq!(advanced(&track("t", Column::Preview, 1), &refs), None);
    assert_eq!(advanced(&track("t", Column::Done, 1), &refs), None);
    let mut archived = track("t", Column::Todo, 1);
    archived.archived_at = Some(at(2));
    assert_eq!(advanced(&archived, &refs), None);
}

#[test]
fn the_merge_queue_and_the_end_of_a_pr_are_written() {
    let mut memory = ProgressMemory::default();
    let before = state(
        vec![track("t", Column::Preview, 1)],
        vec![work(1, Some((10, PrState::Open)))],
    );
    fresh(&mut memory, &before);

    let mut queued = before.clone();
    queued.merge_queue = vec![entry("q1", 10, MergeQueueState::Waiting, None)];
    assert_eq!(
        texts(&fresh(&mut memory, &queued)),
        ["PR #10 がマージキューに入った"]
    );

    let mut failed = before.clone();
    failed.merge_queue = vec![entry(
        "q1",
        10,
        MergeQueueState::Failed,
        Some("CI が落ちた"),
    )];
    assert_eq!(
        texts(&fresh(&mut memory, &failed)),
        ["PR #10 がマージキューから外れた：CI が落ちた"]
    );

    let merged = state(
        vec![track("t", Column::Preview, 1)],
        vec![work(1, Some((10, PrState::Merged)))],
    );
    let found = fresh(&mut memory, &merged);
    assert_eq!(texts(&found), ["PR #10 が merge された"]);
    let refs: Vec<&Milestone> = found.iter().collect();
    assert_eq!(advanced(&merged.tracks[0], &refs), None);
}

#[test]
fn works_of_other_tracks_are_not_mixed_in() {
    let mut memory = ProgressMemory::default();
    let before = state(
        vec![track("t", Column::Todo, 1), track("u", Column::Todo, 2)],
        vec![work(1, None), work(2, None)],
    );
    fresh(&mut memory, &before);
    let now = state(
        vec![track("t", Column::Todo, 1), track("u", Column::Todo, 2)],
        vec![work(1, None), work(2, Some((20, PrState::Draft)))],
    );
    let found = fresh(&mut memory, &now);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].track, TrackId("u".into()));
    // 別の企画の、同じ Issue の作業も混ぜない。
    let mut elsewhere = work(1, Some((30, PrState::Draft)));
    elsewhere.work.project = ProjectId("another".into());
    let mut now = now;
    now.works.push(elsewhere);
    assert_eq!(fresh(&mut memory, &now), vec![]);
}

type Shared = std::sync::Arc<Service>;

/// 企画と、まだスレッドのない Track `t`（Todo）を持つサービス。起動して最初の定期の処理は済ませる。
fn service_with_a_track() -> (Shared, impl Sized, Track) {
    let (service, home) = super::super::super::board_sync::tests::harness().shared();
    let track = Track {
        project: ProjectId("deck".into()),
        ..track("t", Column::Todo, 1)
    };
    record(
        &service,
        DeckEvent::ProjectUpdated(ProjectSummary {
            active: true,
            icon_version: None,
            id: ProjectId("deck".into()),
            name: "企画".into(),
            column: Column::InProgress,
            priority: None,
            tags: vec![],
            kinds: vec![],
            tone: None,
            hue: None,
            repos: vec![],
            updated_at: None,
        }),
    );
    record(&service, DeckEvent::TrackUpdated(track.clone()));
    service.advance_track_progress().unwrap();
    (service, home, track)
}

fn record(service: &Service, event: DeckEvent) {
    let mut inner = lock(&service.inner);
    service.record(&mut inner, at(1), event).unwrap();
}

/// 次の定期の処理で書く節目（自動で作業を始めた）を Track に作る。
fn add_a_milestone(service: &Service, mut track: Track) {
    track.auto_start = Some(AutoStart {
        prompt: None,
        started: Some(AutoStarted {
            at: at(2),
            session: Some(SessionId("s".into())),
            error: None,
        }),
    });
    record(service, DeckEvent::TrackUpdated(track));
}

/// `first` が「スレッドがない」と読んでから作るまでの間に、`second` を必ず差し込んで、両方を終える。
fn overlap(service: &Shared, first: impl FnOnce(), second: impl FnOnce(&Shared) + Send + 'static) {
    let other = service.clone();
    let (joined, join) = std::sync::mpsc::channel();
    service.bot_test_run_at("milestone_thread", move |_| {
        let poster = std::thread::spawn({
            let other = other.clone();
            move || second(&other)
        });
        // `first` が書く間のロックを持っていなければ、`second` は必ず書き終わるので、それを待つ。持って
        // いれば、`second` がそのロックの前まで進む間を置いてから、`first` を先に進める。
        let since = std::time::Instant::now();
        let waits = || other.milestone_posting.try_lock().is_err();
        while !(poster.is_finished() || waits() && since.elapsed().as_millis() > 500) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        joined.send(poster).unwrap();
    });
    first();
    join.try_recv()
        .expect("`first` がスレッドを作る所を通らなかった")
        .join()
        .unwrap();
}

/// スレッドは1本だけで、その題と投稿の本文を返す。
fn the_only_thread(service: &Service) -> (String, Vec<String>) {
    let state = lock(&service.inner).store.state().unwrap();
    let [thread] = state.threads.as_slice() else {
        panic!("スレッドは1本: {:?}", state.threads);
    };
    let page = service.get_thread(&thread.id).unwrap();
    let posts = page.posts.iter().map(|p| p.body.clone()).collect();
    (thread.title.clone(), posts)
}

/// まだスレッドのない Track で、定期の処理の節目と、ほかの道の節目が同時に来ても、スレッドは1本になる（#1210）。
#[test]
fn two_milestones_at_once_make_one_thread() {
    let (service, _home, track) = service_with_a_track();
    add_a_milestone(&service, track.clone());
    overlap(
        &service,
        || service.advance_track_progress().unwrap(),
        move |s| s.post_milestone(&track, "2つ目", "other").unwrap(),
    );
    assert_eq!(
        the_only_thread(&service).1,
        [
            "前の Track が終わったので、作業を続けた\n列を「WIP」に動かした",
            "2つ目"
        ]
    );
}

/// クラウドで動かす Track `t` を持つサービスと、その最初の報告。
fn cloud_service() -> (Shared, impl Sized, Track) {
    let (service, home, track) = service_with_a_track();
    let dir = tempfile::tempdir().unwrap();
    let access = crate::service::cloud::CloudAccess::open(
        dir.path().join("cloud.json"),
        dir.path().join("docs"),
    )
    .unwrap();
    service.enable_cloud(access).unwrap();
    service.cloud_set_track(&track.id, b"").unwrap();
    (service, (home, dir), track)
}

fn report(service: &Shared) {
    let arguments = serde_json::json!({ "track": "t", "text": "最初の報告" });
    service.cloud_call("report_progress", &arguments).unwrap();
}

/// 節目がスレッドを作っている間にクラウドの最初の報告が来ても、スレッドは1本になる（#2405）。
#[test]
fn a_first_cloud_report_during_a_milestone_makes_one_thread() {
    let (service, _home, track) = cloud_service();
    add_a_milestone(&service, track.clone());
    overlap(
        &service,
        || service.advance_track_progress().unwrap(),
        report,
    );
    let (title, posts) = the_only_thread(&service);
    assert!(title.starts_with("クラウドの作業："), "{title}");
    assert_eq!(
        posts,
        [
            "前の Track が終わったので、作業を続けた\n列を「WIP」に動かした",
            "最初の報告"
        ]
    );
    assert!(service.cloud_thread(&track.id).flatten().is_some());
}

/// クラウドの最初の報告がスレッドを作っている間に節目が来ても、スレッドは1本になる（#2405）。
#[test]
fn a_milestone_during_a_first_cloud_report_makes_one_thread() {
    let (service, _home, track) = cloud_service();
    overlap(
        &service,
        || report(&service),
        move |s| s.post_milestone(&track, "節目", "other").unwrap(),
    );
    assert_eq!(the_only_thread(&service).1, ["最初の報告", "節目"]);
}
