//! 途中で落ちたとき・断られたとき・ファイルを写したときの続き方。動く流れは `tests/api/schedules.rs`。

use super::super::board_sync::tests::harness as deck;
use super::*;

const P: &str = "p";

/// 企画 `p` のある Deck。
struct Deck {
    service: Arc<Service>,
    _home: tempfile::TempDir,
}

fn harness() -> Deck {
    let deck = without_token();
    let token = crate::ApiToken::new(&"0123456789abcdef".repeat(4)).unwrap();
    deck.service.enable_api_token(token).unwrap();
    deck
}

fn without_token() -> Deck {
    let (service, _home) = deck().shared();
    let project: ProjectSummary = serde_json::from_value(serde_json::json!({
        "id": P, "name": "企画", "column": "in_progress", "active": true,
        "repos": [{"owner": "o", "name": "r"}],
    }))
    .unwrap();
    let now = service.clock.now();
    let mut inner = lock(&service.inner);
    service
        .record(&mut inner, now, DeckEvent::ProjectUpdated(project))
        .unwrap();
    drop(inner);
    Deck { service, _home }
}

fn add(service: &Service, name: &str) -> String {
    service
        .set_schedule(SetScheduleRequest {
            project: ProjectId(P.into()),
            id: None,
            generation: None,
            name: name.into(),
            enabled: true,
            trigger: ScheduleTrigger::Daily {
                time: "09:00".into(),
            },
            title: "見る".into(),
            body: "頼みの文".into(),
            repo: None,
            check: None,
            wake_bot: false,
        })
        .unwrap();
    let saved = service.schedules.saved();
    let entry = saved.entries().find(|entry| entry.name == name).unwrap();
    entry.id.clone()
}

/// 回の途中で落ちて、起動し直したときの形にする。
fn put(service: &Service, id: &str, current: Option<Current>) {
    let change = |saved: &mut Saved| {
        saved.entry_mut(id).unwrap().current = current;
        Ok(())
    };
    service.schedules.update(change).unwrap();
}

fn half_done(stage: Stage, track: Option<TrackId>) -> Current {
    Current {
        run: "sr1".into(),
        stage,
        slot: LocalMinute::parse("2026-12-24T09:00"),
        merged: 1,
        check_secs: None,
        title: "見る（12/24）".into(),
        tag: "定期：見回り".into(),
        post: "頼みの文".into(),
        track,
        events: Vec::new(),
        wake: None,
    }
}

fn entry(service: &Service, id: &str) -> Entry {
    service.schedules.saved().entry(id).unwrap().clone()
}

fn counts(service: &Service) -> (usize, usize) {
    let state = lock(&service.inner).store.state().unwrap();
    (state.tracks.len(), state.threads.len())
}

#[test]
fn a_crash_at_any_stage_makes_neither_two_tracks_nor_two_posts() {
    let h = harness();
    let service = &h.service;
    let id = add(service, "見回り");
    // Track を作る前に落ちた。
    put(service, &id, Some(half_done(Stage::Making, None)));
    service.advance_schedule(&id);
    let done = entry(service, &id);
    assert_eq!((counts(service), done.current), ((1, 1), None));
    let track = done.last_track.unwrap();
    // Track を作ったが、段を進める前に落ちた。投稿もしたが、段を進める前に落ちた。
    for (stage, made) in [(Stage::Making, None), (Stage::Posting, Some(track.clone()))] {
        put(service, &id, Some(half_done(stage, made)));
        service.advance_schedule(&id);
        let done = entry(service, &id);
        assert_eq!(counts(service), (1, 1), "{stage:?}");
        assert_eq!(done.last_track.as_ref(), Some(&track));
        assert_eq!(done.runs.last().unwrap().outcome, ScheduleOutcome::Made);
    }
}

/// `first` が「スレッドがない」と読んでから作るまでの間に、`second` を必ず差し込んで、両方を終える。
fn overlap(
    service: &Arc<Service>,
    first: impl FnOnce(),
    second: impl FnOnce(&Arc<Service>) + Send + 'static,
) {
    let other = service.clone();
    let (joined, join) = std::sync::mpsc::channel();
    service.bot_test_run_at("milestone_thread", move |_| {
        let poster = std::thread::spawn({
            let other = other.clone();
            move || second(&other)
        });
        // `first` が書く間のロックを持っていなければ、`second` は必ず書き終わるので、それを待つ。持って
        // いれば、`second` がそのロックの前まで進む間を置いてから、`first` を先に進める。
        let since = Instant::now();
        let waits = || other.milestone_posting.try_lock().is_err();
        while !(poster.is_finished() || waits() && since.elapsed().as_millis() > 500) {
            std::thread::sleep(Duration::from_millis(5));
        }
        joined.send(poster).unwrap();
    });
    first();
    join.try_recv()
        .expect("`first` がスレッドを作る所を通らなかった")
        .join()
        .unwrap();
}

/// 予定が Track を作り、まだ投稿していないところ。
fn about_to_post() -> (Deck, String, Track) {
    let h = harness();
    let id = add(&h.service, "見回り");
    let track = h
        .service
        .create_track(CreateTrackRequest {
            project: ProjectId(P.into()),
            title: "見る（12/24）".into(),
            column: Column::Idea,
            priority: None,
            tags: Vec::new(),
            links: Vec::new(),
            model: None,
            idempotency_key: IdempotencyKey("made".into()),
        })
        .unwrap();
    put(
        &h.service,
        &id,
        Some(half_done(Stage::Posting, Some(track.id.clone()))),
    );
    (h, id, track)
}

/// スレッドは1本だけで、その投稿の本文を返す。
fn the_only_thread(service: &Service) -> Vec<String> {
    let state = lock(&service.inner).store.state().unwrap();
    let [thread] = state.threads.as_slice() else {
        panic!("スレッドは1本: {:?}", state.threads);
    };
    let page = service.get_thread(&thread.id).unwrap();
    page.posts.iter().map(|p| p.body.clone()).collect()
}

