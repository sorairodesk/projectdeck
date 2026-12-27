//! 今使っていない企画：`projects.json` を読めない間の企画、設定のファイルに負けた企画、設定のファイルから消した企画。
//! 外した企画と同じに、作業を始めない（#2164）。

use std::time::Duration;

use super::*;
use crate::dot::dot_harness;

fn starts_of(deck: &Deck) -> usize {
    let launched = deck.h.launched();
    launched
        .iter()
        .filter(|spec| spec.role == SessionRole::Work)
        .count()
}

/// 自動の開始が失敗と残っていれば、そのわけ。
async fn tried(deck: &Deck) -> Option<AutoStarted> {
    deck.track("app", 1).await.auto_start.unwrap().started
}

/// ファイルを手で直し損ねた形にする。直した中身を返す。
fn break_file(dir: &Path) -> String {
    let path = dir.join(FILE);
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, format!("{text},")).unwrap();
    text
}

/// 外した企画の作業は、ファイルを読めないまま起動しても始めない。直すと、外したものに戻る。
#[tokio::test]
async fn an_unreadable_file_does_not_bring_removed_work_back() {
    let dir = tempfile::tempdir().unwrap();
    let first = startable(dir.path());
    first.added("app", "me/app").await;
    first.bot("app").await;
    first.refactor_in_todo().await;
    first.removed("app").await;
    drop(first);
    let text = break_file(dir.path());
    let again = startable(dir.path());
    assert!(again.list().await.unreadable.is_some());
    for fixed in [false, true] {
        if fixed {
            fs::write(dir.path().join(FILE), &text).unwrap();
            again.fetch();
        }
        again.h.service.start_ready_tracks().unwrap();
        assert_eq!((starts_of(&again), tried(&again).await), (0, None));
        let target = BindingTarget::Track(again.track("app", 1).await.id);
        let refused = again.start(target, &format!("by-hand-{fixed}")).await;
        let refused = error(refused, ApiErrorKind::Conflict).await.message;
        assert_eq!(refused.contains("外してある"), fixed, "{refused}");
    }
}

/// Deck の clone を使う企画の自動の開始は、読めない間は試さずに待ち、直すと、起動し直さなくても次の取得のあとに始まる。
#[tokio::test]
async fn a_fixed_file_brings_the_projects_back_without_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let first = deck(dir.path());
    first.added("app", "me/app").await;
    first.bot("app").await;
    first.refactor_in_todo().await;
    drop(first);
    let mut saved: Value = serde_json::from_str(&break_file(dir.path())).unwrap();
    saved["projects"][0]["clone"] = json!(true);
    fs::create_dir_all(dir.path().join("worktrees/.clones/me/app")).unwrap();
    let again = deck(dir.path());
    let names = || again.source.fetch_projects().unwrap().items.len();
    again.h.service.start_ready_tracks().unwrap();
    assert_eq!((starts_of(&again), tried(&again).await), (0, None));
    // 壊れたままの取得では、何も変わらない。
    again.h.service.poll_works().unwrap();
    assert_eq!(names(), 1);

    fs::write(dir.path().join(FILE), saved.to_string()).unwrap();
    again.h.service.poll_works().unwrap();
    assert_eq!(names(), 2);
    again.h.service.start_ready_tracks().unwrap();
    assert_eq!(starts_of(&again), 1);
}

/// 1件だけ読めないときも、待っていた自動の開始は、直すと起動し直さなくても始まる。前から使っている企画は、その間も動く
/// （#2394）。
#[tokio::test]
async fn a_fixed_entry_brings_its_project_back_without_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let first = startable(dir.path());
    first.added("app", "me/app").await;
    first.bot("app").await;
    first.refactor_in_todo().await;
    drop(first);
    let path = dir.path().join(FILE);
    let good = fs::read_to_string(&path).unwrap();
    let mut bad: Value = serde_json::from_str(&good).unwrap();
    bad["projects"][0]["added_at"] = json!("きのう");
    fs::write(&path, bad.to_string()).unwrap();
    let again = startable(dir.path());
    assert!(again.list().await.unreadable.is_none());
    let target = BindingTarget::Track(again.track("app", 1).await.id);
    let refused = again.start(target, "by-hand").await;
    let refused = error(refused, ApiErrorKind::Conflict).await.message;
    assert!(refused.contains("読めない"), "{refused}");
    // 直っていないファイルを何度読んでも、変わらない。
    for _ in 0..2 {
        again.h.service.poll_works().unwrap();
        again.h.service.start_ready_tracks().unwrap();
    }
    assert_eq!((starts_of(&again), tried(&again).await), (0, None));
    assert_eq!(idle(&again).await, []);
    fs::write(&path, good).unwrap();
    again.h.service.poll_works().unwrap();
    again.h.service.start_ready_tracks().unwrap();
    assert_eq!(starts_of(&again), 1);
}

