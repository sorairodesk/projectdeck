//! 判断待ちの段階で、Deck が自分で始める作業を止める（#783）。`enforce` を選んだ企画だけに効く。
//!
//! 上限は既定の10件。段階は L2 が2件から（0件で解除）、L3 が10件から（8件で解除）。

use deck_service::Principal;

use crate::common::*;
use crate::limit_move as moves;
use crate::limit_resume::{start_issue, two_issues};
use crate::overnight::night_until;
use crate::start_cap::{approved, auto, cap, priority};
use crate::start_queue::*;

fn project() -> ProjectId {
    ProjectId("p".into())
}

fn policy(h: &Harness, mode: Mode, k: &str) {
    let mut request = SetPressurePolicyRequest::new(mode, k);
    request.confirmed_hold_limit = Patch::Value(10);
    request.l2_trigger = Patch::Value(2);
    request.l2_release_below_or_at = Patch::Value(0);
    request.l3_release_below_or_at = Patch::Value(8);
    h.service
        .set_pressure_policy(&Principal::human("local"), &project(), Some("*"), request)
        .unwrap();
}

/// 企画の作業の判断待ちを、`from` 番目から `to` 番目の手前まで開く。
fn ask(h: &Harness, from: usize, to: usize) {
    let items = (from..to).map(|n| {
        let mut item = attention(&format!("press{n}"), AttentionKind::Decision);
        item.work = Some(work_ref(1));
        DeckEvent::AttentionOpened(item)
    });
    h.emit(items.collect());
}

fn settle(h: &Harness, from: usize, to: usize) {
    let resolved = (from..to).map(|n| {
        DeckEvent::AttentionResolved(AttentionResolved {
            id: AttentionId(format!("press{n}")),
            status: AttentionStatus::Dismissed,
            answer: None,
            resolved_at: h.clock.now(),
            resolution: None,
        })
    });
    h.emit(resolved.collect());
}

/// 段の入った時刻を保存する見回りと、待っている作業の見回り。
fn look(h: &Harness) {
    h.service.notify_todo_tracks().unwrap();
    h.service.start_ready_tracks().unwrap();
}

fn begun(h: &Harness, issue: u32) -> usize {
    starts(h, &format!("#{issue} を実装する")).len()
}

/// bot の頼みは、L2 で P3・P4 だけを順番待ちにする。優先度のないものと P2 以上は始める。減れば、頼んだとおりに始まる。
#[tokio::test]
async fn low_priority_requests_wait_while_the_project_has_many_questions() {
    let (h, app) = open_house(false, Some(ROOMY)).await;
    policy(&h, Mode::Enforce, "on");
    priority(&h, 10, Priority::P3).await;
    priority(&h, 11, Priority::P4).await;
    priority(&h, 12, Priority::P2).await;
    ask(&h, 0, 2);

    for issue in [10, 11] {
        let held = start(&h, &app, issue).await;
        assert_eq!(held["status"], "waiting", "{held}");
        assert_eq!(held["reason"], "attention", "{held}");
        let message = held["message"].as_str().unwrap();
        assert!(message.contains("優先度の低い作業（P3・P4）"), "{message}");
        let label = badge(&h, issue).await.unwrap();
        assert!(label.contains("判断待ちが多い"), "{label}");
    }
    for issue in [12, 13] {
        started_session(&start(&h, &app, issue).await);
    }
    look(&h);
    assert_eq!((begun(&h, 10), begun(&h, 11)), (0, 0));

    // 発火値を下回っても、解除値まで減るまでは待つ。
    settle(&h, 0, 1);
    look(&h);
    assert_eq!((begun(&h, 10), begun(&h, 11)), (0, 0));
    settle(&h, 1, 2);
    look(&h);
    assert_eq!((begun(&h, 10), begun(&h, 11)), (1, 1));
}