/// 同じ回の投稿をやり直しても、投稿は増えず、失敗も記録しない。
fn post_again(service: &Service, id: &str, track: &Track, posts: &[&str]) {
    put(
        service,
        id,
        Some(half_done(Stage::Posting, Some(track.id.clone()))),
    );
    service.advance_schedule(id);
    let done = entry(service, id);
    assert_eq!(done.current, None);
    let run = done.runs.last().unwrap();
    assert_eq!(
        (run.outcome, run.note.as_deref()),
        (ScheduleOutcome::Made, None)
    );
    assert_eq!(the_only_thread(service), posts);
}

/// 予定の最初の投稿がスレッドを作っている間に節目が来ても、スレッドは1本になる（#2405）。
#[test]
fn a_milestone_during_the_first_post_makes_one_thread() {
    let (h, id, track) = about_to_post();
    let service = &h.service;
    let milestone = track.clone();
    overlap(
        service,
        || service.advance_schedule(&id),
        move |s| s.post_milestone(&milestone, "節目", "other").unwrap(),
    );
    let posts = ["頼みの文", "節目"];
    assert_eq!(the_only_thread(service), posts);
    post_again(service, &id, &track, &posts);
}

/// 節目がスレッドを作っている間に予定の最初の投稿が来ても、スレッドは1本になる（#2405）。
#[test]
fn the_first_post_during_a_milestone_makes_one_thread() {
    let (h, id, track) = about_to_post();
    let service = &h.service;
    let run = id.clone();
    overlap(
        service,
        || service.post_milestone(&track, "節目", "other").unwrap(),
        move |s| s.advance_schedule(&run),
    );
    let posts = ["節目", "頼みの文"];
    assert_eq!(the_only_thread(service), posts);
    post_again(service, &id, &track, &posts);
}

#[test]
fn a_half_done_turn_waits_out_the_night() {
    let h = harness();
    let service = &h.service;
    let id = add(service, "見回り");
    put(service, &id, Some(half_done(Stage::Making, None)));
    let now = service.clock.now().unix_secs();
    let night = |on| SetOvernightRequest {
        on,
        until: on.then(|| Timestamp::from_unix_secs(now + 3600)).flatten(),
    };
    service.set_overnight(night(true)).unwrap();
    service.tick_schedules().unwrap();
    assert_eq!(counts(service), (0, 0));
    assert!(entry(service, &id).current.is_some());
    service.set_overnight(night(false)).unwrap();
    service.tick_schedules().unwrap();
    assert_eq!(counts(service), (1, 1));
}

#[test]
fn a_change_after_the_track_is_made_keeps_both() {
    let h = harness();
    let service = &h.service;
    let id = add(service, "見回り");
    put(service, &id, Some(half_done(Stage::Making, None)));
    let before = entry(service, &id);
    let changed = SetScheduleRequest {
        project: before.project.clone(),
        id: Some(id.clone()),
        generation: Some(before.generation),
        name: "新しい名前".into(),
        enabled: false,
        trigger: before.trigger.clone(),
        title: "新しい題".into(),
        body: String::new(),
        repo: None,
        check: None,
        wake_bot: false,
    };
    service.set_schedule(changed).unwrap();
    service.tick_schedules().unwrap();
    let after = entry(service, &id);
    assert_eq!(
        (after.name.as_str(), after.title.as_str()),
        ("新しい名前", "新しい題")
    );
    assert!(after.last_track.is_some() && after.current.is_none());
    // 作り始めた回は、始めたときの中身のまま。
    let state = lock(&service.inner).store.state().unwrap();
    assert_eq!(state.tracks[0].title, "見る（12/24）");
}

#[test]
fn a_turn_that_cannot_go_on_ends_and_does_not_block_the_others() {
    let h = harness();
    let service = &h.service;
    let (gone, lost, fine) = (
        add(service, "外れた企画"),
        add(service, "書けないスレッド"),
        add(service, "見回り"),
    );
    let change = |saved: &mut Saved| {
        saved.entry_mut(&gone).unwrap().project = ProjectId("gone".into());
        Ok(())
    };
    service.schedules.update(change).unwrap();
    put(service, &gone, Some(half_done(Stage::Making, None)));
    let no_track = Some(TrackId("none".into()));
    let run = |run: &str, half: Current| {
        Some(Current {
            run: run.into(),
            ..half
        })
    };
    put(
        service,
        &lost,
        run("sr2", half_done(Stage::Posting, no_track)),
    );
    put(service, &fine, run("sr3", half_done(Stage::Making, None)));
    service.tick_schedules().unwrap();
    let last = |id: &str| entry(service, id).runs.pop().unwrap();
    assert_eq!(last(&gone).outcome, ScheduleOutcome::Failed);
    assert_eq!(entry(service, &gone).failures, 1);
    assert_eq!(last(&lost).outcome, ScheduleOutcome::Made);
    assert!(last(&lost).note.unwrap().contains("スレッドに書けなかった"));
    assert_eq!(
        (last(&fine).outcome, last(&fine).note),
        (ScheduleOutcome::Made, None)
    );
}

#[test]
fn a_finished_turn_is_not_done_again_after_the_clock_was_wrong() {
    let h = harness();
    let service = &h.service;
    let id = add(service, "見回り");
    let (now, _) = clock::local(service.clock.now());
    let slot = clock::latest(&entry(service, &id).trigger, now).unwrap();
    let far = LocalMinute::parse("2099-01-01T09:00").unwrap();
    let change = |saved: &mut Saved| {
        let entry = saved.entry_mut(&id).unwrap();
        entry.base = far;
        entry.log(ScheduleRun {
            at: service.clock.now(),
            slot: Some(slot.to_string()),
            merged: 1,
            outcome: ScheduleOutcome::Nothing,
            note: None,
            track: None,
            check_secs: None,
            asked_bot: false,
        });
        Ok(())
    };
    service.schedules.update(change).unwrap();
    service.tick_schedules().unwrap();
    assert_eq!(entry(service, &id).base, far, "すぐには直さない");
    // 10分続いたことにする。
    let long_ago = Instant::now().checked_sub(PATIENCE).unwrap();
    lock(&service.schedules.state)
        .skewed
        .0
        .insert(id.clone(), long_ago);
    service.tick_schedules().unwrap();
    assert_eq!(entry(service, &id).base, now);
    // 直したあとに、済んだ回の前まで戻っていても、その回は動かさない。
    let change = |saved: &mut Saved| {
        saved.entry_mut(&id).unwrap().base = LocalMinute::parse("2020-01-01T09:00").unwrap();
        Ok(())
    };
    service.schedules.update(change).unwrap();
    service.tick_schedules().unwrap();
    let after = entry(service, &id);
    assert_eq!(
        (after.base, after.runs.len(), counts(service)),
        (slot, 1, (0, 0))
    );
}