/// 設定のファイルが別の ID で同じリポジトリを持つと、画面から足した企画の作業は始めない。人が始めても断る。
#[tokio::test]
async fn a_project_shadowed_by_the_config_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let first = startable(dir.path());
    first.added("app", "me/app").await;
    first.bot("app").await;
    first.refactor_in_todo().await;
    drop(first);

    let setup = Setup {
        config: vec![("p", "o/r"), ("other", "me/app")],
        cloned: vec!["o/r", "me/app"],
        ..Setup::default()
    };
    let again = deck_with(dir.path(), setup);
    assert!(again.list().await.unused.remove(0).config_wins);
    for _ in 0..3 {
        again.h.advance(300);
        again.round();
    }
    assert_eq!((starts_of(&again), tried(&again).await), (0, None));
    let target = BindingTarget::Track(again.track("app", 1).await.id);
    let refused = again.start(target, "by-hand").await;
    let refused = error(refused, ApiErrorKind::Conflict).await.message;
    assert!(refused.contains("使っていない"), "{refused}");
    // わけには、勝った企画と、記録を続ける方法が出る。
    for text in [refused, idle(&again).await.remove(0).1] {
        assert!(text.contains("「other」"), "{text}");
    }
    // 同じリポジトリが設定にあるので、画面では足し直せない。
    assert!(!again.state().await.idle_projects[0].can_add_again);
}

/// 画面に「使っていない」と出す企画と、そのわけ。
async fn idle(deck: &Deck) -> Vec<(String, String)> {
    let idle = deck.state().await.idle_projects.into_iter();
    idle.map(|idle| (idle.project.0, idle.reason)).collect()
}

/// 設定のファイルから消した企画は、作業を始めず、画面に戻し方を出す。設定に戻して起動し直すと、待っていた Track が
/// 始まる（#2220）。
#[tokio::test]
async fn a_project_gone_from_the_config_waits_until_it_is_back() {
    let dir = tempfile::tempdir().unwrap();
    let open = |config| {
        let cloned = vec!["o/r", "me/app"];
        let setup = Setup {
            config,
            cloned,
            ..Setup::default()
        };
        deck_with(dir.path(), setup)
    };
    let first = open(vec![("p", "o/r")]);
    first.added("app", "me/app").await;
    first.bot("app").await;
    first.refactor_in_todo().await;
    assert_eq!(idle(&first).await, []);
    drop(first);
    // どちらのファイルにもない形にする。設定のファイルから消したときと同じ。
    fs::remove_file(dir.path().join(FILE)).unwrap();

    let gone = open(vec![("p", "o/r")]);
    for _ in 0..3 {
        gone.h.advance(300);
        gone.round();
    }
    assert_eq!((starts_of(&gone), tried(&gone).await), (0, None));
    let target = BindingTarget::Track(gone.track("app", 1).await.id);
    let refused = gone.start(target, "by-hand").await;
    let refused = error(refused, ApiErrorKind::Conflict).await.message;
    assert!(refused.contains("設定のファイルにないので"), "{refused}");
    let shown = idle(&gone).await;
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].0, "app");
    assert!(gone.state().await.idle_projects[0].can_add_again);
    assert!(
        shown[0].1.contains("設定のファイルから消えています"),
        "{shown:?}"
    );
    drop(gone);

    let back = open(vec![("p", "o/r"), ("app", "me/app")]);
    assert_eq!(idle(&back).await, []);
    back.h.service.start_ready_tracks().unwrap();
    assert_eq!(starts_of(&back), 1);
}

