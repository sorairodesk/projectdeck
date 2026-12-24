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
fn what_a_newer_version_made_is_left_alone_but_can_be_turned_off() {
    let h = harness();
    let service = &h.service;
    let (opened, red) = (add(service, "PR"), add(service, "CI"));
    overdue(service, &opened, |entry| {
        entry.trigger = ScheduleTrigger::PrOpened
    });
    overdue(service, &red, |entry| {
        entry.trigger = ScheduleTrigger::BranchRed {
            branch: "develop".into(),
            ignore: Vec::new(),
        };
    });
    service.tick_schedules().unwrap();
    assert_eq!(counts(service), (0, 0));
    for id in [&opened, &red] {
        assert!(entry(service, id).runs.is_empty());
    }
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