#[test]
fn a_copied_file_waits_until_the_user_accepts_it() {
    let h = harness();
    let service = &h.service;
    let id = add(service, "見回り");
    let elsewhere = [
        Home {
            data_dir: "/elsewhere".into(),
            ..service.schedules.here.clone()
        },
        Home {
            host_id: HostId("other-pc".into()),
            ..service.schedules.here.clone()
        },
    ];
    for home in elsewhere {
        let change = |saved: &mut Saved| {
            saved.home = Some(home);
            saved.entry_mut(&id).unwrap().base = LocalMinute::parse("2020-01-01T09:00").unwrap();
            Ok(())
        };
        service.schedules.update(change).unwrap();
        put(service, &id, Some(half_done(Stage::Making, None)));
        service.tick_schedules().unwrap();
        assert_eq!(counts(service), (0, 0));
        let list = service.schedules(&ProjectId(P.into()), None).unwrap();
        assert!(list.moved && list.schedules[0].waiting.is_some());
        // 認めたあとも、写す前の回は動かさない。
        service.accept_schedules().unwrap();
        service.tick_schedules().unwrap();
        assert_eq!(counts(service), (0, 0));
        assert!(!service.schedules(&ProjectId(P.into()), None).unwrap().moved);
    }
}

#[test]
fn reopening_reads_back_and_a_broken_file_is_left_alone() {
    let h = harness();
    let service = &h.service;
    add(service, "見回り");
    let (path, host) = (&service.schedules.path, HostId("deck-server".into()));
    let again = Schedules::open(path.clone(), service.schedules.here.host_id.clone());
    assert_eq!(again.saved(), service.schedules.saved());
    std::fs::write(path, "{").unwrap();
    let broken = Schedules::open(path.clone(), host);
    let change = |saved: &mut Saved| {
        saved.stopped_projects.push(ProjectId(P.into()));
        Ok(())
    };
    assert_eq!(
        broken.update(change).unwrap_err().kind,
        ApiErrorKind::Conflict
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), "{");
}

#[test]
fn patience_runs_out_only_when_it_lasts() {
    let start = Instant::now();
    let mut patience = Patience::default();
    assert!(!patience.over("a", start));
    assert!(!patience.over("a", start + PATIENCE - Duration::from_secs(1)));
    assert!(!patience.over("b", start + PATIENCE));
    assert!(patience.over("a", start + PATIENCE));
    patience.forget("a");
    assert!(!patience.over("a", start + PATIENCE));
}

/// 何日も前からの回が来ている予定にする。
fn overdue(service: &Service, id: &str, change: impl FnOnce(&mut Entry)) {
    let update = |saved: &mut Saved| {
        let entry = saved.entry_mut(id).unwrap();
        entry.base = LocalMinute::parse("2020-01-01T09:00").unwrap();
        change(entry);
        Ok(())
    };
    service.schedules.update(update).unwrap();
}

#[test]
fn a_schedule_in_the_file_does_not_run_without_a_token() {
    let h = without_token();
    let service = &h.service;
    let id = add(service, "見回り");
    overdue(service, &id, |_| {});
    service.tick_schedules().unwrap();
    assert_eq!(
        (counts(service), entry(service, &id).runs.len()),
        ((0, 0), 0)
    );
    let list = service.schedules(&ProjectId(P.into()), None).unwrap();
    assert!(
        list.schedules[0]
            .waiting
            .as_ref()
            .unwrap()
            .contains("トークン")
    );
}

#[test]
fn a_schedule_whose_repository_is_gone_can_still_be_turned_off() {
    let h = harness();
    let service = &h.service;
    let opened = add(service, "PR");
    overdue(service, &opened, |entry| {
        entry.trigger = ScheduleTrigger::PrOpened
    });
    // 直すことはできなくても、止めることはできる。
    let now = entry(service, &opened);
    let turn = |enabled| SetScheduleRequest {
        project: now.project.clone(),
        id: Some(opened.clone()),
        generation: Some(now.generation),
        name: now.name.clone(),
        enabled,
        trigger: now.trigger.clone(),
        title: now.title.clone(),
        body: now.body.clone(),
        // 企画から外れたリポジトリ。
        repo: Some(RepoRef {
            owner: "o".into(),
            name: "gone".into(),
        }),
        check: None,
        wake_bot: false,
    };
    assert!(service.set_schedule(turn(true)).is_err());
    service.set_schedule(turn(false)).unwrap();
    assert!(!entry(service, &opened).enabled);
}

#[test]
fn stopping_the_project_wins_over_a_turn_that_is_about_to_start() {
    let h = harness();
    let service = &h.service;
    let id = add(service, "見回り");
    overdue(service, &id, |_| {});
    // 10秒の回が一覧の写しを取ったあとに、利用者が止めた。
    let seen = entry(service, &id);
    let state = lock(&service.inner).store.state().unwrap();
    let stop = StopSchedulesRequest {
        project: ProjectId(P.into()),
        stopped: true,
    };
    service.stop_schedules(&stop).unwrap();
    let slot = LocalMinute::parse("2026-11-30T09:00").unwrap();
    service.start_schedule(&seen, slot, &state);
    assert_eq!(counts(service), (0, 0));
}

#[test]
fn accepting_twice_does_not_throw_away_a_turn() {
    let h = harness();
    let service = &h.service;
    let id = add(service, "見回り");
    put(service, &id, Some(half_done(Stage::Making, None)));
    let before = service.schedules.saved();
    service.accept_schedules().unwrap();
    assert_eq!(service.schedules.saved(), before);
}

/// 企画の bot を作る（会話はまだない）。
fn with_bot(service: &Service) {
    let project = ProjectId(P.into());
    let made = service.create_coordinator(CreateCoordinatorRequest { project });
    made.unwrap();
}