/// `projects.json` を読めないときは、画面から足した企画を「設定から消えた」と言わない。外した企画も言わない。
#[tokio::test]
async fn only_known_projects_are_called_gone() {
    let dir = tempfile::tempdir().unwrap();
    let first = startable(dir.path());
    first.added("app", "me/app").await;
    first.added("out", "me/out").await;
    first.fetch();
    first.removed("out").await;
    assert_eq!(idle(&first).await, []);
    drop(first);
    let text = break_file(dir.path());
    let again = startable(dir.path());
    assert_eq!(idle(&again).await, []);
    fs::write(dir.path().join(FILE), text).unwrap();
    again.h.service.poll_works().unwrap();
    assert_eq!(idle(&again).await, []);
}

/// 順番を待つ bot の頼みは、読めない間は何度断られてもやめず、直すと始まる。
#[tokio::test]
async fn a_waiting_start_outlives_the_unreadable_file() {
    let (h, bot) = one_slot(None).await;
    let dir = tempfile::tempdir().unwrap();
    let first = started_session(&start(&h, &bot, 1).await);
    put_state(&h, &first, SessionState::Working);
    assert_eq!(start(&h, &bot, 2).await["status"], "waiting");
    fs::write(dir.path().join(FILE), "{").unwrap();
    register(&h, dir.path(), &["o/r"]);
    put_state(&h, &first, SessionState::Idle);
    for _ in 0..8 {
        h.service.start_ready_tracks().unwrap();
        h.advance(130);
    }
    assert!(badge(&h, 2).await.is_some());
    let before = h.launched().len();
    let saved = json!({"projects": [{
        "id": "p", "name": "P", "added_at": "2026-12-22T07:00:00Z",
        "repos": [{"owner": "o", "name": "r"}],
    }]});
    fs::write(dir.path().join(FILE), saved.to_string()).unwrap();
    h.service.poll_works().unwrap();
    h.service.start_ready_tracks().unwrap();
    assert_eq!(h.launched().len(), before + 1);
}

/// 期限が来たら閉じる質問も、使っていない企画の bot の分は、利用者が答えるまで開いたまま待つ。
#[tokio::test]
async fn an_expired_question_of_a_project_not_in_use_stays_open() {
    let (h, bot) = dot_harness(MemoryStore::default()).await;
    let question = json!({
        "question": "どちら", "options": ["甲", "乙"], "recommended": 0,
        "deadline_minutes": 60, "on_timeout": "cancel",
    });
    let (failed, text) = tool(&bot, "project-p", "ask_user", question).await;
    assert!(!failed, "{text}");
    let dir = tempfile::tempdir().unwrap();
    register(&h, dir.path(), &["o/r"]);
    h.advance(3600);
    h.service.tick_coordinators();
    h.service.tick_coordinators();
    assert_eq!(h.state().await.attention.len(), 1);
}

/// 前の作業が終わったら始める Track も、読めない間は失敗と残さない。
#[tokio::test]
async fn an_unreadable_file_does_not_fail_automatic_starts() {
    let h = harness_full(
        MemoryStore::default(),
        None,
        false,
        None,
        Devices::in_memory(Vec::new()).serving(HostId("server".into()), Vec::new()),
    );
    h.service.poll_works().unwrap();
    let done = CreateTrackRequest {
        column: Column::Done,
        ..new_track("先に終わるもの", vec![], "before")
    };
    let before: Track = read(h.post("/v2/tracks", &done).await).await;
    let track = card_of(&h.state().await, 2).track.id;
    adopt(&h, &track.0, "adopt").await;
    let after = SetTrackAfterRequest {
        after: vec![before.id],
        auto_start: true,
        prompt: Some("続きの作業".into()),
        idempotency_key: key("after"),
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{track}/after"), &after).await).await;
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(FILE), "{\"projects\": [").unwrap();
    let place = dir.path().join("worktrees/.clones/o/r");
    fs::create_dir_all(place).unwrap();
    register(&h, dir.path(), &[]);
    h.service.start_ready_tracks().unwrap();
    let waiting = card_of(&h.state().await, 2).track.auto_start.unwrap();
    assert_eq!(waiting.started, None);
}

/// 企画 `app` を足した Deck を、使わなくなる形で起動し直したもの。
#[derive(Clone, Copy, PartialEq, Debug)]
enum Unused {
    /// 外した。
    Removed,
    /// 外してあり、ファイルを読めない。
    Unreadable,
    /// 設定のファイルの別の企画に負けた。
    Shadowed,
}