/// 既定（設定なし）と observe では、今までどおり始める。
#[tokio::test]
async fn nothing_waits_unless_the_project_enforces_its_stages() {
    for observed in [false, true] {
        let (h, app) = open_house(false, Some(ROOMY)).await;
        if observed {
            policy(&h, Mode::Observe, "watch");
        }
        priority(&h, 10, Priority::P4).await;
        auto(&h, 11, "11 の続き").await;
        priority(&h, 11, Priority::P4).await;
        ask(&h, 0, 9);
        started_session(&start(&h, &app, 10).await);
        look(&h);
        assert_eq!(starts(&h, "11 の続き").len(), 1);
    }
}

/// L3 は、優先度によらず全部を止める。上限を下回っても、解除値まで減るまで続く。
#[tokio::test]
async fn every_start_waits_at_the_top_stage_until_the_release_count() {
    let (h, app) = open_house(false, Some(ROOMY)).await;
    policy(&h, Mode::Enforce, "on");
    priority(&h, 10, Priority::P1).await;
    auto(&h, 12, "12 の続き").await;
    ask(&h, 0, 10);
    look(&h);
    for issue in [10, 11] {
        let held = start(&h, &app, issue).await;
        assert_eq!(held["reason"], "attention", "{held}");
        assert!(
            held["message"].as_str().unwrap().contains("新しい作業"),
            "{held}"
        );
    }
    settle(&h, 0, 1);
    look(&h);
    let all = |h: &Harness| (begun(h, 10), begun(h, 11), starts(h, "12 の続き").len());
    assert_eq!(all(&h), (0, 0, 0), "9件では、まだ戻さない");
    settle(&h, 1, 2);
    // 1回の見回りで始めるのは2件まで。
    look(&h);
    look(&h);
    assert_eq!(all(&h), (1, 1, 1));
}

/// 前の Track を待っていた自動の開始も、L2 で P3 を待たせ、P2 と優先度のないものは始める。
#[tokio::test]
async fn automatic_starts_follow_the_stage() {
    let (h, _app) = open_house(false, Some(ROOMY)).await;
    policy(&h, Mode::Enforce, "on");
    for (issue, level) in [
        (10, Some(Priority::P3)),
        (11, Some(Priority::P2)),
        (12, None),
    ] {
        auto(&h, issue, &format!("{issue} の続き")).await;
        if let Some(level) = level {
            priority(&h, issue, level).await;
        }
    }
    ask(&h, 0, 2);
    look(&h);
    let count = |issue: u32| starts(&h, &format!("{issue} の続き")).len();
    assert_eq!([10, 11, 12].map(count), [0, 1, 1]);
    let track = card_of(&h.state().await, 10).track;
    assert_eq!(
        track.auto_start.unwrap().started,
        None,
        "失敗として終わらせない"
    );
    // observe に戻せば、判断待ちが残っていても次の見回りで始まる。
    policy(&h, Mode::Observe, "off");
    look(&h);
    assert_eq!(count(10), 1);
}

/// ホストの空きを待っていた作業も、番が来たときに段階を見る。
#[tokio::test]
async fn work_already_in_line_waits_when_its_turn_comes() {
    let (h, app) = one_slot(None).await;
    policy(&h, Mode::Enforce, "on");
    priority(&h, 2, Priority::P3).await;
    let first = started_session(&start(&h, &app, 1).await);
    put_state(&h, &first, SessionState::Working);
    assert_eq!(start(&h, &app, 2).await["reason"], "host");
    ask(&h, 0, 2);
    put_state(&h, &first, SessionState::Idle);
    look(&h);
    assert_eq!(begun(&h, 2), 0);
    let label = badge(&h, 2).await.unwrap();
    assert!(label.contains("判断待ちが多い"), "{label}");
    settle(&h, 0, 2);
    look(&h);
    assert_eq!(begun(&h, 2), 1);
}

