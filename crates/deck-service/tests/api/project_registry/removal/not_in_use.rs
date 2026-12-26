//! 今使っていない企画：`projects.json` を読めない間の企画、設定のファイルに負けた企画、設定のファイルから消した企画。
//! 外した企画と同じに、作業を始めない（#2164）。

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
    assert!(refused.contains("設定のファイルにも"), "{refused}");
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