impl Unused {
    const ALL: [Self; 3] = [Self::Removed, Self::Unreadable, Self::Shadowed];

    async fn restart(self, deck: Deck, dir: &Path) -> Deck {
        if self != Self::Shadowed {
            deck.removed("app").await;
        }
        drop(deck);
        match self {
            Self::Removed => startable(dir),
            Self::Unreadable => {
                break_file(dir);
                startable(dir)
            }
            Self::Shadowed => {
                let setup = Setup {
                    config: vec![("p", "o/r"), ("other", "me/app")],
                    cloned: vec!["o/r", "me/app"],
                    ..Setup::default()
                };
                deck_with(dir, setup)
            }
        }
    }
}

/// 使っていない企画の作業の会話と bot に、CI の落ちや止まりを知らせて動かさない。PR も読まない。
#[tokio::test]
async fn nothing_is_told_about_a_project_not_in_use() {
    for case in Unused::ALL {
        let dir = tempfile::tempdir().unwrap();
        let first = startable(dir.path());
        first.added("app", "me/app").await;
        first.bot("app").await;
        let works = |ci| {
            let with_ci = with_pr(work("app", "me/app", 1), "head", ci);
            vec![with_ci, work("app", "me/app", 2)]
        };
        first.load(works(CiState::Pending));
        for issue in 1..=2 {
            let track = first.track("app", issue).await.id;
            let key = format!("working-{issue}");
            first.put_in(&track, Column::InProgress, &key).await;
        }
        let session = first.work("app", 1).await;
        first.h.advance(61);
        first.put(&session, SessionState::Idle, None, None);
        first.h.service.advance_merge_queue().unwrap();
        first.load(works(CiState::Failed));
        let again = case.restart(first, dir.path()).await;
        again.h.works.lock().unwrap().works = Vec::new();
        for _ in 0..40 {
            again.h.advance(300);
            again.round();
        }
        assert_eq!(again.said(), Vec::<String>::new(), "{case:?}");
        assert_eq!(again.state().await.attention, vec![], "{case:?}");
        let source = again.h.works.lock().unwrap();
        assert_eq!(source.pr_reads.lock().unwrap().len(), 0, "{case:?}");
    }
}

/// 使っていない企画の作業の会話は、分岐もできない。
#[tokio::test]
async fn work_of_a_project_not_in_use_is_not_forked() {
    for case in Unused::ALL {
        let dir = tempfile::tempdir().unwrap();
        let first = startable(dir.path());
        first.added("app", "me/app").await;
        first.fetch();
        let session = first.work("app", 1).await;
        first.h.advance(61);
        first.put(
            &session,
            SessionState::Idle,
            None,
            Some(Path::new("/tmp/w")),
        );
        let again = case.restart(first, dir.path()).await;
        let fork = json!({"idempotency_key": "fork", "prompt": "別の案で"});
        let path = format!("/v2/sessions/{session}/fork");
        error(again.post(&path, &fork).await, ApiErrorKind::Conflict).await;
        assert_eq!(starts_of(&again), 0, "{case:?}");
    }
}

/// 開始に承認が要る bot が頼んでも、必ず断られる開始を利用者に聞かない。
#[tokio::test]
async fn the_user_is_not_asked_to_allow_a_refused_start() {
    for case in Unused::ALL {
        let dir = tempfile::tempdir().unwrap();
        let first = startable(dir.path());
        first.added("app", "me/app").await;
        first.fetch();
        let project = json!({"project": "app"});
        let _: Value = read(first.post("/v2/coordinators", &project).await).await;
        let track = first.track("app", 1).await.id;
        first.put_in(&track, Column::Todo, "todo").await;
        let again = case.restart(first, dir.path()).await;
        let bot = mcp_router(again.h.service.clone());
        let ask = json!({"track": track, "prompt": "実装して"});
        let (failed, text) = tool(&bot, "project-app", "start_track_session", ask).await;
        assert!(failed, "{case:?}: {text}");
        assert_eq!(again.state().await.attention, vec![], "{case:?}");
    }
}