/// 利用者が画面から始める作業と、その場で許可した bot の頼みは、L3 でも止めない。
#[tokio::test]
async fn what_the_user_starts_is_not_held() {
    let (h, app) = open_house(false, Some(ROOMY)).await;
    policy(&h, Mode::Enforce, "on");
    set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Manual, "ask").await;
    let request = start(&h, &app, 10).await;
    let id = AttentionId(request["attention"].as_str().unwrap().into());
    ask(&h, 0, 10);
    look(&h);
    let by_user = StartSessionRequest {
        target: BindingTarget::Work(work_ref(11)),
        ..start_request(SessionRole::Work, "by-user")
    };
    assert!(h.post("/v2/sessions", &by_user).await.status().is_success());
    assert_eq!(begun(&h, 10), 0);
    assert!(answer(&h, &id, allow(), "yes").await.status().is_success());
    assert_eq!(begun(&h, 10), 1);
}

/// 枠切れで止まった会話の続きは、新しい作業ではないので、段階では止めない。
#[tokio::test]
async fn work_stopped_by_a_usage_limit_goes_on() {
    let (h, app) = moves::deck(moves::TEAM_FIRST).await;
    policy(&h, Mode::Enforce, "on");
    priority(&h, 1, Priority::P3).await;
    let first = moves::started(&h, &app, 1, "opus").await;
    ask(&h, 0, 2);
    moves::stop_by_limit(&h, &first, "t1");
    moves::look(&h);
    assert_eq!(moves::starts(&h).len(), 2, "次のアカウントで続ける");
}

fn noticed(h: &Harness) -> usize {
    moves::told(h, "［Deck からの Todo の知らせ］")
}

/// 時計を `minutes` 分進めてから、知らせ・自動の開始・止まりの見張りを回す。
fn patrol(h: &Harness, minutes: i64) {
    h.advance(minutes * 60);
    look(h);
    h.service.tick_coordinators();
    h.service.watch_stalls().unwrap();
}

async fn low_priority_project() -> Harness {
    let (h, _app) = one_slot(None).await;
    policy(&h, Mode::Enforce, "on");
    for issue in [1, 2] {
        priority(&h, issue, Priority::P3).await;
    }
    h
}

/// 止める Track は bot に知らせず、減れば知らせる。優先度の違う Track は、いつもどおり知らせる。
#[tokio::test]
async fn held_todo_tracks_are_not_noticed() {
    let h = low_priority_project().await;
    ask(&h, 0, 2);
    patrol(&h, 0);
    patrol(&h, 31);
    assert_eq!(noticed(&h), 0);
    priority(&h, 2, Priority::P1).await;
    patrol(&h, 1);
    assert_eq!(noticed(&h), 1);
    assert_eq!(moves::told(&h, "Track が 1 件あります"), 1);
    settle(&h, 0, 2);
    patrol(&h, 11);
    assert_eq!(noticed(&h), 2);
}

/// 知らせ直したあとで止めた Track は、待っている間は、始まらないと利用者に知らせない。
#[tokio::test]
async fn held_todo_tracks_are_not_reported_as_stalled() {
    let h = low_priority_project().await;
    patrol(&h, 0);
    patrol(&h, 31);
    patrol(&h, 1);
    assert_eq!(noticed(&h), 2, "始まらないので、1回だけ知らせ直す");
    let stalled = async |h: &Harness| {
        let open = h.state().await.attention;
        open.iter()
            .filter(|a| a.id.0.starts_with("stall:todo"))
            .count()
    };
    ask(&h, 0, 2);
    patrol(&h, 31);
    patrol(&h, 31);
    assert_eq!(stalled(&h).await, 0);
    settle(&h, 0, 2);
    patrol(&h, 6);
    assert_eq!(stalled(&h).await, 1, "止めていなければ知らせる");
}