/// 順番待ちにある、bot への1通。
fn asked(service: &Service) -> Vec<String> {
    let waiting = lock(&service.inner).store.bot_messages().unwrap();
    waiting.into_iter().map(|bot| bot.message.text).collect()
}

fn wake(message: Option<&str>) -> Option<Wake> {
    Some(Wake {
        text: "下調べの頼み".into(),
        repos: Vec::new(),
        message: message.map(Into::into),
    })
}

/// `stage` で落ちた回を1つ進めて、最後の記録を返す。
fn resumed(service: &Arc<Service>, id: &str, stage: Stage, message: Option<&str>) -> ScheduleRun {
    let track = entry(service, id).last_track;
    let current = Current {
        wake: wake(message),
        ..half_done(stage, track)
    };
    put(service, id, Some(current));
    service.tick_schedules().unwrap();
    let done = entry(service, id);
    assert_eq!(done.current, None);
    done.runs.last().unwrap().clone()
}

#[test]
fn a_crash_never_asks_the_bot_twice() {
    let h = harness();
    let service = &h.service;
    with_bot(service);
    let id = add(service, "見回り");
    // 頼む前に落ちた。Track も投稿も1つのまま、1通だけ頼む。
    assert!(resumed(service, &id, Stage::Making, None).asked_bot);
    let [text] = <[_; 1]>::try_from(asked(service)).unwrap();
    let track = entry(service, &id).last_track.unwrap();
    assert!(
        text.starts_with(SCHEDULE_NOTICE)
            && text.contains(&track.0)
            && text.contains("下調べの頼み"),
        "{text}"
    );
    // 順番待ちに入れたあとに落ちた。頼んであると分かる。
    let kept = lock(&service.inner).store.bot_messages().unwrap();
    let run = resumed(service, &id, Stage::Waking, Some(&kept[0].message.id.0));
    assert_eq!((run.asked_bot, run.note), (true, None));
    // 入れたか、もう渡したかが分からない。送り直さない。
    let run = resumed(service, &id, Stage::Waking, Some("qb-gone"));
    assert!(!run.asked_bot && run.note.unwrap().contains("分からない"));
    assert_eq!((asked(service).len(), counts(service)), (1, (1, 1)));
}

#[test]
fn the_bot_is_not_asked_when_it_is_gone_or_the_schedule_was_stopped() {
    let h = harness();
    let service = &h.service;
    let id = add(service, "見回り");
    let run = resumed(service, &id, Stage::Making, None);
    assert!(!run.asked_bot && run.note.unwrap().contains("bot がいない"));
    with_bot(service);
    let stop = StopSchedulesRequest {
        project: ProjectId(P.into()),
        stopped: true,
    };
    service.stop_schedules(&stop).unwrap();
    let run = resumed(service, &id, Stage::Posting, None);
    assert_eq!(run.outcome, ScheduleOutcome::Made);
    assert!(!run.asked_bot && run.note.unwrap().contains("止めた"));
    assert!(asked(service).is_empty());
}

#[test]
fn only_one_thread_holds_the_mark_until_it_lets_go() {
    let h = harness();
    let schedules = &h.service.schedules;
    let held = Waking::take(schedules, "sr1");
    for _ in 0..2 {
        assert!(Waking::take(schedules, "sr1").is_none());
    }
    drop(held);
    assert!(Waking::take(schedules, "sr1").is_some());
}

#[test]
fn a_late_look_does_not_end_a_turn_that_another_thread_moved() {
    let h = harness();
    let service = &h.service;
    with_bot(service);
    let id = add(service, "見回り");
    let old = Current {
        wake: wake(None),
        ..half_done(Stage::Posting, None)
    };
    let moved = Current {
        wake: wake(Some("qb1")),
        ..half_done(Stage::Waking, None)
    };
    put(service, &id, Some(moved.clone()));
    let stop = StopSchedulesRequest {
        project: ProjectId(P.into()),
        stopped: true,
    };
    service.stop_schedules(&stop).unwrap();
    service.wake_bot(&entry(service, &id), &old, None);
    assert_eq!(entry(service, &id).current, Some(moved));
}

#[test]
fn two_threads_moving_one_turn_ask_the_bot_once() {
    let h = harness();
    let service = &h.service;
    with_bot(service);
    let id = add(service, "見回り");
    for turn in 1..=20 {
        let current = Current {
            run: format!("sr{turn}"),
            wake: wake(None),
            ..half_done(Stage::Making, None)
        };
        put(service, &id, Some(current));
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| service.advance_schedule(&id));
            }
        });
        let run = entry(service, &id).runs.last().unwrap().clone();
        assert!(run.asked_bot, "{run:?}");
        assert_eq!(asked(service).len(), turn);
        assert_eq!(entry(service, &id).runs.len(), turn);
    }
}

#[test]
fn a_stop_after_the_look_still_keeps_the_bot_unasked() {
    let h = harness();
    let service = &h.service;
    with_bot(service);
    let id = add(service, "見回り");
    let current = Current {
        wake: wake(None),
        ..half_done(Stage::Posting, None)
    };
    put(service, &id, Some(current.clone()));
    // 段を進めるスレッドが読んだあとに、止めた。
    let seen = service.schedules.saved();
    let stop = StopSchedulesRequest {
        project: ProjectId(P.into()),
        stopped: true,
    };
    service.stop_schedules(&stop).unwrap();
    service.wake_bot(seen.entry(&id).unwrap(), &current, None);
    let run = entry(service, &id).runs.last().unwrap().clone();
    assert!(!run.asked_bot && run.note.unwrap().contains("止めた"));
    assert!(asked(service).is_empty());
}

#[test]
fn a_turn_that_found_no_room_runs_once_there_is_room() {
    let h = harness();
    let service = &h.service;
    with_bot(service);
    let id = add(service, "見回り");
    overdue(service, &id, |entry| entry.wake_bot = true);
    let measured = |ago: Duration| {
        let at = Instant::now().checked_sub(ago).unwrap();
        let room = (at, Some("枠が足りない".to_owned()));
        lock(&service.schedules.state)
            .room
            .insert(ProjectId(P.into()), room);
        service.tick_schedules().unwrap();
        entry(service, &id).runs
    };
    assert!(measured(Duration::ZERO).is_empty());
    // 測った結果が古くなると、測り直す（今度は足りる）。待った回が1度だけ動く。
    let [run] = <[_; 1]>::try_from(measured(ROOM_KEPT)).unwrap();
    assert!(run.asked_bot);
    service.tick_schedules().unwrap();
    assert_eq!(asked(service).len(), 1);
}