/// 直したあとの片付けが `runtime` を待つ間に足し直しても、足した企画は「使う」のまま。
#[tokio::test(flavor = "multi_thread")]
async fn adding_again_while_the_file_is_followed_wins() {
    let dir = tempfile::tempdir().unwrap();
    let first = startable(dir.path());
    first.added("app", "me/app").await;
    first.fetch();
    first.removed("app").await;
    drop(first);
    let text = break_file(dir.path());
    let again = startable(dir.path());
    fs::write(dir.path().join(FILE), &text).unwrap();
    let add = again.adds("app", "me/app");
    std::thread::scope(|scope| {
        let held = again.h.runtime.0.lock().unwrap();
        // `runtime` を持ったまま、下の行の偽の実行役を待つ。
        scope.spawn(|| again.h.service.pump_runtime());
        std::thread::sleep(Duration::from_millis(200));
        scope.spawn(|| again.h.service.poll_works().unwrap());
        std::thread::sleep(Duration::from_millis(200));
        scope.spawn(add);
        std::thread::sleep(Duration::from_millis(200));
        drop(held);
    });
    assert!(again.is_active("app").await);
}

/// 直したファイルは、画面の更新でも当て直す。clone の用意も始め、外す途中だった企画は片付ける。
#[tokio::test]
async fn a_refresh_also_follows_the_fixed_file() {
    let dir = tempfile::tempdir().unwrap();
    let first = deck(dir.path());
    first.added("app", "me/app").await;
    first.added("gone", "me/gone").await;
    drop(first);
    let mut saved: Value = serde_json::from_str(&break_file(dir.path())).unwrap();
    saved["projects"][0]["clone"] = json!(true);
    // ファイルに書いたところで落ちた形。DB には「使う」が残る。
    saved["projects"][1]["removed_at"] = json!("2026-12-22T07:00:00Z");
    let again = deck(dir.path());
    again.h.service.begin_clones();
    fs::write(dir.path().join(FILE), saved.to_string()).unwrap();
    again.h.service.refresh_works().unwrap();
    assert_eq!(again.source.fetch_projects().unwrap().items.len(), 2);
    let list = again.list().await;
    let clone = list.projects[0].clone.as_ref().unwrap();
    assert_ne!(clone.state, ProjectCloneState::Missing);
    let active = (again.is_active("app").await, again.is_active("gone").await);
    assert_eq!(active, (true, false));
}

/// 読めない範囲。
#[derive(Debug, Clone, Copy, PartialEq)]
enum Broken {
    /// ファイル全体。
    File,
    /// 企画 `app` の件だけ。
    Entry,
    /// 企画 `app` の件だけで、ID もない。
    Nameless,
}

/// 直したあとの企画 `app`。
#[derive(Debug, Clone, Copy, PartialEq)]
enum Fixed {
    Back,
    Removed,
    /// どちらのファイルにもない。あとで設定のファイルに書いて戻す。
    Gone,
}

/// ためている間の Deck。
#[derive(Debug, Clone, Copy, PartialEq)]
enum Restart {
    Stays,
    Stopped,
    Killed,
}

/// ファイルか件を読めない間に終わった作業の知らせは、ためておいて、直ったら、起動し直さなくても企画の bot に渡す。外した
/// 企画のものなら捨て、設定から消えた企画のものなら、設定に戻すまで待つ。ためている間に Deck を起動し直しても、落ちても
/// 同じ（#2220・#2394）。
#[tokio::test]
async fn results_wait_for_the_bot_until_the_file_is_fixed() {
    for broken in [Broken::File, Broken::Entry, Broken::Nameless] {
        for fixed in [Fixed::Back, Fixed::Removed, Fixed::Gone] {
            for restart in [Restart::Stays, Restart::Stopped, Restart::Killed] {
                // 起動し直したあとの道は、どこを読めなくても同じ。
                if broken == Broken::File || restart == Restart::Stays {
                    results_wait(broken, fixed, restart).await;
                }
            }
        }
    }
}