/// 始まらない Todo の知らせは、段の件数に入れない。入れると、その知らせで段が上がったまま、始まらないので閉じない。
#[tokio::test]
async fn the_notice_of_unstarted_todo_tracks_does_not_keep_the_stage_up() {
    let (h, app) = one_slot(None).await;
    policy(&h, Mode::Enforce, "on");
    for issue in [1, 2] {
        priority(&h, issue, Priority::P3).await;
    }
    for minutes in [0, 31, 1, 31, 31] {
        patrol(&h, minutes);
    }
    let open = h.state().await.attention;
    assert_eq!(open.len(), 1, "{open:?}");
    assert!(open[0].id.0.starts_with("stall:todo"), "{}", open[0].id);
    let counts = |h: &Harness| {
        let p = h
            .service
            .attention_pressure(&Principal::human("local"), &project())
            .unwrap();
        (
            p.metrics.open_count.value,
            p.metrics.admission_count.value,
            p.active_stage,
        )
    };
    ask(&h, 0, 1);
    patrol(&h, 1);
    assert_eq!(counts(&h), (Some(2), Some(1), Stage::L0));
    ask(&h, 1, 2);
    patrol(&h, 1);
    assert_eq!(counts(&h), (Some(3), Some(2), Stage::L2));
    assert_eq!(start(&h, &app, 1).await["reason"], "attention");
    settle(&h, 0, 2);
    patrol(&h, 1);
    assert_eq!(counts(&h), (Some(1), Some(0), Stage::L0));
    assert_eq!(begun(&h, 1), 1);
}

/// P3 のリファクタが予約した区画を、止めない優先度の作業が待っていれば、リファクタも始める。待つのも P4 なら、どちらも待つ。
#[tokio::test]
async fn low_priority_work_that_higher_priority_work_waits_for_is_not_held() {
    for (behind, goes_on) in [
        (Some(Priority::P1), true),
        (None, true),
        (Some(Priority::P4), false),
    ] {
        let (h, app) = open_house(false, Some(ROOMY)).await;
        policy(&h, Mode::Enforce, "on");
        let mut refactor = card_of(&h.state().await, 10).track;
        refactor.tags.push(Tag("refactor".into()));
        refactor.lanes = vec!["tracks".into()];
        refactor.priority = Some(Priority::P3);
        refactor.auto_start = Some(AutoStart {
            prompt: Some("区画を直す".into()),
            started: None,
        });
        let mut work = card_of(&h.state().await, 11).track;
        work.lanes = vec!["tracks".into()];
        work.priority = behind;
        h.emit([refactor, work].map(DeckEvent::TrackUpdated).into());
        ask(&h, 0, 2);
        look(&h);
        assert_eq!(starts(&h, "区画を直す").len(), 0, "だれも待っていない");

        let held = start(&h, &app, 11).await;
        assert_eq!(held["status"], "waiting", "{held}");
        assert_eq!(held["holders"][0]["lane"], "tracks", "{held}");
        look(&h);
        let begun = starts(&h, "区画を直す").len();
        assert_eq!(begun, usize::from(goes_on), "{behind:?}");
    }
}