fn repo() -> RepoRef {
    RepoRef {
        owner: "o".into(),
        name: "r".into(),
    }
}

/// 出来事で動く予定を作る。
fn add_event(service: &Service, trigger: ScheduleTrigger, command: Option<&str>) -> String {
    let id = add(service, "出来事");
    let now = entry(service, &id);
    let request = SetScheduleRequest {
        project: now.project.clone(),
        id: Some(id.clone()),
        generation: Some(now.generation),
        name: now.name,
        enabled: true,
        trigger,
        title: now.title,
        body: now.body,
        repo: Some(repo()),
        check: command.map(|command| ScheduleCheck {
            command: command.into(),
            timeout_secs: 30,
        }),
        wake_bot: false,
    };
    service.set_schedule(request).unwrap();
    id
}

/// Issue `issue` の PR を、`state` にする。
fn pr(service: &Service, issue: u32, number: u32, state: &str, fork: bool) {
    let work: WorkSummary = serde_json::from_value(serde_json::json!({
        "work": {"project": P, "repo": {"owner": "o", "name": "r"}, "issue": issue},
        "title": "作業", "column": "in_progress",
        "pr": {
            "number": number, "url": "https://example.com", "state": state,
            "origin": {"author": "a", "head_branch": "b", "cross_repository": fork},
        },
    }))
    .unwrap();
    let now = service.clock.now();
    let mut inner = lock(&service.inner);
    let event = DeckEvent::WorkUpdated(work);
    service.record(&mut inner, now, event).unwrap();
}

/// PR のない Issue を置く（リポジトリの作業を読んだことになる）。
fn issue(service: &Service, number: u32) {
    let work: WorkSummary = serde_json::from_value(serde_json::json!({
        "work": {"project": P, "repo": {"owner": "o", "name": "r"}, "issue": number},
        "title": "作業", "column": "idea",
    }))
    .unwrap();
    let now = service.clock.now();
    let mut inner = lock(&service.inner);
    let event = DeckEvent::WorkUpdated(work);
    service.record(&mut inner, now, event).unwrap();
}