async fn results_wait(broken: Broken, fixed: Fixed, restart: Restart) {
    let case = format!("{broken:?} {fixed:?} {restart:?}");
    let dir = tempfile::tempdir().unwrap();
    let first = startable(dir.path());
    first.added("app", "me/app").await;
    first.fetch();
    first.bot("app").await;
    let bot = mcp_router(first.h.service.clone());
    let works = || vec![with_pr(work("app", "me/app", 1), "head", CiState::Passed)];
    first.load(works());
    let track = first.track("app", 1).await.id;
    first.put_in(&track, Column::Todo, "todo").await;
    let ask = json!({"track": track, "prompt": "実装して"});
    let (failed, text) = tool(&bot, "project-app", "start_track_session", ask).await;
    assert!(!failed, "{text}");
    let started: Value = serde_json::from_str(&text).unwrap();
    let session = SessionId(started["session"].as_str().unwrap().into());
    first.h.advance(61);
    first.put_in(&track, Column::InProgress, "working").await;
    drop((bot, first));
    let path = dir.path().join(FILE);
    let mut saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    if broken == Broken::File {
        break_file(dir.path());
    } else {
        let mut bad = saved.clone();
        bad["projects"][0]["repos"] = json!("me/app");
        if broken == Broken::Nameless {
            bad["projects"][0]["id"] = json!(null);
        }
        fs::write(&path, bad.to_string()).unwrap();
    }

    let mut again = startable(dir.path());
    assert_eq!(idle(&again).await, []);
    again.put(&session, SessionState::Working, None, None);
    again.h.service.tick_coordinators();
    again.h.emit(vec![finished(&session, "t", true)]);
    again.put(&session, SessionState::Idle, None, None);
    let told = |deck: &Deck| {
        for _ in 0..4 {
            deck.h.advance(120);
            deck.h.service.tick_coordinators();
        }
        heard(deck, "失敗しました")
    };
    assert_eq!(told(&again), 0, "{case}");
    assert_eq!(hold(&again).await, Some(WaitHold::ProjectIdle), "{case}");
    if restart != Restart::Stays {
        if restart == Restart::Stopped {
            again.h.service.shutdown();
        }
        drop(again);
        again = startable(dir.path());
        assert_eq!(told(&again), 0, "{case}");
    }
    // ファイルがなくなっただけでは、直ったと見なさない。
    fs::remove_file(&path).unwrap();
    again.h.service.poll_works().unwrap();
    assert_eq!(told(&again), 0, "{case}");
    assert_eq!(idle(&again).await, [], "{case}");
    match fixed {
        Fixed::Back => {}
        Fixed::Removed => saved["projects"][0]["removed_at"] = json!("2026-12-22T07:00:00Z"),
        Fixed::Gone => saved["projects"] = json!([]),
    }
    fs::write(&path, saved.to_string()).unwrap();
    again.h.service.poll_works().unwrap();
    assert_eq!(told(&again), usize::from(fixed == Fixed::Back), "{case}");
    assert!(again.list().await.unused.is_empty());
    let left = (fixed == Fixed::Gone).then_some(WaitHold::ProjectIdle);
    assert_eq!(hold(&again).await, left, "{case}");
    if fixed == Fixed::Gone {
        assert_eq!(idle(&again).await.len(), 1, "{case}");
        drop(again);
        again = startable(dir.path());
        assert_eq!(told(&again), 0, "{case}");
        drop(again);
        let setup = Setup {
            config: vec![("p", "o/r"), ("app", "me/app")],
            cloned: vec!["o/r", "me/app"],
            ..Setup::default()
        };
        assert_eq!(told(&deck_with(dir.path(), setup)), 1, "{case}");
    }
}

/// 企画 `app` の bot への順番待ちが、渡せないわけ。
async fn hold(deck: &Deck) -> Option<WaitHold> {
    let path = "/v2/coordinators/project-app/queue";
    let request = request(Who::Screen, "GET", path, Body::empty());
    read::<QueuedMessageList>(deck.h.raw(request).await)
        .await
        .hold
}

/// 動いている間に読めなくなった件は、ほかの企画を足して一覧を合わせ直したときから待ち、直すと戻る。
#[tokio::test]
async fn an_entry_broken_while_running_waits_too() {
    let dir = tempfile::tempdir().unwrap();
    let deck = startable(dir.path());
    deck.added("app", "me/app").await;
    deck.bot("app").await;
    deck.refactor_in_todo().await;
    let path = dir.path().join(FILE);
    let mut saved = deck.file().unwrap();
    let repos = saved["projects"][0]["repos"].take();
    fs::write(&path, saved.to_string()).unwrap();
    deck.added("more", "me/more").await;
    let target = BindingTarget::Track(deck.track("app", 1).await.id);
    let refused = deck.start(target, "by-hand").await;
    let refused = error(refused, ApiErrorKind::Conflict).await.message;
    assert!(refused.contains("読めない"), "{refused}");
    assert_eq!(idle(&deck).await, []);
    let mut saved = deck.file().unwrap();
    saved["projects"][0]["repos"] = repos;
    fs::write(&path, saved.to_string()).unwrap();
    deck.h.service.poll_works().unwrap();
    deck.h.service.start_ready_tracks().unwrap();
    assert_eq!(starts_of(&deck), 1);
}