/// 優先度・区画・列・前の Track の Issue。
type Placed = (Option<Priority>, &'static str, Column, Option<u32>);

/// 企画 p の #10 から作った順の、自動で始める Track（優先度・区画・列・前の Track の Issue）を置く。Issue のラベルから作った
/// リファクタと同じ形にする。
async fn line_up(h: &Harness, tracks: &[Placed]) {
    let state = h.state().await;
    let place = |(n, line): (u32, &Placed)| {
        let (priority, lane, column, after) = line;
        let mut track = card_of(&state, 10 + n).track;
        track.created_at = at(T0 + i64::from(n));
        track.priority = *priority;
        track.column = *column;
        track.tags.push(Tag("refactor".into()));
        track.lanes = vec![(*lane).into()];
        track.after = after
            .iter()
            .map(|issue| card_of(&state, *issue).track.id)
            .collect();
        track.auto_start = Some(AutoStart {
            prompt: Some(format!("{} を直す", 10 + n)),
            started: None,
        });
        DeckEvent::TrackUpdated(track)
    };
    h.emit((0..).zip(tracks).map(place).collect());
}

/// 後ろで待つ作業は、区画の空き待ちと、いくつか先の前の Track もたどって見る。始まらない作業（採用していない、終わった）が
/// 待っているだけなら、止めたままにする。
#[tokio::test]
async fn the_first_of_a_line_starts_only_for_work_that_can_go_on() {
    const LOW: Option<Priority> = Some(Priority::P3);
    const HIGH: Option<Priority> = Some(Priority::P1);
    use Column::{Done, Idea, Todo};
    for (case, line, goes_on) in [
        (
            "同じ区画のリファクタが2つ",
            vec![(LOW, "a", Todo, None), (HIGH, "a", Todo, None)],
            true,
        ),
        (
            "いくつか先で待っている",
            vec![
                (LOW, "a", Todo, None),
                (LOW, "b", Todo, Some(10)),
                (HIGH, "c", Todo, Some(11)),
            ],
            true,
        ),
        (
            "間の作業を採用していない",
            vec![
                (LOW, "a", Todo, None),
                (LOW, "b", Idea, Some(10)),
                (HIGH, "c", Todo, Some(11)),
            ],
            false,
        ),
        (
            "待つ作業を採用していない",
            vec![(LOW, "a", Todo, None), (HIGH, "b", Idea, Some(10))],
            false,
        ),
        (
            "待つ作業が終わっている",
            vec![(LOW, "a", Todo, None), (HIGH, "b", Done, Some(10))],
            false,
        ),
    ] {
        let (h, _app) = open_house(false, Some(ROOMY)).await;
        policy(&h, Mode::Enforce, "on");
        ask(&h, 0, 2);
        line_up(&h, &line).await;
        look(&h);
        assert_eq!(
            starts(&h, "10 を直す").len(),
            usize::from(goes_on),
            "{case}"
        );
    }
}

/// 自動の開始を付けていない作業でも、利用者が P3 の後ろに置いていれば、P3 を始める（その作業か PR が、P3 の終わりを待つ）。
#[tokio::test]
async fn low_priority_work_starts_for_work_placed_after_it_without_an_automatic_start() {
    let (h, _app) = open_house(false, Some(ROOMY)).await;
    policy(&h, Mode::Enforce, "on");
    ask(&h, 0, 2);
    let todo = |priority, lane, after| (Some(priority), lane, Column::Todo, after);
    let line = [
        todo(Priority::P3, "a", None),
        todo(Priority::P1, "b", Some(10)),
    ];
    line_up(&h, &line).await;
    let mut work = card_of(&h.state().await, 11).track;
    work.auto_start = None;
    h.emit(vec![DeckEvent::TrackUpdated(work)]);
    look(&h);
    assert_eq!(starts(&h, "10 を直す").len(), 1);
}

/// 利用者が1件だけ許可した Idea の作業が区画を待っているときも、予約した P3 を始める。
#[tokio::test]
async fn low_priority_work_starts_for_an_approved_request_that_waits_for_its_lane() {
    let (h, app) = open_house(false, Some(ROOMY)).await;
    policy(&h, Mode::Enforce, "on");
    line_up(&h, &[(Some(Priority::P3), "a", Column::Todo, None)]).await;
    let mut work = card_of(&h.state().await, 11).track;
    work.lanes = vec!["a".into()];
    work.column = Column::Idea;
    work.priority = Some(Priority::P1);
    h.emit(vec![DeckEvent::TrackUpdated(work)]);
    ask(&h, 0, 2);
    look(&h);
    assert_eq!(starts(&h, "10 を直す").len(), 0);
    approved(&h, &app, 11).await;
    look(&h);
    assert_eq!(starts(&h, "10 を直す").len(), 1);
}

/// 自動で始めない設定（上限0件）の企画では、段階で待たせた頼みにも、待っても始まらないと返す。
#[tokio::test]
async fn a_held_request_of_a_project_that_never_starts_says_so() {
    let (h, app) = open_house(false, Some(ROOMY)).await;
    policy(&h, Mode::Enforce, "on");
    cap(&h, 0);
    priority(&h, 10, Priority::P3).await;
    ask(&h, 0, 2);
    let held = start(&h, &app, 10).await;
    assert_eq!(held["reason"], "attention", "{held}");
    let message = held["message"].as_str().unwrap();
    assert!(message.contains("待っても始まらない"), "{message}");
}

/// L3 で止めたことを知らせる文は、上限ではなく、解除する件数を書く。
#[tokio::test]
async fn the_hold_notice_names_the_release_count() {
    let (h, _app) = one_slot(None).await;
    policy(&h, Mode::Enforce, "on");
    ask(&h, 0, 10);
    patrol(&h, 0);
    assert_eq!(moves::told(&h, "8 件以下になれば"), 1);
}

/// 同じ Track の別の Issue の頼みを段階で止めるとき、枠切れで止まった会話の続きを、列から外さない。
#[tokio::test]
async fn a_held_request_does_not_push_out_work_stopped_by_a_usage_limit() {
    let (h, app) = moves::deck(moves::TEAM_FIRST).await;
    policy(&h, Mode::Enforce, "on");
    let track = two_issues(&h).await;
    priority(&h, 1, Priority::P3).await;
    let done = start_issue(&app, &track, 1, "opus").await;
    let first = SessionId(done["session"].as_str().unwrap().into());
    moves::stop_by_limit(&h, &first, "t1");
    assert!(h.service.limit_moved(&first));
    ask(&h, 0, 2);
    let arguments = serde_json::json!({
        "track": track, "repo": "o/r", "issue": 3, "model": "opus", "prompt": "#3 を実装する",
    });
    let (is_error, text) = tool(&app, "project-p", "start_track_session", arguments).await;
    assert!(is_error, "{text}");
    assert!(text.contains("順番待ちにも入れていない"), "{text}");
    assert!(h.service.limit_moved(&first));
    moves::look(&h);
    assert_eq!(moves::starts(&h).len(), 2, "次のアカウントで続ける");
}

/// おやすみモードで Deck が許可した bot の頼みは、利用者の許可とは違い、段階で待たせる。
#[tokio::test]
async fn a_request_allowed_at_night_by_deck_is_held() {
    let (h, app) = open_house(false, Some(ROOMY)).await;
    policy(&h, Mode::Enforce, "on");
    set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Manual, "ask").await;
    let request = start(&h, &app, 10).await;
    let asked = AttentionId(request["attention"].as_str().unwrap().into());
    ask(&h, 0, 10);
    night_until(&h, h.clock.now().unix_secs() + 8 * 3_600);
    h.advance(60);
    look(&h);
    let open = h.state().await.attention;
    assert!(open.iter().all(|a| a.id != asked), "Deck が許可した");
    assert_eq!(begun(&h, 10), 0);
    let label = badge(&h, 10).await.unwrap();
    assert!(label.contains("判断待ちが多い"), "{label}");
}

/// 前の版が上限を変えた企画は、利用者が確かめ直すまで observe と同じに動く。見回りが保存する前の頼みも止めない。
#[tokio::test]
async fn a_limit_changed_by_an_older_version_stops_holding_before_the_patrol_saves_it() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let open = async || {
        let store = SqliteStore::open(location.clone()).unwrap();
        let devices = Devices::in_memory(Vec::new()).serving(HostId("server".into()), Vec::new());
        let (h, app) = open_queue_in(store, devices, None).await;
        monitor(&h, ROOMY);
        (h, app)
    };
    {
        let (h, app) = open().await;
        policy(&h, Mode::Enforce, "on");
        for issue in [1, 2] {
            priority(&h, issue, Priority::P3).await;
        }
        ask(&h, 0, 2);
        assert_eq!(start(&h, &app, 1).await["reason"], "attention");
    }
    crate::pressure::older_version_sets_hold_limit(&location, 6);
    let (h, app) = open().await;
    started_session(&start(&h, &app, 2).await);
}