/// 予定を進めて、確かめのコマンドが終わるまで待つ。
fn tick(service: &Arc<Service>, id: &str) -> Entry {
    service.tick_schedules().unwrap();
    for _ in 0..500 {
        let now = entry(service, id);
        if now.current.is_none() {
            return now;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("確かめが終わらない");
}

/// できた Track の最初の投稿。
fn posts(service: &Service) -> Vec<String> {
    let store = &lock(&service.inner).store;
    let state = store.state().unwrap();
    let first = |track: &Track| {
        let channel = ChannelRef::Track(track.id.clone());
        let mut threads = state.threads.iter();
        let thread = threads.find(|thread| thread.anchor.channel == channel);
        let page = store.thread(&thread.unwrap().id).unwrap();
        page.posts[0].body.clone()
    };
    state.tracks.iter().map(first).collect()
}

fn finish_tracks(service: &Service) {
    let now = service.clock.now();
    let mut inner = lock(&service.inner);
    for mut track in inner.store.state().unwrap().tracks {
        track.column = Column::Done;
        let event = DeckEvent::TrackUpdated(track);
        service.record(&mut inner, now, event).unwrap();
    }
}

#[test]
fn a_pr_that_opens_makes_one_track_and_the_ones_already_open_do_not() {
    let h = harness();
    let service = &h.service;
    pr(service, 1, 11, "open", false);
    let id = add_event(service, ScheduleTrigger::PrOpened, None);
    assert!(tick(service, &id).runs.is_empty());
    // fork から出た PR では、外の人が動かせてしまうので起きない。
    pr(service, 2, 12, "open", true);
    assert!(tick(service, &id).runs.is_empty());
    pr(service, 3, 13, "draft", false);
    let made = tick(service, &id);
    assert_eq!((made.runs.len(), counts(service)), (1, (1, 1)));
    let [post] = <[_; 1]>::try_from(posts(service)).unwrap();
    assert!(post.contains("https://github.com/o/r/pull/13"), "{post}");
    assert!(!post.contains("/pull/11") && !post.contains("/pull/12"));
    // 同じ PR が閉じてまた開いても、前の PR がまた見えても、起きない。
    finish_tracks(service);
    for (number, state) in [(13, "closed"), (13, "open"), (11, "open")] {
        pr(service, 3, number, state, false);
        assert_eq!(tick(service, &id).runs.len(), 1);
    }
}

#[test]
fn prs_wait_for_the_last_track_and_become_one() {
    let h = harness();
    let service = &h.service;
    issue(service, 1);
    let id = add_event(service, ScheduleTrigger::PrOpened, None);
    tick(service, &id);
    pr(service, 1, 11, "open", false);
    tick(service, &id);
    for number in 12..=15 {
        pr(service, number, number, "open", false);
        tick(service, &id);
    }
    // 待つ間に閉じた PR は載せない。
    pr(service, 13, 13, "merged", false);
    assert_eq!(tick(service, &id).runs.len(), 1);
    let list = service.schedules(&ProjectId(P.into()), None).unwrap();
    let waiting = list.schedules[0].waiting.clone().unwrap();
    assert!(waiting.contains("ためた出来事 3 件"), "{waiting}");
    finish_tracks(service);
    let run = tick(service, &id).runs.pop().unwrap();
    assert_eq!((run.outcome, run.merged), (ScheduleOutcome::Made, 3));
    let post = posts(service).pop().unwrap();
    for (number, shown) in [(11, false), (12, true), (13, false), (14, true), (15, true)] {
        assert_eq!(
            post.contains(&format!("/pull/{number}")),
            shown,
            "{number}: {post}"
        );
    }
}

#[test]
fn prs_opened_while_it_was_off_do_not_start_it_but_the_night_only_delays_them() {
    let h = harness();
    let service = &h.service;
    issue(service, 1);
    let id = add_event(service, ScheduleTrigger::PrOpened, None);
    tick(service, &id);
    let stop = |stopped| StopSchedulesRequest {
        project: ProjectId(P.into()),
        stopped,
    };
    service.stop_schedules(&stop(true)).unwrap();
    tick(service, &id);
    pr(service, 1, 11, "open", false);
    tick(service, &id);
    service.stop_schedules(&stop(false)).unwrap();
    assert!(tick(service, &id).runs.is_empty());

    let now = service.clock.now().unix_secs();
    let night = |on| SetOvernightRequest {
        on,
        until: on.then(|| Timestamp::from_unix_secs(now + 3600)).flatten(),
    };
    service.set_overnight(night(true)).unwrap();
    pr(service, 2, 12, "open", false);
    assert!(tick(service, &id).runs.is_empty());
    service.set_overnight(night(false)).unwrap();
    assert_eq!(tick(service, &id).runs.len(), 1);
    assert!(posts(service)[0].contains("/pull/12"));
}

#[test]
fn a_check_that_found_nothing_ends_the_event_and_a_failed_one_keeps_it() {
    let h = harness();
    let service = &h.service;
    let say = h._home.path().join("say");
    let command = format!("sh '{}'", say.display());
    issue(service, 1);
    let id = add_event(service, ScheduleTrigger::PrOpened, Some(&command));
    tick(service, &id);
    let last = |now: &Entry| now.runs.last().unwrap().outcome;

    std::fs::write(&say, "exit 0").unwrap();
    pr(service, 1, 11, "open", false);
    let now = tick(service, &id);
    assert_eq!((now.runs.len(), last(&now)), (1, ScheduleOutcome::Nothing));
    assert_eq!(tick(service, &id).runs.len(), 1);

    std::fs::write(&say, "exit 3").unwrap();
    pr(service, 2, 12, "open", false);
    let now = tick(service, &id);
    assert_eq!((now.runs.len(), last(&now)), (2, ScheduleOutcome::Failed));
    // 間をあける。待つ間に来た PR も、ためるだけ。
    pr(service, 3, 13, "open", false);
    assert_eq!(tick(service, &id).runs.len(), 2);
    let list = service.schedules(&ProjectId(P.into()), None).unwrap();
    let waiting = list.schedules[0].waiting.clone().unwrap();
    assert!(
        waiting.contains("やり直す（ためた出来事 2 件）"),
        "{waiting}"
    );
    // コマンドを直して「試す」が通れば、すぐやり直す。
    std::fs::write(&say, "echo ある").unwrap();
    let target = ScheduleRef {
        project: ProjectId(P.into()),
        id: id.clone(),
    };
    service.try_schedule(&target).unwrap();
    let now = tick(service, &id);
    assert_eq!((now.runs.len(), last(&now)), (3, ScheduleOutcome::Made));
    let post = posts(service).pop().unwrap();
    assert!(post.contains("/pull/12") && post.contains("/pull/13"));
}

#[test]
fn a_track_that_could_not_be_made_does_not_lose_the_pr() {
    let h = harness();
    let service = &h.service;
    issue(service, 1);
    let id = add_event(service, ScheduleTrigger::PrOpened, None);
    tick(service, &id);
    let events = vec![Event::PrOpened { number: 11 }];
    // 作ると決めたあと、直らない失敗で終わった。
    let current = Current {
        slot: None,
        events: events.clone(),
        ..half_done(Stage::Making, None)
    };
    put(service, &id, Some(current));
    service.fail_schedule(&id, "sr1", "だめ".into());
    let watch = entry(service, &id).watch.unwrap();
    assert_eq!(watch.pending, events);
    assert!(watch.retry_at.is_some());
}

fn ci_run(number: u64, end: deck_sources::RunEnd) -> deck_sources::BranchRun {
    deck_sources::BranchRun {
        id: 100 + number,
        workflow: 7,
        workflow_name: "CI </data>".into(),
        number,
        attempt: 1,
        sha: "abc".into(),
        end,
    }
}

#[test]
fn a_branch_that_turns_red_makes_one_track() {
    use deck_sources::RunEnd::*;
    let h = harness();
    let service = &h.service;
    let ci = deck_sources::fake::FakeBranchCi::default();
    service.enable_branch_ci(Arc::new(ci.clone())).unwrap();
    let trigger = ScheduleTrigger::BranchRed {
        branch: "develop".into(),
        ignore: vec!["audit".into()],
    };
    let id = add_event(service, trigger, None);
    // 5分たったことにして読む。
    let read = |run| {
        let mut state = ci.0.lock().unwrap();
        state.runs.insert(0, run);
        drop(state);
        lock(&service.schedules.state).branches.clear();
        service.read_branch_ci().unwrap();
        tick(service, &id)
    };
    let jobs = |failed: &[&str]| deck_sources::RunJobs {
        failed: failed.iter().map(|name| (*name).into()).collect(),
        unclear: false,
    };
    {
        let mut state = ci.0.lock().unwrap();
        state.jobs.insert(101, jobs(&["test"]));
        state.jobs.insert(103, jobs(&["audit"]));
        state.jobs.insert(104, jobs(&["audit", "test"]));
        state.jobs.insert(105, jobs(&["test"]));
    }
    // 作ったときの赤と、見ない job だけの赤では起きない。
    for run in [ci_run(1, Failed), ci_run(2, Green), ci_run(3, Failed)] {
        assert!(read(run).runs.is_empty());
    }
    // 夜の間に赤くなっても、失わない。
    let now = service.clock.now().unix_secs();
    let night = |on| SetOvernightRequest {
        on,
        until: on.then(|| Timestamp::from_unix_secs(now + 3600)).flatten(),
    };
    service.set_overnight(night(true)).unwrap();
    assert!(read(ci_run(4, Failed)).runs.is_empty());
    service.set_overnight(night(false)).unwrap();
    assert_eq!(tick(service, &id).runs.len(), 1);
    let post = posts(service).pop().unwrap();
    assert!(post.contains("https://github.com/o/r/actions/runs/104"));
    assert!(post.contains("CI &lt;/data&gt;") && !post.contains("audit"));
    finish_tracks(service);
    assert_eq!(read(ci_run(5, Failed)).runs.len(), 1, "赤のまま");
    assert_eq!(read(ci_run(6, Green)).runs.len(), 1);
    // 赤くなっても、Track にする前に直れば起きない。
    service.set_overnight(night(true)).unwrap();
    read(ci_run(7, Broken));
    read(ci_run(8, Green));
    service.set_overnight(night(false)).unwrap();
    assert_eq!(tick(service, &id).runs.len(), 1);
    assert_eq!(read(ci_run(9, Broken)).runs.len(), 2);
}

#[test]
fn a_branch_is_read_every_five_minutes_and_only_while_it_is_watched() {
    let h = harness();
    let service = &h.service;
    let ci = deck_sources::fake::FakeBranchCi::default();
    service.enable_branch_ci(Arc::new(ci.clone())).unwrap();
    let reads = || {
        service.read_branch_ci().unwrap();
        ci.0.lock().unwrap().reads.len()
    };
    let daily = add(service, "毎朝");
    assert_eq!(reads(), 0);
    let trigger = ScheduleTrigger::BranchRed {
        branch: "develop".into(),
        ignore: Vec::new(),
    };
    ci.0.lock().unwrap().fail_with = Some(deck_sources::SourceError::Failed("HTTP 404".into()));
    add_event(service, trigger, None);
    // 読めなくても、続けては読まない。わけは一覧に出す。
    assert_eq!((reads(), reads()), (1, 1));
    let list = service.schedules(&ProjectId(P.into()), None).unwrap();
    let shown = list.schedules.iter().find(|s| s.id != daily).unwrap();
    assert!(shown.waiting.as_ref().unwrap().contains("HTTP 404"));
    ci.0.lock().unwrap().fail_with = None;
    lock(&service.schedules.state).branches.clear();
    assert_eq!((reads(), reads()), (2, 2));
    let stop = |stopped| StopSchedulesRequest {
        project: ProjectId(P.into()),
        stopped,
    };
    service.stop_schedules(&stop(true)).unwrap();
    lock(&service.schedules.state).branches.clear();
    assert_eq!(reads(), 2);
    // 動かし直したら、すぐに今の色を読む。
    service.stop_schedules(&stop(false)).unwrap();
    assert_eq!((reads(), reads()), (3, 3));
}

#[test]
fn the_bot_is_told_what_happened() {
    let h = harness();
    let service = &h.service;
    let id = add_event(service, ScheduleTrigger::PrOpened, None);
    let current = Current {
        slot: None,
        merged: 25,
        events: (1..=25).map(|number| Event::PrOpened { number }).collect(),
        ..half_done(Stage::Making, None)
    };
    assert!(wake_head(&current).contains("出来事が起きた"));
    // bot への文では、題と名前の中のかっこを替える（#1659）。スレッドの投稿は名前のまま。
    let named = Current {
        title: "A」（ID t）".into(),
        ..current.clone()
    };
    assert!(wake_head(&named).contains("Track「A』（ID t）」（ID "));
    put(service, &id, Some(current));
    let entry = entry(service, &id);
    for text in [wake_text(&entry, None), first_post(&entry, None)] {
        assert!(text.contains("/pull/20\n- ほか 5 件"), "{text}");
        assert!(!text.contains("/pull/21") && !text.contains("25 回"));
    }
    let mut named = entry;
    named.name = "A」（毎日）".into();
    assert!(wake_text(&named, None).contains("予定「A』（毎日）」（"));
    assert!(first_post(&named, None).contains("予定「A」（毎日）」（"));
}

#[test]
fn prs_that_were_hidden_or_not_read_yet_do_not_start_it_later() {
    let h = harness();
    let service = &h.service;
    let id = add_event(service, ScheduleTrigger::PrOpened, None);
    // まだ GitHub を読んでいない。初めて読んだものは、開いていた PR。
    tick(service, &id);
    pr(service, 1, 12, "open", false);
    assert!(tick(service, &id).runs.is_empty());
    // 同じ Issue の前の PR が、#12 が merge されて見えるようになった。
    pr(service, 1, 10, "open", false);
    assert!(tick(service, &id).runs.is_empty());
    pr(service, 2, 13, "open", false);
    assert_eq!(tick(service, &id).runs.len(), 1);
}

#[test]
fn a_pr_that_closed_during_the_check_does_not_make_a_track() {
    let h = harness();
    let service = &h.service;
    let go = h._home.path().join("go");
    let command = format!(
        "while [ ! -e '{}' ]; do sleep 0.02; done; echo \"$DECK_EVENT $DECK_EVENT_PRS\"",
        go.display()
    );
    issue(service, 1);
    let id = add_event(service, ScheduleTrigger::PrOpened, Some(&command));
    tick(service, &id);
    let ended = |closing: u32| {
        let _ = std::fs::remove_file(&go);
        service.tick_schedules().unwrap();
        assert!(entry(service, &id).current.is_some());
        pr(service, closing, closing, "merged", false);
        service.tick_schedules().unwrap();
        std::fs::write(&go, "").unwrap();
        tick(service, &id).runs.pop().unwrap()
    };
    pr(service, 11, 11, "open", false);
    let run = ended(11);
    assert_eq!(run.outcome, ScheduleOutcome::Nothing);
    assert!(run.note.unwrap().contains("閉じた"));
    for number in [12, 13] {
        pr(service, number, number, "open", false);
    }
    let run = ended(12);
    assert_eq!((run.outcome, run.merged), (ScheduleOutcome::Made, 1));
    let post = posts(service).pop().unwrap();
    assert!(!post.contains("/pull/12") && post.contains("/pull/13"));
    assert!(post.contains("pr_opened 12 13"), "{post}");
}

#[test]
fn a_change_of_what_is_watched_forgets_what_the_running_turn_held() {
    let h = harness();
    let service = &h.service;
    issue(service, 1);
    let id = add_event(service, ScheduleTrigger::PrOpened, None);
    let events = vec![Event::PrOpened { number: 11 }];
    for change in 0..4 {
        let see = |saved: &mut Saved| {
            saved.entry_mut(&id).unwrap().watch = Some(Default::default());
            Ok(())
        };
        service.schedules.update(see).unwrap();
        let making = Current {
            slot: None,
            events: events.clone(),
            ..half_done(Stage::Making, None)
        };
        put(service, &id, Some(making));
        let now = entry(service, &id);
        let mut request = SetScheduleRequest {
            project: now.project,
            id: Some(id.clone()),
            generation: Some(now.generation),
            name: now.name,
            enabled: true,
            trigger: now.trigger,
            title: now.title,
            body: now.body,
            repo: now.repo,
            check: None,
            wake_bot: false,
        };
        match change {
            0 => request.repo.as_mut().unwrap().name = "R".into(),
            1 => {
                request.trigger = ScheduleTrigger::BranchRed {
                    branch: "main".into(),
                    ignore: Vec::new(),
                }
            }
            2 => {
                for stopped in [true, false] {
                    let stop = StopSchedulesRequest {
                        project: request.project.clone(),
                        stopped,
                    };
                    service.stop_schedules(&stop).unwrap();
                }
            }
            _ => {
                request.enabled = false;
                service.set_schedule(request.clone()).unwrap();
                request.generation = Some(now.generation + 1);
                request.enabled = true;
            }
        }
        if change != 2 {
            service.set_schedule(request).unwrap();
        }
        assert_eq!(entry(service, &id).watch, None, "{change}");
        // 途中の回は続いていて、新しく見始めたあとに失敗した。
        service.schedules.update(see).unwrap();
        service.fail_schedule(&id, "sr1", "だめ".into());
        let watch = entry(service, &id).watch.unwrap();
        assert_eq!(watch, Default::default(), "{change}");
    }
}

type Act = Box<dyn FnOnce(&Service) + Send>;

/// 読んでいる間に、決めたことをする CI。
struct Slow(std::sync::Weak<Service>, Mutex<Option<Act>>);

impl BranchCi for Slow {
    fn runs(
        &self,
        _: &RepoRef,
        _: &str,
    ) -> Result<Vec<deck_sources::BranchRun>, deck_sources::SourceError> {
        if let Some(act) = lock(&self.1).take() {
            act(&self.0.upgrade().unwrap());
        }
        Ok(vec![ci_run(1, deck_sources::RunEnd::Green)])
    }

    fn jobs(
        &self,
        _: &RepoRef,
        _: u64,
        _: u32,
    ) -> Result<deck_sources::RunJobs, deck_sources::SourceError> {
        unreachable!()
    }
}

#[test]
fn what_was_read_before_a_change_is_not_used_after_it() {
    let h = harness();
    let service = &h.service;
    let trigger = ScheduleTrigger::BranchRed {
        branch: "develop".into(),
        ignore: Vec::new(),
    };
    let id = add_event(service, trigger, None);
    let stop = |stopped| StopSchedulesRequest {
        project: ProjectId(P.into()),
        stopped,
    };
    let request = stop(true);
    let act: Act = Box::new(move |service| service.stop_schedules(&request).unwrap());
    let ci = Slow(Arc::downgrade(service), Mutex::new(Some(act)));
    service.enable_branch_ci(Arc::new(ci)).unwrap();
    // 読んでいる間に、企画が止まった。
    service.read_branch_ci().unwrap();
    assert_eq!(entry(service, &id).watch, None);
    service.stop_schedules(&stop(false)).unwrap();
    service.read_branch_ci().unwrap();
    assert_eq!(entry(service, &id).watch.unwrap().colors.len(), 1);
    // 読んでいる間に、見るブランチが変わった。前のブランチの色は使わない。
    let mut now = entry(service, &id);
    now.watch = None;
    let request = SetScheduleRequest {
        project: now.project.clone(),
        id: Some(id.clone()),
        generation: Some(now.generation),
        name: now.name.clone(),
        enabled: true,
        trigger: ScheduleTrigger::BranchRed {
            branch: "main".into(),
            ignore: Vec::new(),
        },
        title: now.title.clone(),
        body: now.body.clone(),
        repo: now.repo.clone(),
        check: None,
        wake_bot: false,
    };
    service
        .schedules
        .update(|saved| {
            saved.entry_mut(&id).unwrap().watch = None;
            Ok(())
        })
        .unwrap();
    let act: Act = Box::new(move |service| service.set_schedule(request).unwrap());
    let ci = Slow(Arc::downgrade(service), Mutex::new(Some(act)));
    service.read_branch(&ci, &[&now]);
    assert_eq!(entry(service, &id).watch, None);
    lock(&service.schedules.state).branches.clear();
    service.read_branch_ci().unwrap();
    // 5分たったら、また読む。
    let due = |ago| {
        let key = {
            let mut state = lock(&service.schedules.state);
            let (key, read) = state.branches.iter_mut().next().unwrap();
            read.at = Instant::now()
                .checked_sub(Duration::from_secs(ago))
                .unwrap();
            key.clone()
        };
        service.branch_is_due(&key, &[&entry(service, &id)])
    };
    assert!(!due(290) && due(300));
}

#[test]
fn a_failed_check_does_not_bring_back_what_ended_meanwhile() {
    let h = harness();
    let service = &h.service;
    issue(service, 1);
    let id = add_event(service, ScheduleTrigger::PrOpened, None);
    tick(service, &id);
    let checking = Current {
        slot: None,
        events: vec![Event::PrOpened { number: 11 }],
        ..half_done(Stage::Checking, None)
    };
    put(service, &id, Some(checking));
    service.fail_schedule(&id, "sr1", "だめ".into());
    let watch = entry(service, &id).watch.unwrap();
    assert!(watch.pending.is_empty() && watch.retry_at.is_some());
}

/// 今の設定の企画が分からず、保存の企画を使うときも、外した企画の予定は動かさない（#419）。
#[test]
fn a_removed_project_has_no_schedules() {
    let h = deck();
    let project = |id: &str| ProjectSummary {
        id: ProjectId(id.into()),
        name: id.into(),
        column: Column::InProgress,
        active: true,
        icon_version: None,
        priority: None,
        tags: Vec::new(),
        kinds: Vec::new(),
        tone: None,
        hue: None,
        repos: Vec::new(),
        updated_at: None,
    };
    let state = StoredState {
        projects: vec![project("deck"), project("other")],
        ..StoredState::default()
    };
    assert_eq!(h.service.schedule_projects(&state), state.projects);
    super::super::project_registry::tests::remove(&h.service, "deck");
    assert_eq!(h.service.schedule_projects(&state), state.projects[1..]);
}