/// 設定のファイルが勝った企画の PR の知らせは、同じ Issue に前の企画の Track が残っていても届く。前の企画の会話には送らない。
#[tokio::test]
async fn the_winning_project_still_hears_about_its_pr() {
    let dir = tempfile::tempdir().unwrap();
    let first = startable(dir.path());
    first.added("app", "me/app").await;
    let pending = CiState::Pending;
    first.load(vec![with_pr(work("app", "me/app", 1), "head", pending)]);
    let track = first.track("app", 1).await.id;
    first.put_in(&track, Column::InProgress, "old").await;
    let old = first.work("app", 1).await;
    first.h.advance(61);
    first.put(&old, SessionState::Idle, None, None);
    first.h.service.advance_merge_queue().unwrap();
    let again = Unused::Shadowed.restart(first, dir.path()).await;
    let works = |ci| {
        let of = |issue| with_pr(work("other", "me/app", issue), "head", ci);
        vec![of(1), of(2)]
    };
    again.load(works(pending));
    let track = again.track("other", 2).await.id;
    again.put_in(&track, Column::InProgress, "new").await;
    let new = again.work("other", 2).await;
    again.h.advance(61);
    again.put(&new, SessionState::Idle, None, None);
    again.h.service.advance_merge_queue().unwrap();
    again.load(works(CiState::Failed));
    for _ in 0..3 {
        again.h.advance(61);
        again.h.service.advance_merge_queue().unwrap();
    }
    let told: Vec<SessionId> = again
        .h
        .runtime
        .calls()
        .into_iter()
        .filter_map(|call| match call {
            RuntimeCall::Send { session, text } if text.contains("CI が落ちました") => {
                Some(session)
            }
            _ => None,
        })
        .collect();
    assert_eq!(told, [new]);
}

/// 同じ PR を前の企画の作業も持ち、書いている会話がなければ、設定のファイルが勝った企画の bot に1回だけ届く。前の企画の
/// Track を、失敗が続いて止めたままでも、採用から外したままでも待たせない（#2394）。
#[tokio::test]
async fn the_bot_of_the_winning_project_hears_about_a_shared_pr() {
    for case in ["作業中", "止めた", "採用から外した"] {
        let stopped = case == "止めた";
        let dir = tempfile::tempdir().unwrap();
        let first = startable(dir.path());
        first.added("app", "me/app").await;
        first.bot("app").await;
        let shared = |name, ci| with_pr(work(name, "me/app", 1), "head", ci);
        first.load(vec![shared("app", CiState::Pending)]);
        let track = first.track("app", 1).await.id;
        first.put_in(&track, Column::InProgress, "old").await;
        let old = first.work("app", 1).await;
        first.put(&old, SessionState::Idle, None, None);
        for _ in 0..if stopped { 3 } else { 0 } {
            first.h.emit(vec![super::leftovers::turn_finished(
                &old,
                true,
                "error_during_execution",
            )]);
        }
        first.h.advance(61);
        first.h.service.start_ready_tracks().unwrap();
        assert_eq!(first.state().await.attention.len(), usize::from(stopped));
        first.h.service.advance_merge_queue().unwrap();
        if case == "採用から外した" {
            first.put_in(&track, Column::Idea, "away").await;
        }
        let again = Unused::Shadowed.restart(first, dir.path()).await;
        again.bot("other").await;
        again.load(vec![shared("other", CiState::Pending)]);
        again.h.advance(61);
        again.h.service.advance_merge_queue().unwrap();
        let failed =
            ["app", "other"].map(|name| DeckEvent::WorkUpdated(shared(name, CiState::Failed)));
        again.h.emit(failed.into());
        for _ in 0..3 {
            again.h.advance(61);
            again.h.service.advance_merge_queue().unwrap();
            again.h.service.tick_coordinators();
        }
        let said = again.said().into_iter();
        let told = said.filter(|text| text.contains("CI が落ちました")).count();
        assert_eq!(told, 1, "{case}");
    }
}

/// 企画 `app` の bot に話す。bot の会話を返す。
async fn say(deck: &Deck, text: &str) -> SessionId {
    let body = json!({"text": text, "idempotency_key": text});
    let path = "/v2/coordinators/project-app/messages";
    let sent: Value = read(deck.post(path, &body).await).await;
    SessionId(sent["session"].as_str().unwrap().into())
}

/// bot のターンを始めるか、終える。
fn turn(deck: &Deck, bot: &SessionId, state: SessionState) {
    if state == SessionState::Idle {
        deck.h.emit(vec![finished(bot, "bot", false)]);
    }
    deck.h.owned_state(bot, state, SessionRole::Coordinator);
}

fn heard(deck: &Deck, what: &str) -> usize {
    deck.said()
        .iter()
        .filter(|text| text.contains(what))
        .count()
}

/// 読めない間も、利用者の答えは bot に届く。bot がターンの途中なら、終わってから渡す。その前に Deck を起動し直しても届く。
#[tokio::test]
async fn answers_reach_the_bot_while_the_file_is_unreadable() {
    for restarts in [false, true] {
        answer_arrives(restarts).await;
    }
}

async fn answer_arrives(restarts: bool) {
    let dir = tempfile::tempdir().unwrap();
    let first = startable(dir.path());
    first.added("app", "me/app").await;
    first.fetch();
    first.bot("app").await;
    let bot = mcp_router(first.h.service.clone());
    let question = json!({"question": "どちら", "options": ["甲", "乙"], "recommended": 0});
    let (failed, text) = tool(&bot, "project-app", "ask_user", question).await;
    assert!(!failed, "{text}");
    drop((bot, first));
    break_file(dir.path());
    let mut again = startable(dir.path());
    let bot = say(&again, "はじめ").await;
    turn(&again, &bot, SessionState::Working);
    let ask = again.state().await.attention.remove(0).id;
    let choice = json!({"kind": "choice", "data": {"indexes": [1]}});
    let body = json!({"answer": choice, "idempotency_key": "answer"});
    let path = format!("/v2/attention/{ask}/answer");
    let _: AttentionItem = read(again.post(&path, &body).await).await;
    assert_eq!(heard(&again, "選んだもの: 乙"), 0);
    if restarts {
        again.h.service.shutdown();
        drop(again);
        again = startable(dir.path());
    }
    turn(&again, &bot, SessionState::Idle);
    again.h.advance(61);
    again.h.service.tick_coordinators();
    assert_eq!(heard(&again, "選んだもの: 乙"), 1);
}

/// 止める前にためた知らせが残っていても、読めない間の利用者の発言は bot に届く。
#[tokio::test]
async fn messages_reach_the_bot_behind_older_results() {
    let dir = tempfile::tempdir().unwrap();
    let first = startable(dir.path());
    first.added("app", "me/app").await;
    first.fetch();
    first.bot("app").await;
    let bot = say(&first, "はじめ").await;
    turn(&first, &bot, SessionState::Working);
    let mcp = mcp_router(first.h.service.clone());
    let track = first.track("app", 1).await.id;
    first.put_in(&track, Column::Todo, "todo").await;
    let ask = json!({"track": track, "prompt": "実装して"});
    let (failed, text) = tool(&mcp, "project-app", "start_track_session", ask).await;
    assert!(!failed, "{text}");
    let started: Value = serde_json::from_str(&text).unwrap();
    let work = SessionId(started["session"].as_str().unwrap().into());
    first.h.advance(61);
    first.put(&work, SessionState::Working, None, None);
    first.h.service.tick_coordinators();
    first.h.emit(vec![finished(&work, "t", true)]);
    first.put(&work, SessionState::Idle, None, None);
    first.h.service.tick_coordinators();
    first.h.service.shutdown();
    drop((mcp, first));
    break_file(dir.path());
    let again = startable(dir.path());
    let bot = say(&again, "つづき").await;
    for _ in 0..4 {
        turn(&again, &bot, SessionState::Idle);
        again.h.advance(120);
        again.h.service.tick_coordinators();
    }
    assert_eq!(heard(&again, "つづき"), 1);
}
