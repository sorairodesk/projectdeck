//! 企画ごとの上限と、始めるのを待っている作業の並び・わけ・記録（#484）。

use std::collections::BTreeSet;

use deck_agent::{LimitSignal, LoginState, RateLimitKind};
use serde_json::{Value, json};

use crate::common::*;
use crate::start_queue::*;

/// 企画 `p` の上限を `max` にする。
pub(crate) fn cap(h: &Harness, max: u32) {
    let text = json!({ "projects": [{ "project": "p", "max_running": max }] });
    std::fs::write(h.home.path().join("start-policy.json"), text.to_string()).unwrap();
}

fn log(h: &Harness) -> Vec<Value> {
    let text = std::fs::read_to_string(h.home.path().join("start-log.jsonl")).unwrap_or_default();
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

pub(crate) async fn stats(h: &Harness) -> StartStats {
    read(h.get(START_STATS_PATH).await).await
}

pub(crate) async fn priority(h: &Harness, issue: u32, priority: Priority) {
    let mut track = card_of(&h.state().await, issue).track;
    track.priority = Some(priority);
    h.emit(vec![DeckEvent::TrackUpdated(track)]);
}

async fn begin(h: &Harness, app: &Router, issue: u32) -> String {
    let id = started_session(&start(h, app, issue).await);
    put_state(h, &id, SessionState::Working);
    id
}

/// もう終わった Track の後ろに置き、自動で始める設定にする。
pub(crate) async fn auto(h: &Harness, issue: u32, prompt: &str) {
    let create = CreateTrackRequest {
        column: Column::Done,
        ..new_track("先に終わるもの", vec![], &format!("before-{issue}"))
    };
    let before: Track = read(h.post("/v2/tracks", &create).await).await;
    let after = SetTrackAfterRequest {
        after: vec![before.id],
        auto_start: true,
        prompt: Some(prompt.into()),
        idempotency_key: key(&format!("after-{issue}")),
    };
    let path = format!("/v2/tracks/{}/after", track_id(h, issue).await);
    let _: Track = read(h.post(&path, &after).await).await;
}

/// 上限2の企画に3件を頼むと、3件目は待ち、わけがカードと集計と記録に出る。1件の手が空けば始まる。
#[tokio::test]
async fn work_over_the_project_cap_waits_and_says_why() {
    let (h, app) = open_house(false, Some(ROOMY)).await;
    cap(&h, 2);
    let first = begin(&h, &app, 10).await;
    begin(&h, &app, 11).await;
    let held = start(&h, &app, 12).await;
    assert_eq!(held["status"], "waiting", "{held}");
    assert_eq!(held["reason"], "project_cap", "{held}");
    let label = badge(&h, 12).await.unwrap();
    assert!(label.contains("この企画の上限（2件）"), "{label}");
    let (_, text) = tool(&app, "project-p", "deck_state", json!({})).await;
    assert!(text.contains(r#""start_wait":"project_cap""#), "{text}");

    // 何回見回っても、変わらなければ記録も版も増えない。
    h.advance(120);
    let rev = h.state().await.rev;
    for _ in 0..10 {
        h.service.start_ready_tracks().unwrap();
    }
    assert_eq!(h.state().await.rev, rev);
    assert!(starts(&h, "#12 を実装する").is_empty());
    let shown = stats(&h).await;
    let project = &shown.projects[0];
    assert_eq!((project.max_running, project.running), (Some(2), 2));
    assert_eq!((project.started, project.waited), (2, 0));
    let [waiting] = shown.waiting.as_slice() else {
        panic!("{shown:?}");
    };
    assert_eq!(
        (waiting.reason, waiting.place),
        (StartWait::ProjectCap, Some(1))
    );
    let lines = log(&h);
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert_eq!(lines[2]["kind"], "waited");
    assert_eq!(
        (&lines[2]["running"], &lines[2]["max_running"]),
        (&json!(2), &json!(2))
    );
    assert!(!lines.iter().any(|l| l.to_string().contains("を実装する")));

    // 上限を変えれば、カードの数も変わる。
    cap(&h, 1);
    h.service.start_ready_tracks().unwrap();
    assert!(h.state().await.rev > rev);
    assert!(badge(&h, 12).await.unwrap().contains("（1件）"));
    cap(&h, 2);
    put_state(&h, &first, SessionState::Idle);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h, "#12 を実装する").len(), 1);
    assert_eq!(badge(&h, 12).await, None);
    let lines = log(&h);
    let last = lines.last().unwrap();
    assert_eq!(
        (&last["kind"], &last["via"]),
        (&json!("started"), &json!("bot"))
    );
    assert_eq!(last["waited"]["project_cap"], 120);
    let project = &stats(&h).await.projects[0];
    assert_eq!((project.started, project.waited), (3, 1));
}

/// 設定がなければ上限はない。0 なら自動では始めない。利用者が画面から始めるものは止めず、数に入る。
#[tokio::test]
async fn only_automatic_starts_are_held() {
    let (h, app) = open_house(false, Some(ROOMY)).await;
    for issue in 10..13 {
        begin(&h, &app, issue).await;
    }
    cap(&h, 0);
    let held = start(&h, &app, 13).await;
    assert_eq!(held["reason"], "project_cap", "{held}");
    let label = badge(&h, 13).await.unwrap();
    assert!(label.contains("自動で始めない"), "{label}");
    let request = StartSessionRequest {
        target: BindingTarget::Work(work_ref(14)),
        ..start_request(SessionRole::Work, "by-user")
    };
    assert!(h.post("/v2/sessions", &request).await.status().is_success());
    assert_eq!(stats(&h).await.projects[0].running, 4);
}

/// 自動の開始と bot の頼みは、1つの並びで、優先度・作った時刻の順に始まる。空いた直後に届いた頼みも追い越さない。
#[tokio::test]
async fn one_line_in_priority_order() {
    let (h, app) = open_house(false, Some(ROOMY)).await;
    cap(&h, 1);
    let first = begin(&h, &app, 10).await;
    assert_eq!(start(&h, &app, 11).await["status"], "waiting");
    assert_eq!(start(&h, &app, 12).await["status"], "waiting");
    auto(&h, 13, "13 の続き").await;
    priority(&h, 13, Priority::P1).await;
    priority(&h, 12, Priority::P2).await;
    priority(&h, 11, Priority::P3).await;
    h.service.start_ready_tracks().unwrap();
    let auto_started = |issue| {
        let h = &h;
        async move {
            card_of(&h.state().await, issue)
                .track
                .auto_start
                .unwrap()
                .started
        }
    };
    assert_eq!(auto_started(13).await, None, "失敗として終わらせない");
    let label = badge(&h, 13).await.unwrap();
    assert!(label.contains("この企画の上限"), "{label}");
    let order: Vec<_> = stats(&h)
        .await
        .waiting
        .into_iter()
        .map(|w| w.place)
        .collect();
    assert_eq!(order, [Some(1), Some(2), Some(3)]);

    h.advance(120);
    put_state(&h, &first, SessionState::Idle);
    let late = start(&h, &app, 14).await;
    assert_eq!(late["reason"], "project_cap", "追い越さない: {late}");
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h, "13 の続き").len(), 1);
    assert!(starts(&h, "を実装する").len() == 1, "上限は1件");
    let session = auto_started(13).await.unwrap().session.unwrap();
    let via = |h: &Harness| log(h).last().unwrap()["via"].clone();
    assert_eq!(via(&h), "auto");

    for (issue, before) in [(12, session.0), (11, "".into())] {
        h.advance(120);
        let ended = match before.is_empty() {
            false => before,
            true => {
                let spec = starts(&h, "#12 を実装する").pop().unwrap();
                spec.session_id.unwrap().0
            }
        };
        put_state(&h, &ended, SessionState::Idle);
        h.service.start_ready_tracks().unwrap();
        let text = format!("#{issue} を実装する");
        assert_eq!(starts(&h, &text).len(), 1, "{issue}");
    }
}

/// 待ちをやめたら、わけを記録に1行残す。
#[tokio::test]
async fn a_dropped_wait_is_logged_with_its_reason() {
    let (h, app) = open_house(false, Some(ROOMY)).await;
    cap(&h, 1);
    begin(&h, &app, 10).await;
    for issue in [11, 12] {
        assert_eq!(start(&h, &app, issue).await["status"], "waiting");
    }
    auto(&h, 13, "13 の続き").await;
    h.service.start_ready_tracks().unwrap();
    for (issue, column) in [(11, Column::Idea), (12, Column::Done)] {
        move_to(&h, issue, column, &format!("out-{issue}")).await;
    }
    let mut track = card_of(&h.state().await, 13).track;
    track.auto_start = None;
    h.emit(vec![DeckEvent::TrackUpdated(track)]);
    h.advance(30);
    h.service.start_ready_tracks().unwrap();
    h.service.start_ready_tracks().unwrap();
    let mut dropped: Vec<_> = log(&h)
        .into_iter()
        .filter(|line| line["kind"] == "dropped")
        .map(|line| {
            (
                line["reason"].clone(),
                line["waited"]["project_cap"].clone(),
            )
        })
        .collect();
    dropped.sort_by_key(|(reason, _)| reason.to_string());
    let expected = ["cancelled", "done", "unadopted"].map(|reason| (json!(reason), json!(30)));
    assert_eq!(dropped, expected);
    assert!(stats(&h).await.waiting.is_empty());
}

/// 採用していない作業でも、利用者が1件ずつ許可したものは、区画が空いたら始まる。Todo に上げてから戻すと始まらない。
#[tokio::test]
async fn an_approved_start_waits_for_the_lane_without_being_adopted() {
    for withdrawn in [false, true] {
        let (h, app) = one_slot(None).await;
        let first = started_session(&start(&h, &app, 1).await);
        put_state(&h, &first, SessionState::Idle);
        for issue in [1, 2] {
            let mut track = card_of(&h.state().await, issue).track;
            track.lanes = vec!["tracks".into()];
            if issue == 2 {
                track.column = Column::Idea;
            }
            h.emit(vec![DeckEvent::TrackUpdated(track)]);
        }
        let asked = start(&h, &app, 2).await;
        let id = AttentionId(asked["attention"].as_str().unwrap().into());
        let answered = answer(&h, &id, allow(), "allow").await;
        assert!(answered.status().is_success());
        let auto = card_of(&h.state().await, 2).track.auto_start.unwrap();
        assert_eq!(auto.started, None);
        h.service.start_ready_tracks().unwrap();
        let label = badge(&h, 2).await.unwrap();
        assert!(
            label.contains("自動で開始") && !label.contains("Todo"),
            "{label}"
        );

        let to = |column, k: &str| UpdateTrackRequest {
            column: Some(column),
            ..track_change(k)
        };
        let two = format!("/v2/tracks/{}", track_id(&h, 2).await);
        if withdrawn {
            for (column, k) in [(Column::Todo, "up"), (Column::Idea, "down")] {
                let _: Track = read(h.post(&two, &to(column, k)).await).await;
                h.service.start_ready_tracks().unwrap();
            }
        }
        let one = format!("/v2/tracks/{}", track_id(&h, 1).await);
        let _: Track = read(h.post(&one, &to(Column::Done, "done")).await).await;
        h.advance(120);
        h.service.start_ready_tracks().unwrap();
        let started = starts(&h, "#2 を実装する").len();
        assert_eq!(started, usize::from(!withdrawn), "取り消した: {withdrawn}");
    }
}

/// 端末に作業フォルダを用意できなくても、自動の開始は1回は待ってやり直す。続けて2回なら失敗として残す（#877）。
#[tokio::test]
async fn an_automatic_start_retries_the_folder_on_a_device() {
    for back in [true, false] {
        let away = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let (h, _app) = open_queue(failing_mac(away.clone(), None)).await;
        let on = SetDeviceAvailableRequest { available: true };
        read::<Device>(h.post("/v2/devices/macbook/available", &on).await).await;
        let set = SetProjectHostsRequest {
            work: Some(WorkHostChoice::Device(HostId("macbook".into()))),
            data: None,
        };
        let _: ProjectHosts = read(h.post("/v2/projects/p/hosts", &set).await).await;
        auto(&h, 1, "1 の続き").await;
        h.service.start_ready_tracks().unwrap();
        let label = badge(&h, 1).await.unwrap();
        assert!(label.contains("作業フォルダを用意できない"), "{label}");
        away.store(!back, Ordering::SeqCst);
        h.advance(60);
        h.service.start_ready_tracks().unwrap();
        let started = async || {
            card_of(&h.state().await, 1)
                .track
                .auto_start
                .unwrap()
                .started
        };
        assert_eq!(started().await, None, "まだやり直さない");
        h.advance(60);
        h.service.start_ready_tracks().unwrap();
        let started = started().await.unwrap();
        assert_eq!(started.session.is_some(), back);
        let last = log(&h).pop().unwrap();
        assert_eq!(last["kind"], if back { "started" } else { "dropped" });
        assert_eq!(last["waited"]["folder"], 120);
    }
}

async fn move_to(h: &Harness, issue: u32, column: Column, k: &str) {
    let update = UpdateTrackRequest {
        column: Some(column),
        ..track_change(k)
    };
    let path = format!("/v2/tracks/{}", track_id(h, issue).await);
    let _: Track = read(h.post(&path, &update).await).await;
}

/// `issue` の開始を頼み、判断待ちで利用者が許可する。
pub(crate) async fn approved(h: &Harness, app: &Router, issue: u32) {
    let ask = |mode, k: &'static str| set_mode(h, DotWriteKind::StartSession, mode, k);
    ask(ApprovalMode::Manual, "ask").await;
    let asked = start(h, app, issue).await;
    let id = AttentionId(asked["attention"].as_str().unwrap().into());
    let answered = answer(h, &id, allow(), "allow").await;
    assert!(answered.status().is_success());
    ask(ApprovalMode::Auto, "auto-again").await;
}

/// 許可したあとで Todo に上げ、Idea に戻して取り消した作業は、見回りがその間に入っていなくても始めない。上限で順番待ちに
/// あるときも、区画を待っているときも同じ。
#[tokio::test]
async fn withdrawing_an_approved_start_between_rounds_stops_it() {
    for lane in [false, true] {
        for looked in [false, true] {
            let (h, app) = open_house(false, Some(ROOMY)).await;
            cap(&h, 1);
            let first = begin(&h, &app, 10).await;
            for issue in [10, 11] {
                let mut track = card_of(&h.state().await, issue).track;
                if lane {
                    track.lanes = vec!["tracks".into()];
                }
                if issue == 11 {
                    track.column = Column::Idea;
                }
                h.emit(vec![DeckEvent::TrackUpdated(track)]);
            }
            approved(&h, &app, 11).await;
            h.service.start_ready_tracks().unwrap();
            move_to(&h, 11, Column::Todo, "up").await;
            if looked {
                h.service.start_ready_tracks().unwrap();
            }
            pause_bot(&h);
            move_to(&h, 11, Column::Idea, "down").await;
            put_state(&h, &first, SessionState::Idle);
            move_to(&h, 10, Column::Done, "done").await;
            h.advance(120);
            resume_bot(&h);
            h.service.start_ready_tracks().unwrap();
            h.service.start_ready_tracks().unwrap();
            assert!(starts(&h, "#11 を実装する").is_empty(), "{lane} {looked}");
        }
    }
}

/// 許可した指示を利用者が書き換えたら、許可は切れる。順番だけを保存し直したときは残る。
#[tokio::test]
async fn an_approval_covers_only_the_instruction_that_was_approved() {
    for changed in [false, true] {
        let (h, app) = open_house(false, Some(ROOMY)).await;
        begin(&h, &app, 10).await;
        for issue in [10, 11] {
            let mut track = card_of(&h.state().await, issue).track;
            track.lanes = vec!["tracks".into()];
            if issue == 11 {
                track.column = Column::Idea;
            }
            h.emit(vec![DeckEvent::TrackUpdated(track)]);
        }
        approved(&h, &app, 11).await;
        let track = card_of(&h.state().await, 11).track;
        let kept = track.auto_start.unwrap().prompt.unwrap();
        let again = SetTrackAfterRequest {
            after: track.after,
            auto_start: true,
            prompt: Some(if changed { "別の指示".into() } else { kept }),
            idempotency_key: key("again"),
        };
        let path = format!("/v2/tracks/{}/after", track.id);
        let _: Track = read(h.post(&path, &again).await).await;
        move_to(&h, 10, Column::Done, "done").await;
        h.advance(120);
        h.service.start_ready_tracks().unwrap();
        let works = h.launched().into_iter();
        let works = works.filter(|spec| spec.role == SessionRole::Work).count();
        assert_eq!(works, 1 + usize::from(!changed), "書き換えた: {changed}");
    }
}

/// 許可の印が付くのは、利用者が答えたときだけ。おやすみモードの答えと、聞かずに通した設定には付けない。
#[tokio::test]
async fn only_the_users_own_answer_is_an_approval() {
    for by in ["user", "night", "settings"] {
        let (h, app) = open_house(false, Some(ROOMY)).await;
        begin(&h, &app, 10).await;
        for issue in [10, 11] {
            let mut track = card_of(&h.state().await, issue).track;
            track.lanes = vec!["tracks".into()];
            h.emit(vec![DeckEvent::TrackUpdated(track)]);
        }
        match by {
            "user" => approved(&h, &app, 11).await,
            "settings" => {
                start(&h, &app, 11).await;
            }
            _ => {
                set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Manual, "ask").await;
                start(&h, &app, 11).await;
                let night = SetOvernightRequest {
                    on: true,
                    until: Timestamp::from_unix_secs(h.clock.now().unix_secs() + 8 * 3600),
                };
                h.service.set_overnight(night).unwrap();
                h.advance(60);
            }
        }
        let auto = card_of(&h.state().await, 11).track.auto_start;
        assert!(auto.is_some(), "{by}: 区画を待っている");
        let kept = std::fs::read_to_string(h.home.path().join("start-waits.json")).unwrap();
        assert_eq!(kept.contains("user_approved"), by == "user", "{by}: {kept}");
    }
}

/// 前の Track を待って自動で始める Track を、bot が「今始めて」と頼んで上限で待つと、その頼みが残って、空けば始まる。
#[tokio::test]
async fn an_ask_newer_than_the_automatic_start_keeps_its_place() {
    let (h, app) = open_house(false, Some(ROOMY)).await;
    cap(&h, 1);
    let first = begin(&h, &app, 10).await;
    let after = SetTrackAfterRequest {
        after: vec![TrackId(track_id(&h, 12).await)],
        auto_start: true,
        prompt: Some("古い指示".into()),
        idempotency_key: key("after"),
    };
    let path = format!("/v2/tracks/{}/after", track_id(&h, 11).await);
    let _: Track = read(h.post(&path, &after).await).await;
    h.service.start_ready_tracks().unwrap();
    assert!(badge(&h, 11).await.unwrap().starts_with("待ち："));

    assert_eq!(start(&h, &app, 11).await["reason"], "project_cap");
    h.service.start_ready_tracks().unwrap();
    let label = badge(&h, 11).await.unwrap();
    assert!(label.contains("この企画の上限"), "{label}");
    // 2つのわけで待っていても、控えは1つ。見回るたびに版と記録が増えない。
    let (rev, lines) = (h.state().await.rev, log(&h).len());
    for _ in 0..3 {
        h.service.start_ready_tracks().unwrap();
    }
    assert_eq!((h.state().await.rev, log(&h).len()), (rev, lines));

    h.advance(120);
    put_state(&h, &first, SessionState::Idle);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h, "#11 を実装する").len(), 1);
    assert!(starts(&h, "古い指示").is_empty());
}

/// 自動の開始の番が来ている Track への新しい頼みは、並んでも、すぐ始まっても、古い指示の代わりになる。
#[tokio::test]
async fn an_ask_replaces_an_automatic_start_whose_turn_has_come() {
    for held in [true, false] {
        let (h, app) = open_house(false, Some(ROOMY)).await;
        cap(&h, 1);
        let first = begin(&h, &app, 10).await;
        auto(&h, 11, "古い指示").await;
        h.service.start_ready_tracks().unwrap();
        if held {
            assert_eq!(start(&h, &app, 11).await["reason"], "project_cap");
        }
        h.advance(120);
        put_state(&h, &first, SessionState::Idle);
        if !held {
            begin(&h, &app, 11).await;
        }
        for _ in 0..3 {
            h.service.start_ready_tracks().unwrap();
            h.service.pump_runtime();
        }
        assert_eq!(starts(&h, "#11 を実装する").len(), 1, "{held}");
        let calls = format!("{:?}", h.runtime.calls());
        assert!(!calls.contains("古い指示"), "{held}: {calls}");
        let auto = card_of(&h.state().await, 11).track.auto_start.unwrap();
        assert!(auto.started.unwrap().session.is_some(), "{held}");
        let started = log(&h).into_iter().filter(|l| l["kind"] == "started");
        assert_eq!(started.count(), 2, "{held}");
    }
}

/// Idea の作業を1件許可して始めたら、採用だけを待っていた自動の開始も済む。Todo に動かしても、古い指示は届かない。
#[tokio::test]
async fn an_approved_start_replaces_an_automatic_start_that_waited_only_for_adoption() {
    let (h, app) = open_house(false, Some(ROOMY)).await;
    auto(&h, 11, "古い指示").await;
    move_to(&h, 11, Column::Idea, "idea").await;
    approved(&h, &app, 11).await;
    assert_eq!(starts(&h, "#11 を実装する").len(), 1);
    move_to(&h, 11, Column::Todo, "todo").await;
    for _ in 0..2 {
        h.service.start_ready_tracks().unwrap();
        h.service.pump_runtime();
    }
    let calls = format!("{:?}", h.runtime.calls());
    assert!(!calls.contains("古い指示"), "{calls}");
}

/// 利用者が画面から始めた作業は、Deck が足した、まだ始まっていない予約への待ちを残さない（PR の merge も待たない）。
#[tokio::test]
async fn a_start_by_the_user_drops_the_reservation_deck_added() {
    let (h, app) = open_house(false, Some(ROOMY)).await;
    let mut refactor = card_of(&h.state().await, 10).track;
    refactor.tags.push(Tag("refactor".into()));
    refactor.lanes = vec!["tracks".into()];
    refactor.auto_start = Some(AutoStart {
        prompt: None,
        started: None,
    });
    let mut work = card_of(&h.state().await, 11).track;
    work.lanes = vec!["tracks".into()];
    let (reserved, id) = (refactor.id.clone(), work.id.clone());
    let events = [refactor, work].map(DeckEvent::TrackUpdated);
    h.emit(events.into());
    assert_eq!(start(&h, &app, 11).await["status"], "waiting");
    assert_eq!(card_of(&h.state().await, 11).track.after, [reserved]);
    let request = StartSessionRequest {
        target: BindingTarget::Track(id),
        ..start_request(SessionRole::Work, "by-user")
    };
    assert!(h.post("/v2/sessions", &request).await.status().is_success());
    assert_eq!(card_of(&h.state().await, 11).track.after, []);
}

/// 頼みの端末だけが使えなくても、並んだ頼みを差し置いて、古い指示を別の端末で始めない。
#[tokio::test]
async fn an_automatic_start_does_not_overtake_a_newer_ask_for_another_device() {
    let away = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let (h, app) = open_queue(failing_mac(away.clone(), Some(1))).await;
    let on = SetDeviceAvailableRequest { available: true };
    read::<Device>(h.post("/v2/devices/macbook/available", &on).await).await;
    let ask = async |issue: u32| {
        let arguments = json!({
            "track": track_id(&h, issue).await, "prompt": format!("#{issue} を実装する"),
            "model": "opus", "host": "macbook",
        });
        let (is_error, text) = tool(&app, "project-p", "start_track_session", arguments).await;
        assert!(!is_error, "{text}");
        serde_json::from_str::<Value>(&text).unwrap()
    };
    away.store(false, Ordering::SeqCst);
    let first = started_session(&ask(2).await);
    put_on_mac(&h, &first, SessionState::Working);
    // 企画の作業は、ふだんはサービスの PC で動く。
    let mut track = card_of(&h.state().await, 1).track;
    track.lanes = vec!["tracks".into()];
    track.auto_start = Some(AutoStart {
        prompt: Some("古い指示".into()),
        started: None,
    });
    h.emit(vec![DeckEvent::TrackUpdated(track)]);
    let held = ask(1).await;
    assert_eq!(held["status"], "waiting", "{held}");
    for _ in 0..3 {
        h.service.start_ready_tracks().unwrap();
    }
    assert!(starts(&h, "古い指示").is_empty());
    h.advance(120);
    put_on_mac(&h, &first, SessionState::Idle);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h, "#1 を実装する").len(), 1);
}

/// 同じ区画の自動の開始が2件とも始める番でも、1回の見回りで始まるのは1件だけ（1件ごとに状態を読み直す）。
#[tokio::test]
async fn one_round_starts_one_work_per_lane() {
    let (h, _app) = open_house(false, Some(ROOMY)).await;
    for issue in [10, 11] {
        auto(&h, issue, &format!("{issue} の続き")).await;
        let mut track = card_of(&h.state().await, issue).track;
        track.lanes = vec!["tracks".into()];
        h.emit(vec![DeckEvent::TrackUpdated(track)]);
    }
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h, "の続き").len(), 1);
}

/// 並んだあとで利用者が自動の開始を付け直したら、頼みのほうをやめる。
#[tokio::test]
async fn an_automatic_start_set_after_the_ask_takes_over() {
    let (h, app) = open_house(false, Some(ROOMY)).await;
    cap(&h, 1);
    begin(&h, &app, 10).await;
    auto(&h, 11, "はじめの指示").await;
    assert_eq!(start(&h, &app, 11).await["reason"], "project_cap");
    let again = SetTrackAfterRequest {
        after: card_of(&h.state().await, 11).track.after,
        auto_start: true,
        prompt: Some("新しい指示".into()),
        idempotency_key: key("again"),
    };
    let path = format!("/v2/tracks/{}/after", track_id(&h, 11).await);
    let _: Track = read(h.post(&path, &again).await).await;
    cap(&h, 5);
    h.service.start_ready_tracks().unwrap();
    assert!(starts(&h, "#11 を実装する").is_empty());
    assert_eq!(starts(&h, "新しい指示").len(), 1);

    // 前の Track も区画もなくなった自動の開始は、待つものがないので、空けば始まる。
    cap(&h, 1);
    auto(&h, 12, "12 の続き").await;
    h.service.start_ready_tracks().unwrap();
    assert!(badge(&h, 12).await.unwrap().contains("上限"));
    let mut track = card_of(&h.state().await, 12).track;
    track.after = Vec::new();
    h.emit(vec![DeckEvent::TrackUpdated(track)]);
    cap(&h, 5);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h, "12 の続き").len(), 1);
}

/// 上限が 0 でも、Track にもうある会話へは、自動の開始の指示を送る。
#[tokio::test]
async fn an_automatic_start_goes_to_the_conversation_the_track_already_has() {
    let (h, app) = open_house(false, Some(ROOMY)).await;
    let first = begin(&h, &app, 10).await;
    put_state(&h, &first, SessionState::Idle);
    cap(&h, 0);
    auto(&h, 10, "10 の続き").await;
    h.service.start_ready_tracks().unwrap();
    let auto = card_of(&h.state().await, 10).track.auto_start.unwrap();
    let started = auto.started.expect("待たせない");
    assert_eq!(started.session, Some(SessionId(first)));
    assert!(starts(&h, "10 の続き").is_empty(), "新しくは始めない");
}

/// 順番（`order`）のない企画でも、利用枠が切れている間は、bot と Deck の新しい作業を始めない。戻る時刻を過ぎたら、
/// 戻ったと分かるまで5分に1件ずつ始める。利用者が始めるものは止めない。
#[tokio::test]
async fn new_work_waits_while_the_usage_limit_is_out() {
    use crate::limit_move::{limit, signal};
    let (h, app) = open_house(false, Some(ROOMY)).await;
    let host = HostId("server".into());
    let session = limit(&h, RateLimitKind::Session, 3_600);
    h.service.note_claude_account_limit(None, &host, session);
    let held = start(&h, &app, 10).await;
    assert_eq!(
        (&held["status"], &held["reason"]),
        (&json!("waiting"), &json!("usage"))
    );
    auto(&h, 11, "11 を実装する").await;
    h.service.start_ready_tracks().unwrap();
    let label = badge(&h, 11).await.unwrap();
    assert!(label.contains("利用枠の戻り待ち"), "{label}");
    let by_user = StartSessionRequest {
        target: BindingTarget::Work(work_ref(14)),
        ..start_request(SessionRole::Work, "by-user")
    };
    assert!(h.post("/v2/sessions", &by_user).await.status().is_success());

    let ran = || starts(&h, "を実装する").len();
    h.advance(3_600 + 30);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(ran(), 0, "戻る時刻のすぐあと");
    h.advance(30);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(ran(), 1);
    h.advance(290);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(ran(), 1, "5分に1件");
    h.advance(10);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(ran(), 2);
    let held = start(&h, &app, 13).await;
    assert_eq!(held["reason"], "usage", "{held}");
    // 枠の中で通ったと分かれば、待たせない。
    let first = h.launched().last().unwrap().session_id.clone().unwrap();
    signal(&h, &first, "t1", LimitSignal::Allowed);
    h.service.pump_runtime();
    h.service.start_ready_tracks().unwrap();
    assert_eq!(ran(), 3);
}

/// 戻ったかを1件ずつ試す間に頼まれた作業は、同じ枠を待つ、順が先の作業を追い越さない。別の枠で始める作業と、順が先の
/// 頼みは待たせない（#1823）。
#[tokio::test]
async fn an_ask_does_not_take_the_turn_of_work_waiting_for_the_same_limit() {
    use RateLimitKind::{Opus, Session, Sonnet};
    for (out, model, by_auto, urgent, waits) in [
        (Session, "opus", false, false, true),
        (Session, "opus", true, false, true),
        (Session, "sonnet", false, false, true),
        (Opus, "opus", false, false, true),
        (Opus, "sonnet", false, false, false),
        (Session, "opus", false, true, false),
    ] {
        let case = format!("{out:?} {model} {by_auto} {urgent}");
        let (h, app) = open_house(false, Some(ROOMY)).await;
        priority(&h, 11, Priority::P1).await;
        let last = if urgent { Priority::P0 } else { Priority::P2 };
        priority(&h, 12, last).await;
        let host = HostId("server".into());
        // Sonnet だけの枠も、戻ったかを試す間にする。
        for kind in [out, Sonnet] {
            let secs = if kind == out { 3_600 } else { 60 };
            let limit = crate::limit_move::limit(&h, kind, secs);
            h.service.note_claude_account_limit(None, &host, limit);
        }
        if by_auto {
            h.set(project_target(), Some("opus"), None, "s1").await;
            auto(&h, 11, "#11 を実装する").await;
            h.service.start_ready_tracks().unwrap();
        } else {
            let held = crate::limit_move::ask_start(&h, &app, 11, "opus").await;
            assert_eq!(held["reason"], "usage", "{case}: {held}");
        }
        // 見回りの前に頼みが届く。
        h.clock.0.fetch_add(3_660, Ordering::SeqCst);
        let asked = crate::limit_move::ask_start(&h, &app, 12, model).await;
        let ran = |issue: u32| starts(&h, &format!("#{issue} を実装する")).len();
        assert_eq!(
            (ran(11), ran(12)),
            (0, usize::from(!waits)),
            "{case}: {asked}"
        );
        if waits {
            assert_eq!(asked["reason"], "usage", "{case}");
            h.service.start_ready_tracks().unwrap();
            assert_eq!((ran(11), ran(12)), (1, 0), "{case}");
            h.clock.0.fetch_add(300, Ordering::SeqCst);
            h.service.start_ready_tracks().unwrap();
            assert_eq!((ran(11), ran(12)), (1, 1), "{case}");
        }
    }
}

/// 待つのは、始めるモデルの枠が切れているものだけ。`usage_hold` を切ると、切れていても始める。
#[tokio::test]
async fn only_work_of_the_limited_model_waits_unless_the_hold_is_off() {
    let (h, app) = open_house(false, Some(ROOMY)).await;
    let opus = crate::limit_move::limit(&h, RateLimitKind::Opus, 3_600);
    let host = HostId("server".into());
    h.service.note_claude_account_limit(None, &host, opus);
    assert_eq!(start(&h, &app, 10).await["reason"], "usage");
    let sonnet = crate::limit_move::ask_start(&h, &app, 12, "sonnet").await;
    assert_eq!(sonnet["status"], "done", "{sonnet}");
    let file = h.home.path().join("start-policy.json");
    std::fs::write(file, r#"{"usage_hold": false}"#).unwrap();
    begin(&h, &app, 11).await;
}

/// 予算の決まりでモデルが下がる作業は、下がったあとのモデルの枠で見る。待つ間は、予算の知らせを出さない。
#[tokio::test]
async fn work_lowered_by_the_budget_waits_for_the_model_it_starts_on() {
    for (out, status) in [
        (RateLimitKind::Opus, "done"),
        (RateLimitKind::Sonnet, "waiting"),
    ] {
        let (h, app) = open_house(false, None).await;
        crate::budget_policy::downgrade_new_work(&h);
        h.set(project_target(), Some("opus"), None, "s1").await;
        let limit = crate::limit_move::limit(&h, out, 7 * 86_400);
        h.service
            .note_claude_account_limit(None, &HostId("server".into()), limit);
        let asked = json!({ "track": track_id(&h, 10).await, "prompt": "#10 を実装する" });
        let (_, text) = tool(&app, "project-p", "start_track_session", asked).await;
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["status"], status, "{text}");
        let models: Vec<_> = starts(&h, "を実装する")
            .into_iter()
            .map(|spec| spec.model.unwrap())
            .collect();
        let state = h.state().await;
        let noted = |item: &&AttentionItem| item.id.0.starts_with("budget");
        let notes = state.attention.iter().filter(noted).count();
        match status {
            "done" => assert_eq!((models, notes), (vec!["sonnet".to_owned()], 1)),
            _ => assert_eq!((models.len(), notes), (0, 0)),
        }
    }
}

/// 枠は、企画に決めたアカウントと、動かす端末の既定のログインで見る。
#[tokio::test]
async fn the_limit_of_the_account_the_work_starts_on_counts() {
    use crate::limit_move::{HERE, Login, limit};
    let (h, app) = open_house(false, Some(ROOMY)).await;
    let text =
        r#"{"accounts": {"team": {"config_dir": "~/.claude-team"}}, "projects": {"p": "team"}}"#;
    let accounts = deck_service::ClaudeAccounts::read(text, &[HERE], &["p"]).unwrap();
    h.service
        .enable_claude_accounts(accounts, Arc::new(Login(LoginState::Ready)))
        .unwrap();
    let session = limit(&h, RateLimitKind::Session, 3_600);
    let note = |h: &Harness, account, host: &str| {
        h.service
            .note_claude_account_limit(account, &HostId(host.into()), session);
    };
    note(&h, None, HERE);
    begin(&h, &app, 10).await;
    note(&h, Some("team"), HERE);
    assert_eq!(start(&h, &app, 11).await["reason"], "usage");

    let away = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (h, app) = open_queue(failing_mac(away, None)).await;
    let on = SetDeviceAvailableRequest { available: true };
    read::<Device>(h.post("/v2/devices/macbook/available", &on).await).await;
    let set = SetProjectHostsRequest {
        work: Some(WorkHostChoice::Device(HostId("macbook".into()))),
        data: None,
    };
    let _: ProjectHosts = read(h.post("/v2/projects/p/hosts", &set).await).await;
    note(&h, None, HERE);
    begin(&h, &app, 1).await;
    note(&h, None, "macbook");
    assert_eq!(start(&h, &app, 2).await["reason"], "usage");
}

/// 作業フォルダを用意しようとした数を数える Mac（「開発に使える」の印は立ててある）と、サービスの PC。端末を決めていない
/// 企画の作業は、同じだけ空いていれば Mac で始まる。
struct TwoHosts {
    h: Harness,
    app: Router,
    folders: Arc<std::sync::atomic::AtomicUsize>,
    /// Mac に作業フォルダを用意できない。
    no_folder: Arc<std::sync::atomic::AtomicBool>,
    /// 用意できないときも、この Issue の分だけは用意できる（0 はなし）。
    folder_for: Arc<std::sync::atomic::AtomicU32>,
}

const MAC: &str = "macbook";

async fn two_hosts() -> TwoHosts {
    two_hosts_with(true).await
}

/// `here` でなければ、サービスの PC に作業フォルダを用意できない。
async fn two_hosts_with(here: bool) -> TwoHosts {
    let folders = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let no_folder = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let folder_for = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let (made, fails, only) = (folders.clone(), no_folder.clone(), folder_for.clone());
    let mac = DeviceSettings {
        id: HostId(MAC.into()),
        name: "MacBook".into(),
        kind: DeviceKind::Mac,
        remote: Some(RemoteDevice {
            ssh: "user@macbook".into(),
            keys: SshKeys::default(),
            program: "/Users/user/.local/bin/claude".into(),
            workspaces: Arc::new(move |_, target, _| {
                made.fetch_add(1, Ordering::SeqCst);
                let works = matches!(target, BindingTarget::Work(work)
                    if work.issue.0 == only.load(Ordering::SeqCst));
                match fails.load(Ordering::SeqCst) && !works {
                    true => Err("clone がない".into()),
                    false => Ok(PathBuf::from("/Users/user/wt")),
                }
            }),
        }),
        mounts: Vec::new(),
    };
    let devices = Devices::in_memory(vec![mac]).serving(HostId("server".into()), Vec::new());
    let (h, app) = queue_on(harness_full(
        MemoryStore::default(),
        None,
        here,
        None,
        devices,
    ))
    .await;
    let on = SetDeviceAvailableRequest { available: true };
    read::<Device>(h.post("/v2/devices/macbook/available", &on).await).await;
    TwoHosts {
        h,
        app,
        folders,
        no_folder,
        folder_for,
    }
}

impl TwoHosts {
    /// `host` で動く `account`（`None` は既定のログイン）の枠が、`secs` 秒後に戻る形で切れた。
    fn out(&self, account: Option<&str>, host: &str, kind: RateLimitKind, secs: i64) {
        let limit = crate::limit_move::limit(&self.h, kind, secs);
        let host = HostId(host.into());
        self.h
            .service
            .note_claude_account_limit(account, &host, limit);
    }

    /// 作業を始めた端末（サービスの PC は `None`）。古い順。
    fn ran_on(&self) -> Vec<Option<String>> {
        let host = |spec: LaunchSpec| spec.remote.map(|remote| remote.host.0);
        starts(&self.h, "を実装する")
            .into_iter()
            .map(host)
            .collect()
    }

    /// Todo の Track を足す。
    async fn add_issues(&self, issues: std::ops::RangeInclusive<u32>) {
        {
            let mut works = self.h.works.lock().unwrap();
            for issue in issues.clone() {
                let mut work = works.works[0].clone();
                work.work.issue = IssueNumber(issue);
                works.works.push(work);
            }
        }
        self.h.service.poll_works().unwrap();
        for issue in issues {
            let id = track_id(&self.h, issue).await;
            adopt(&self.h, &id, &format!("adopt-{issue}")).await;
        }
    }

    /// サービスの PC を重くし、利用者の作業を1件動かして、もう置けなくする。その会話を返す。
    async fn fill_server(&self) -> String {
        self.add_issues(30..=30).await;
        monitor(&self.h, HEAVY);
        self.h.service.measure_before_first_start();
        let by_user = StartSessionRequest {
            target: BindingTarget::Work(work_ref(30)),
            ..start_request(SessionRole::Work, "by-user")
        };
        self.hosts(Some(WorkHostChoice::Service), None).await;
        let first: SessionResponse = read(self.h.post("/v2/sessions", &by_user).await).await;
        put_state(&self.h, &first.session.id.0, SessionState::Working);
        self.hosts(Some(WorkHostChoice::Auto), None).await;
        first.session.id.0
    }

    fn folders(&self) -> usize {
        self.folders.load(Ordering::SeqCst)
    }

    async fn hosts(&self, work: Option<WorkHostChoice>, data: Option<DataHostChoice>) {
        let set = SetProjectHostsRequest { work, data };
        let _: ProjectHosts = read(self.h.post("/v2/projects/p/hosts", &set).await).await;
    }

    async fn ask_on(&self, issue: u32, host: &str) -> Value {
        let arguments = json!({
            "track": track_id(&self.h, issue).await, "prompt": format!("#{issue} を実装する"),
            "model": "opus", "host": host,
        });
        let (is_error, text) = tool(&self.app, "project-p", "start_track_session", arguments).await;
        assert!(!is_error, "{text}");
        serde_json::from_str(&text).unwrap()
    }
}

/// 端末を空きで選ぶ企画は、選んだ端末の既定のログインの枠が切れていれば、枠のある端末で始める（#1823）。断られた
/// 端末には、作業フォルダも、試しに1件通した印も残さない。
#[tokio::test]
async fn work_starts_on_another_host_whose_login_has_room() {
    let t = two_hosts().await;
    t.out(None, MAC, RateLimitKind::Session, 3_600);
    begin(&t.h, &t.app, 1).await;
    assert_eq!((t.ran_on(), t.folders()), (vec![None], 0));

    // 戻る時刻を過ぎた Mac は、待たせずに試せる（サービスの PC で始めた分を、Mac で試した1件に数えていない）。
    t.h.advance(3_660);
    begin(&t.h, &t.app, 2).await;
    assert_eq!(t.ran_on(), [None, Some(MAC.into())]);
    assert_eq!(t.folders(), 1);

    // サービスの PC のほうが先に選ばれて、枠が切れていれば、Mac で始める。Deck が自動で始めるものも同じ。
    let t = two_hosts().await;
    let first = started_session(&start(&t.h, &t.app, 2).await);
    put_on_mac(&t.h, &first, SessionState::Working);
    assert_eq!(t.ran_on(), [Some(MAC.into())]);
    t.out(None, "server", RateLimitKind::Session, 3_600);
    auto(&t.h, 1, "1 を実装する").await;
    t.h.service.start_ready_tracks().unwrap();
    assert_eq!(t.ran_on(), [Some(MAC.into()), Some(MAC.into())]);
}

/// どの端末のログインも枠が切れていれば、これまでどおり利用枠の戻りを待つ。戻る時刻は、いちばん早い端末のもの。
#[tokio::test]
async fn work_waits_for_the_limit_when_no_host_has_room() {
    let t = two_hosts().await;
    t.out(None, MAC, RateLimitKind::Session, 7_200);
    t.out(None, "server", RateLimitKind::Session, 3_600);
    let held = start(&t.h, &t.app, 1).await;
    assert_eq!(
        (&held["status"], &held["reason"]),
        (&json!("waiting"), &json!("usage"))
    );
    auto(&t.h, 2, "2 を実装する").await;
    t.h.service.start_ready_tracks().unwrap();
    assert_eq!((t.ran_on().len(), t.folders()), (0, 0));
    let label = badge(&t.h, 2).await.unwrap();
    assert!(label.contains("利用枠の戻り待ち"), "{label}");
    let waited = log(&t.h);
    let back = &waited.last().unwrap()["back_at"];
    let soonest = crate::limit_move::limit(&t.h, RateLimitKind::Session, 3_600).until;
    assert_eq!(back, &json!(soonest.unwrap()), "{waited:?}");

    // 先に戻った端末で始まる。まだ戻っていない端末には何もしない。
    t.h.advance(3_660);
    t.h.service.start_ready_tracks().unwrap();
    assert_eq!((t.ran_on(), t.folders()), (vec![None], 0));

    // 先に選んだ端末のほうが早く戻るときも、早いほうの時刻を出す。
    let t = two_hosts().await;
    t.out(None, MAC, RateLimitKind::Session, 3_600);
    t.out(None, "server", RateLimitKind::Session, 7_200);
    assert_eq!(start(&t.h, &t.app, 1).await["reason"], "usage");
    let waited = log(&t.h);
    let back = &waited.last().unwrap()["back_at"];
    assert_eq!(back, &json!(soonest.unwrap()), "{waited:?}");
}

/// 選び直した端末に作業フォルダを用意できなくても、枠の戻りを待つ作業を待ちから外さない（続けて2回でも）。端末には、
/// 見回りのたびにはつなぎに行かない。bot の初めての頼み・順番待ちの頼み・自動の開始で同じ。
#[tokio::test]
async fn a_host_without_a_folder_leaves_the_wait_for_the_limit() {
    for by in ["asked", "queued", "auto"] {
        for mac_recovers in [false, true] {
            let t = two_hosts().await;
            let first = started_session(&start(&t.h, &t.app, 2).await);
            put_on_mac(&t.h, &first, SessionState::Working);
            assert_eq!((t.ran_on().len(), t.folders()), (1, 1));
            t.no_folder.store(true, Ordering::SeqCst);
            t.out(None, "server", RateLimitKind::Session, 7_200);
            let round = || t.h.service.start_ready_tracks().unwrap();
            match by {
                "asked" => {
                    let held = start(&t.h, &t.app, 1).await;
                    assert_eq!(
                        (&held["status"], &held["reason"]),
                        (&json!("waiting"), &json!("usage"))
                    );
                }
                "queued" => {
                    // どちらの枠も切れている間に並び、Mac の枠だけが先に戻る。
                    t.out(None, MAC, RateLimitKind::Session, 600);
                    assert_eq!(start(&t.h, &t.app, 1).await["reason"], "usage");
                    assert_eq!(t.folders(), 1);
                    t.h.advance(660);
                    round();
                }
                _ => {
                    auto(&t.h, 1, "1 を実装する").await;
                    round();
                }
            }
            assert_eq!(t.folders(), 2, "{by}");
            // 続けて用意できなくても、わけを変えずに待つ。つなぎに行くのは5分に1回。
            for minute in 1..=12 {
                t.h.advance(60);
                round();
                let label = badge(&t.h, 1).await.unwrap();
                assert!(label.contains("利用枠の戻り待ち"), "{by}: {label}");
                assert_eq!(t.folders(), 2 + minute / 5, "{by}: {minute} 分");
            }
            assert_eq!(t.ran_on().len(), 1, "{by}");
            let last = log(&t.h).pop().unwrap();
            assert_eq!(
                (&last["kind"], &last["reason"]),
                (&json!("waited"), &json!("usage")),
                "{by}"
            );
            let host = match mac_recovers {
                true => {
                    t.no_folder.store(false, Ordering::SeqCst);
                    t.h.advance(180);
                    Some(MAC.into())
                }
                false => {
                    t.h.advance(7_200);
                    None
                }
            };
            round();
            assert_eq!(t.ran_on(), [Some(MAC.into()), host], "{by}");
        }
    }
}

/// 選び直した端末に作業フォルダを用意できないとき、1回の見回りでは、待つ作業が何件あってもつなぎに行くのは1回だけ。
/// 用意できる別の作業は、あとの回にその端末で始まる（#1823）。
#[tokio::test]
async fn one_round_tries_a_host_without_a_folder_only_once() {
    let t = two_hosts().await;
    t.add_issues(3..=7).await;
    let first = started_session(&start(&t.h, &t.app, 2).await);
    put_on_mac(&t.h, &first, SessionState::Working);
    t.no_folder.store(true, Ordering::SeqCst);
    t.folder_for.store(6, Ordering::SeqCst);
    t.out(None, "server", RateLimitKind::Session, 7_200);
    let waiting = [1, 3, 4, 5, 6, 7];
    for issue in waiting {
        auto(&t.h, issue, &format!("{issue} を実装する")).await;
    }
    assert_eq!((t.ran_on().len(), t.folders()), (1, 1));
    let mut rounds = 0;
    while t.ran_on().len() == 1 && rounds < waiting.len() {
        let before = t.folders();
        t.h.advance(10);
        t.h.service.start_ready_tracks().unwrap();
        rounds += 1;
        assert_eq!(t.folders(), before + 1, "{rounds} 回目");
    }
    assert_eq!(starts(&t.h, "6 を実装する").len(), 1, "{rounds} 回目");
    assert_eq!(t.ran_on().pop().unwrap().as_deref(), Some(MAC));
    for issue in [1, 7] {
        let label = badge(&t.h, issue).await.unwrap();
        assert!(label.contains("利用枠の戻り待ち"), "#{issue}: {label}");
    }
}

/// この回はつなぎに行かなかった端末でも、順が先の作業が次に試すので、あとからの頼みは取らない。
#[tokio::test]
async fn a_host_skipped_this_round_is_not_taken_from_work_ahead() {
    let t = two_hosts().await;
    t.add_issues(3..=4).await;
    let first = started_session(&start(&t.h, &t.app, 2).await);
    put_on_mac(&t.h, &first, SessionState::Working);
    t.no_folder.store(true, Ordering::SeqCst);
    t.folder_for.store(3, Ordering::SeqCst);
    t.out(None, "server", RateLimitKind::Session, 7_200);
    for (issue, rank) in [(1, Priority::P0), (3, Priority::P1), (4, Priority::P2)] {
        priority(&t.h, issue, rank).await;
    }
    for issue in [1, 3] {
        auto(&t.h, issue, &format!("{issue} を実装する")).await;
    }
    t.h.service.start_ready_tracks().unwrap();
    assert_eq!((t.ran_on().len(), t.folders()), (1, 2));
    let asked = start(&t.h, &t.app, 4).await;
    assert_eq!((&asked["reason"], t.folders()), (&json!("host"), 2));
    t.h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&t.h, "3 を実装する").len(), 1);
}

/// 端末を選び直すときも、順が先の作業が待つ枠と空きは取らない（#1823）。先の作業が待っていない端末でなら始める。
#[tokio::test]
async fn another_host_is_not_taken_from_work_ahead() {
    /// 先に並ぶ #1 の待ち方。
    #[derive(Debug, Clone, Copy)]
    enum Ahead {
        /// Mac を名指しした。
        OnMac,
        /// どちらの枠も切れていて、`(Mac, サービスの PC)` の秒数で戻る。
        Both(i64, i64),
        /// サービスの PC の枠は残っているが、混んでいて置けない。
        Busy,
    }
    use Ahead::{Both, Busy, OnMac};
    for (ahead, first_on, then_on) in [
        (OnMac, vec![None], vec![None, Some(MAC)]),
        (Both(3_600, 3_600), vec![], vec![Some(MAC), None]),
        (Both(3_600, 7_200), vec![], vec![Some(MAC)]),
        (Both(7_200, 3_600), vec![], vec![None]),
        (Busy, vec![], vec![None]),
    ] {
        let t = two_hosts().await;
        priority(&t.h, 1, Priority::P1).await;
        priority(&t.h, 2, Priority::P2).await;
        let mut filling = None;
        let held = match ahead {
            OnMac => {
                t.out(None, MAC, RateLimitKind::Session, 3_600);
                t.ask_on(1, MAC).await
            }
            Both(mac, server) => {
                t.out(None, MAC, RateLimitKind::Session, mac);
                t.out(None, "server", RateLimitKind::Session, server);
                start(&t.h, &t.app, 1).await
            }
            Busy => {
                t.out(None, MAC, RateLimitKind::Session, 7_200);
                filling = Some(t.fill_server().await);
                start(&t.h, &t.app, 1).await
            }
        };
        assert_eq!(held["reason"], "usage", "{ahead:?}: {held}");
        // 見回りの前に、枠か空きが戻り、頼みが届く。
        t.h.advance(3_660);
        if let Some(id) = &filling {
            put_state(&t.h, id, SessionState::Idle);
        }
        let asked = start(&t.h, &t.app, 2).await;
        let on = |hosts: &[Option<&str>]| -> Vec<Option<String>> {
            hosts.iter().map(|host| host.map(Into::into)).collect()
        };
        assert_eq!(t.ran_on(), on(&first_on), "{ahead:?}: {asked}");
        t.h.service.start_ready_tracks().unwrap();
        assert_eq!(t.ran_on(), on(&then_on), "{ahead:?}");
        assert_eq!(starts(&t.h, "#1 を実装する").len(), 1, "{ahead:?}");
    }
}

/// 選び直した先がサービスの PC で、そこに作業フォルダを用意できないときも、同じように枠の戻りを待つ。
#[tokio::test]
async fn the_service_host_without_a_folder_leaves_the_wait_for_the_limit() {
    let t = two_hosts_with(false).await;
    t.out(None, MAC, RateLimitKind::Session, 3_600);
    assert_eq!(start(&t.h, &t.app, 1).await["reason"], "usage");
    auto(&t.h, 2, "2 を実装する").await;
    for _ in 0..3 {
        t.h.advance(300);
        t.h.service.start_ready_tracks().unwrap();
    }
    assert_eq!((t.ran_on().len(), t.folders()), (0, 0));
    t.h.advance(3_660);
    t.h.service.start_ready_tracks().unwrap();
    assert_eq!(t.ran_on(), [Some(MAC.into())]);
    t.h.advance(300);
    t.h.service.start_ready_tracks().unwrap();
    assert_eq!(t.ran_on().len(), 2);
}

/// 枠のある端末が混んでいるときも、わけは利用枠の戻り待ちのまま。
#[tokio::test]
async fn a_busy_host_with_room_leaves_the_wait_for_the_limit() {
    let t = two_hosts().await;
    t.fill_server().await;
    t.out(None, MAC, RateLimitKind::Session, 3_600);
    let held = start(&t.h, &t.app, 1).await;
    assert_eq!(held["reason"], "usage", "{held}");
    assert_eq!((t.ran_on().len(), t.folders()), (0, 0));
}

/// 頼みで端末を選んだときと、企画の端末が1台に決まっているときは、ほかの端末に枠があっても選び直さない。
#[tokio::test]
async fn a_chosen_host_is_not_changed_for_the_limit() {
    let mac = || HostId(MAC.into());
    let t = two_hosts().await;
    t.out(None, MAC, RateLimitKind::Session, 3_600);
    assert_eq!(t.ask_on(1, MAC).await["reason"], "usage");
    for (work, data) in [
        (WorkHostChoice::Device(mac()), DataHostChoice::Auto),
        (WorkHostChoice::Auto, DataHostChoice::Device(mac())),
    ] {
        t.hosts(Some(work), Some(data)).await;
        assert_eq!(start(&t.h, &t.app, 2).await["reason"], "usage");
        t.h.service.start_ready_tracks().unwrap();
    }
    assert_eq!((t.ran_on().len(), t.folders()), (0, 0));
}

/// 枠が切れて止まった会話がその端末に残っている作業は、別の端末で始めない（push していない変更がそこにある）。
#[tokio::test]
async fn work_with_a_conversation_on_the_limited_host_stays_there() {
    let t = two_hosts().await;
    let first = started_session(&start(&t.h, &t.app, 1).await);
    put_on_mac(&t.h, &first, SessionState::Idle);
    t.out(None, MAC, RateLimitKind::Session, 3_600);
    assert_eq!(start(&t.h, &t.app, 1).await["reason"], "usage");
    begin(&t.h, &t.app, 2).await;
    assert_eq!(t.ran_on(), [Some(MAC.into()), None]);
}

/// モデルごとの枠は、そのモデルで始める作業だけを別の端末に回す。`usage_hold` を切った企画は回さない。
#[tokio::test]
async fn only_work_of_the_limited_model_goes_to_another_host() {
    let t = two_hosts().await;
    t.out(None, MAC, RateLimitKind::Opus, 3_600);
    let sonnet = crate::limit_move::ask_start(&t.h, &t.app, 2, "sonnet").await;
    assert_eq!(sonnet["status"], "done", "{sonnet}");
    begin(&t.h, &t.app, 1).await;
    assert_eq!(t.ran_on(), [Some(MAC.into()), None]);

    let t = two_hosts().await;
    t.out(None, MAC, RateLimitKind::Opus, 3_600);
    let file = t.h.home.path().join("start-policy.json");
    std::fs::write(file, r#"{"usage_hold": false}"#).unwrap();
    begin(&t.h, &t.app, 1).await;
    assert_eq!(t.ran_on(), [Some(MAC.into())]);
}

/// 予算の決まりでモデルが下がる作業は、選び直すときも、下がったあとのモデルの枠で見る。
#[tokio::test]
async fn another_host_is_chosen_by_the_model_lowered_by_the_budget() {
    let t = two_hosts().await;
    crate::budget_policy::downgrade_new_work(&t.h);
    t.h.set(project_target(), Some("opus"), None, "s1").await;
    t.out(None, MAC, RateLimitKind::Sonnet, 7 * 86_400);
    t.out(None, "server", RateLimitKind::Opus, 7 * 86_400);
    let asked = json!({ "track": track_id(&t.h, 1).await, "prompt": "#1 を実装する" });
    let (_, text) = tool(&t.app, "project-p", "start_track_session", asked).await;
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["status"], "done", "{text}");
    let spec = starts(&t.h, "を実装する").pop().unwrap();
    assert_eq!(
        (spec.remote.is_none(), spec.model.as_deref()),
        (true, Some("sonnet"))
    );
    assert_eq!(t.folders(), 0);
}

/// どの端末でも同じ枠を使うアカウント（企画に決めたもの、順番の名前のあるもの）では選び直さない。順番に既定の
/// ログインがあれば、その枠が残っている端末で始める。
#[tokio::test]
async fn another_host_is_chosen_only_for_its_own_default_login() {
    use crate::limit_move::HERE;
    use deck_agent::{ClaudeAccount, LoginCheck};
    /// `team` だけがログインしている。確かめたアカウントと端末（サービスの PC は `None`）を残す。
    #[derive(Default)]
    struct Seen(std::sync::Mutex<Vec<(String, Option<String>)>>);
    impl LoginCheck for Seen {
        fn check(&self, remote: Option<&RemoteHost>, account: &ClaudeAccount) -> LoginState {
            let host = remote.map(|remote| remote.host.0.clone());
            self.0.lock().unwrap().push((account.name.clone(), host));
            match account.name.as_str() {
                "team" => LoginState::Ready,
                _ => LoginState::NotLoggedIn,
            }
        }
    }
    let deck = async |rest: &str| {
        let t = two_hosts().await;
        let text = format!(
            r#"{{"accounts": {{"team": {{"config_dir": "~/.claude-team"}},
                              "personal": {{"config_dir": "~/.claude-personal"}}}}, {rest}}}"#
        );
        let accounts = deck_service::ClaudeAccounts::read(&text, &[HERE, MAC], &["p"]).unwrap();
        let seen = Arc::new(Seen::default());
        t.h.service
            .enable_claude_accounts(accounts, seen.clone())
            .unwrap();
        (t, seen)
    };
    let asked = async |t: &TwoHosts| {
        let state = t.h.state().await;
        let about = |item: &&AttentionItem| item.id.0.starts_with("claude-account");
        state.attention.iter().filter(about).count()
    };
    for rest in [
        r#""projects": {"p": "team"}"#,
        r#""order": ["team"]"#,
        r#""order": ["team", "default"]"#,
    ] {
        let (t, seen) = deck(rest).await;
        t.out(Some("team"), MAC, RateLimitKind::Session, 3_600);
        t.out(None, MAC, RateLimitKind::Session, 3_600);
        let held = start(&t.h, &t.app, 1).await;
        match rest.contains("default") {
            true => assert_eq!((&held["status"], t.ran_on()), (&json!("done"), vec![None])),
            false => assert_eq!((&held["reason"], t.ran_on().len()), (&json!("usage"), 0)),
        }
        assert_eq!((t.folders(), asked(&t).await), (0, 0), "{rest}");
        // 選び直さないときは、ほかの端末でログインも確かめない。
        let seen = seen.0.lock().unwrap();
        let elsewhere = seen.iter().any(|(_, host)| host.is_none());
        assert!(!elsewhere, "{rest}: {seen:?}");
    }
    // どちらの端末の既定のログインも切れていれば、選び直した端末のアカウントは確かめない。
    let (t, seen) = deck(r#""order": ["personal", "default"]"#).await;
    t.out(None, MAC, RateLimitKind::Session, 3_600);
    t.out(None, HERE, RateLimitKind::Session, 3_600);
    assert_eq!(start(&t.h, &t.app, 1).await["reason"], "usage");
    assert_eq!((t.ran_on().len(), asked(&t).await), (0, 1));
    let on_mac = ("personal".to_owned(), Some(MAC.to_owned()));
    assert_eq!(*seen.0.lock().unwrap(), [on_mac]);
    // 利用者が画面から始めるときも、順番の企画なら、枠のある端末に回る。
    let (t, _) = deck(r#""order": ["team", "default"]"#).await;
    t.out(Some("team"), MAC, RateLimitKind::Session, 3_600);
    t.out(None, MAC, RateLimitKind::Session, 3_600);
    let by_user = StartSessionRequest {
        target: BindingTarget::Work(work_ref(1)),
        prompt: Some("#1 を実装する".into()),
        ..start_request(SessionRole::Work, "by-user")
    };
    assert!(
        t.h.post("/v2/sessions", &by_user)
            .await
            .status()
            .is_success()
    );
    assert_eq!((t.ran_on(), t.folders()), (vec![None], 0));
}

/// 戻ったかを1件ずつ試す間は、止まった会話の続きが、新しい作業より先。
#[tokio::test]
async fn stopped_work_is_tried_before_new_work() {
    use crate::limit_move as moves;
    let (h, app) = open_house(false, Some(ROOMY)).await;
    h.runtime.0.lock().unwrap().sends_as_user = true;
    let first = moves::started(&h, &app, 10, "opus").await;
    moves::stop_by_limit(&h, &first, "t1");
    h.service.pump_runtime();
    assert_eq!(start(&h, &app, 11).await["reason"], "usage");
    let ran = || starts(&h, "を実装する").len();
    let resumed = || moves::sent_to(&h, &first, "同じ会話で続けます");
    // 続きを送る定期の処理より先に、始める見回りが来る。
    h.clock.0.fetch_add(3_660, Ordering::SeqCst);
    h.service.start_ready_tracks().unwrap();
    assert_eq!((resumed(), ran()), (1, 1));
    h.clock.0.fetch_add(300, Ordering::SeqCst);
    h.service.start_ready_tracks().unwrap();
    assert_eq!((resumed(), ran()), (1, 2));
}

/// 上限が 0 でも、利用枠が切れて止まった作業は、次のアカウントで続ける。
#[tokio::test]
async fn work_stopped_by_a_limit_moves_on_whatever_the_cap_is() {
    use crate::limit_move as moves;
    let (h, app) = moves::deck(r#"["team", "default"]"#).await;
    let first = moves::started(&h, &app, 1, "opus").await;
    cap(&h, 0);
    moves::stop_by_limit(&h, &first, "t1");
    moves::look(&h);
    assert_eq!(moves::starts(&h).len(), 2);
}

/// 同じ Track の別の Issue の頼みは、区画待ちで残したその頼み自身の指示は済ませ、利用者が最初の Issue に付けた自動の開始は
/// 済ませない。
#[tokio::test]
async fn an_ask_for_another_issue_leaves_only_the_start_the_user_set() {
    use crate::limit_resume::{start_issue, two_issues};
    for by_user in [false, true] {
        let (h, app) = crate::limit_move::deck(r#"["team", "default"]"#).await;
        let id = two_issues(&h).await;
        let mut holder = card_of(&h.state().await, 2).track;
        if by_user {
            move_to(&h, 2, Column::Done, "before-done").await;
            let set = SetTrackAfterRequest {
                after: vec![holder.id],
                auto_start: true,
                prompt: Some("利用者の指示".into()),
                idempotency_key: key("set"),
            };
            let path = format!("/v2/tracks/{id}/after");
            let _: Track = read(h.post(&path, &set).await).await;
        } else {
            holder.lanes = vec!["tracks".into()];
            holder.tags.push(Tag("refactor".into()));
            holder.column = Column::InProgress;
            let mut track = card_of(&h.state().await, 1).track;
            track.lanes = vec!["tracks".into()];
            h.emit([holder, track].map(DeckEvent::TrackUpdated).into());
            let held = start_issue(&app, &id, 3, "opus").await;
            assert_eq!(held["status"], "waiting", "{held}");
            move_to(&h, 2, Column::Done, "free").await;
        }
        let asked = start_issue(&app, &id, 3, "opus").await;
        assert_eq!(asked["status"], "done", "{asked}");
        let track = card_of(&h.state().await, 1).track;
        let left = track.auto_start.unwrap().started.is_none();
        assert_eq!(left, by_user);
    }
}

/// 枠切れで止まった会話の続きを待つ作業を、bot が頼み直してすぐ始まれば、番の来ていた自動の開始も済む。
#[tokio::test]
async fn an_ask_that_replaces_the_continuation_also_replaces_the_automatic_start() {
    use crate::limit_move as moves;
    let (h, app) = moves::deck(r#"["team", "default"]"#).await;
    let first = moves::started(&h, &app, 1, "opus").await;
    let mut track = card_of(&h.state().await, 1).track;
    track.lanes = vec!["tracks".into()];
    track.auto_start = Some(AutoStart {
        prompt: Some("古い指示".into()),
        started: None,
    });
    h.emit(vec![DeckEvent::TrackUpdated(track)]);
    moves::stop_by_limit(&h, &first, "t1");
    let done = moves::ask_start(&h, &app, 1, "sonnet").await;
    assert_eq!(done["status"], "done", "{done}");
    moves::look(&h);
    let calls = format!("{:?}", h.runtime.calls());
    assert!(!calls.contains("古い指示"), "{calls}");
}

/// 止まった作業が次のアカウントを待つ間に、同じ Track の別の Issue の作業を頼んだら、上限を見て、始めたことも記録に
/// 残す（#1719）。
#[tokio::test]
async fn another_issue_beside_a_waiting_move_counts_as_a_new_start() {
    use crate::limit_move as moves;
    use crate::limit_resume::{start_issue, two_issues};
    for max in [1, 5] {
        let (h, app) = moves::deck(r#"["team", "default"]"#).await;
        let track = two_issues(&h).await;
        let first = start_issue(&app, &track, 1, "opus").await;
        let first = SessionId(first["session"].as_str().unwrap().into());
        moves::started(&h, &app, 2, "opus").await;
        cap(&h, max);
        // 続けて始めたところでは、機械の重さが測れるまで待つ。
        h.advance(180);
        moves::stop_by_limit(&h, &first, "t1");
        assert!(h.service.limit_moved(&first));
        let asked = start_issue(&app, &track, 3, "sonnet").await;
        let begun = log(&h).iter().filter(|e| e["kind"] == "started").count();
        if max == 1 {
            assert_eq!(asked["status"], "waiting", "{asked}");
            assert_eq!(begun, 2, "{:?}", log(&h));
        } else {
            assert_eq!(asked["status"], "done", "{asked}");
            assert_eq!(begun, 3, "{:?}", log(&h));
            assert!(h.service.limit_moved(&first), "止まった作業の待ちは残る");
        }
    }
}

/// 利用者が前の Track を待たせた作業は、枠切れで止まっても、待たずに次のアカウントで続けない。
#[tokio::test]
async fn held_work_stopped_by_a_limit_does_not_move_on_before_its_turn() {
    use crate::limit_move as moves;
    let (h, app) = moves::deck(r#"["team", "default"]"#).await;
    let first = moves::started(&h, &app, 1, "opus").await;
    let hold = SetTrackAfterRequest {
        after: vec![TrackId(track_id(&h, 2).await)],
        auto_start: true,
        prompt: Some("先のものを取り込んで続ける".into()),
        idempotency_key: key("hold"),
    };
    let path = format!("/v2/tracks/{}/after", track_id(&h, 1).await);
    let _: Track = read(h.post(&path, &hold).await).await;
    moves::stop_by_limit(&h, &first, "t1");
    moves::look(&h);
    assert_eq!(moves::starts(&h).len(), 1);
}

/// 停止中は、見回らなくても、待っているわけが停止だと札と bot の一覧に出る。再開すれば戻る。まだ番でない作業は、前の Track を
/// 待っていると言う（#2165）。
#[tokio::test]
async fn waiting_work_says_that_the_bot_is_paused() {
    let (h, app) = one_slot(None).await;
    begin(&h, &app, 1).await;
    assert_eq!(start(&h, &app, 2).await["reason"], "host");
    let (more, other) = open_house(false, Some(ROOMY)).await;
    cap(&more, 1);
    begin(&more, &other, 10).await;
    auto(&more, 11, "11 をやる").await;
    more.service.start_ready_tracks().unwrap();
    for (h, app, issue, before) in [
        (&h, &app, 2, "ホストの空き待ち"),
        (&more, &other, 11, "この企画の上限"),
    ] {
        let label = badge(h, issue).await.unwrap();
        assert!(label.contains(before), "{label}");
        pause_bot(h);
        let rev = h.state().await.rev;
        h.service.start_ready_tracks().unwrap();
        let shown = h.state().await.rev;
        assert!(shown > rev, "開いている画面に出し直す");
        h.service.start_ready_tracks().unwrap();
        assert_eq!(h.state().await.rev, shown, "変わらなければ出し直さない");
        let label = badge(h, issue).await.unwrap();
        assert!(label.contains("bot の停止中"), "{label}");
        let (_, text) = tool(app, "project-p", "deck_state", json!({})).await;
        assert!(text.contains(r#""start_wait":"paused""#), "{text}");
        resume_bot(h);
        h.service.start_ready_tracks().unwrap();
        let label = badge(h, issue).await.unwrap();
        assert!(label.contains(before), "{label}");
    }
}

/// 前の Track が終わった直後に止めても、「まもなく自動で開始」と言わない。まだ番でなければ、前の Track を待つと言う。
#[tokio::test]
async fn paused_work_does_not_say_it_starts_soon() {
    let (h, _app) = open_house(false, Some(ROOMY)).await;
    auto(&h, 11, "11 をやる").await;
    assert!(badge(&h, 11).await.unwrap().contains("まもなく"));
    let after = SetTrackAfterRequest {
        after: vec![TrackId(track_id(&h, 11).await)],
        auto_start: true,
        prompt: None,
        idempotency_key: key("after-12"),
    };
    let path = format!("/v2/tracks/{}/after", track_id(&h, 12).await);
    let _: Track = read(h.post(&path, &after).await).await;
    pause_bot(&h);
    assert_eq!(
        badge(&h, 11).await.unwrap(),
        "bot の停止中（再開したら自動で開始）"
    );
    assert!(badge(&h, 12).await.unwrap().starts_with("待ち："));
}

/// 停止中に前の Track が終わったら、札も bot の一覧も、停止を待っていると言う。
#[tokio::test]
async fn paused_work_whose_turn_comes_waits_for_the_bot() {
    let (h, app) = open_house(false, Some(ROOMY)).await;
    let after = SetTrackAfterRequest {
        after: vec![TrackId(track_id(&h, 11).await)],
        auto_start: true,
        prompt: None,
        idempotency_key: key("after-12"),
    };
    let path = format!("/v2/tracks/{}/after", track_id(&h, 12).await);
    let _: Track = read(h.post(&path, &after).await).await;
    h.service.start_ready_tracks().unwrap();
    pause_bot(&h);
    let waits = async || {
        let (_, text) = tool(&app, "project-p", "deck_state", json!({})).await;
        let state: Value = serde_json::from_str(&text).unwrap();
        let id = json!(track_id(&h, 12).await);
        let mut tracks = state["tracks"].as_array().unwrap().iter();
        tracks.find(|t| t["id"] == id).unwrap()["start_wait"].clone()
    };
    assert_eq!(waits().await, "before");
    move_to(&h, 11, Column::Done, "done").await;
    h.service.start_ready_tracks().unwrap();
    assert!(badge(&h, 12).await.unwrap().contains("bot の停止中"));
    assert_eq!(waits().await, "paused");
}

/// 上限が0件の企画では、待てば始まるとは返さない（#2165）。
#[tokio::test]
async fn an_ask_in_a_project_that_never_starts_says_so() {
    let (h, app) = open_house(false, Some(ROOMY)).await;
    cap(&h, 0);
    let held = start(&h, &app, 10).await;
    let text = held["message"].as_str().unwrap();
    assert_eq!(held["reason"], "project_cap");
    assert!(text.contains("上限0件") && text.contains("作業用を始める"));
    assert!(!text.contains("なりしだい"), "{text}");
    // 止めても、再開すれば始まるとは言わない。
    h.service.start_ready_tracks().unwrap();
    pause_bot(&h);
    assert!(badge(&h, 10).await.unwrap().contains("上限0件"));
    let (h, app) = open_house(false, Some(ROOMY)).await;
    cap(&h, 1);
    begin(&h, &app, 11).await;
    let held = start(&h, &app, 12).await;
    let text = held["message"].as_str().unwrap();
    assert!(text.contains("なりしだい"), "{text}");
}

/// `issue` の Track を、`before` の Track の後ろに置き、自動で始める設定にする。
async fn put_after(h: &Harness, issue: u32, before: &[u32]) {
    let mut after = Vec::new();
    for before in before {
        after.push(TrackId(track_id(h, *before).await));
    }
    let request = SetTrackAfterRequest {
        after,
        auto_start: true,
        prompt: None,
        idempotency_key: key(&format!("put-{issue}")),
    };
    let path = format!("/v2/tracks/{}/after", track_id(h, issue).await);
    let _: Track = read(h.post(&path, &request).await).await;
}

/// #10 の自動の開始の結果を `error` にする。
async fn set_started(h: &Harness, error: Option<&str>) {
    let mut track = card_of(&h.state().await, 10).track;
    track.auto_start = error.map(|error| AutoStart {
        prompt: None,
        started: Some(AutoStarted {
            at: h.clock.now(),
            session: None,
            error: Some(error.into()),
        }),
    });
    h.emit(vec![DeckEvent::TrackUpdated(track)]);
}

/// 待っている前の Track が止まると、待つ側の札にも種類が出る。直れば消える。開いている画面へは、変わったときだけ出し直す。
/// 待っている作業が始まることはない（#1450）。
#[tokio::test]
async fn waiting_work_says_what_is_wrong_with_the_track_before_it() {
    const PLAIN: &str = "（merge 後に自動で開始）";
    for case in [
        "失敗が続いて停止中",
        "自動の開始に失敗",
        "利用者の答え待ち",
        "作業が動いていない",
    ] {
        let (h, app) = open_house(false, Some(ROOMY)).await;
        put_after(&h, 11, &[10]).await;
        let title = card_of(&h.state().await, 10).track.title;
        let look = || h.service.start_ready_tracks().unwrap();
        let plain = format!("待ち：「{title}」{PLAIN}");
        assert_eq!(badge(&h, 11).await.unwrap(), plain, "{case}");
        let mut session = SessionId(String::new());
        if case != "自動の開始に失敗" {
            session = SessionId(begin(&h, &app, 10).await);
        }
        look();
        assert_eq!(badge(&h, 11).await.unwrap(), plain, "{case}: 動いている間");
        let rev = h.state().await.rev;
        match case {
            "失敗が続いて停止中" => {
                (0..3).for_each(|_| crate::track_attempts::fail(&h, &session));
            }
            "自動の開始に失敗" => set_started(&h, Some("作業フォルダを用意できない")).await,
            "利用者の答え待ち" => {
                put_state(&h, &session.0, SessionState::WaitingPermission)
            }
            _ => {
                move_to(&h, 10, Column::InProgress, "wip").await;
                put_state(&h, &session.0, SessionState::Idle);
                h.service.watch_stalls().unwrap();
                h.advance(30 * 60);
                h.service.watch_stalls().unwrap();
            }
        }
        look();
        let told = h.state().await;
        assert!(told.rev > rev);
        let label = badge(&h, 11).await.unwrap();
        assert_eq!(label, format!("待ち：「{title}」（{case}）"));
        for _ in 0..3 {
            look();
        }
        assert_eq!(
            h.state().await.rev,
            told.rev,
            "{case}: 変わらなければ出し直さない"
        );
        assert!(
            starts(&h, "#11").is_empty()
                && card_of(&told, 11)
                    .track
                    .auto_start
                    .unwrap()
                    .started
                    .is_none()
        );

        match case {
            "失敗が続いて停止中" => {
                let request = StartSessionRequest {
                    target: BindingTarget::Track(TrackId(track_id(&h, 10).await)),
                    ..start_request(SessionRole::Work, "again")
                };
                let _: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
            }
            "自動の開始に失敗" => set_started(&h, None).await,
            "利用者の答え待ち" => put_state(&h, &session.0, SessionState::Working),
            _ => {
                put_state(&h, &session.0, SessionState::Working);
                h.advance(5 * 60);
                h.service.watch_stalls().unwrap();
            }
        }
        look();
        assert_eq!(badge(&h, 11).await.unwrap(), plain, "{case}: 直った");
    }
}

/// 止まりの見張りが利用者に知らせても、答えを待っているとは言わない。失敗で終わったまま始め直されない作業も同じで、いくつかを
/// まとめた知らせでも変わらない。
#[tokio::test]
async fn a_stall_notice_is_not_shown_as_waiting_for_an_answer() {
    for (stopped, others) in [
        (SessionState::Idle, 0),
        (SessionState::Failed, 0),
        (SessionState::Failed, 1),
    ] {
        let case = format!("{stopped:?} ほか{others}件");
        let (h, app) = open_house(false, Some(ROOMY)).await;
        put_after(&h, 11, &[10]).await;
        let title = card_of(&h.state().await, 10).track.title;
        for issue in [10, 12].into_iter().take(1 + others) {
            let id = begin(&h, &app, issue).await;
            move_to(&h, issue, Column::InProgress, &format!("wip-{issue}")).await;
            put_state(&h, &id, stopped);
        }
        let mut shown = BTreeSet::new();
        for _ in 0..20 {
            h.advance(5 * 60);
            h.service.watch_stalls().unwrap();
            shown.insert(badge(&h, 11).await.unwrap());
        }
        let state = h.state().await;
        let told = state.attention.iter();
        let told: Vec<_> = told
            .filter(|a| a.status == AttentionStatus::Open && a.id.0.starts_with("stall:"))
            .collect();
        assert_eq!(told.len(), 1, "{case}");
        assert_eq!(told[0].session.is_none(), others > 0, "{case}");
        let plain = format!("待ち：「{title}」（merge 後に自動で開始）");
        let left = format!("待ち：「{title}」（作業が動いていない）");
        assert_eq!(badge(&h, 11).await.as_ref(), Some(&left), "{case}");
        assert_eq!(shown, BTreeSet::from([plain, left]), "{case}");
    }
}

/// 失敗で終わったままなら、利用者が知らせを閉じても、別の Track の知らせが先に開いていても出し続ける。PR が開くか、始め直せば、
/// その会話の手が空いても出さない。
#[tokio::test]
async fn a_failed_session_is_shown_until_the_work_goes_on() {
    for other_first in [false, true] {
        let (h, app) = open_house(false, Some(ROOMY)).await;
        put_after(&h, 11, &[10]).await;
        let watch = |minutes: i64| {
            for _ in 0..minutes / 5 {
                h.advance(5 * 60);
                h.service.watch_stalls().unwrap();
            }
        };
        let first = begin(&h, &app, 10).await;
        move_to(&h, 10, Column::InProgress, "wip-10").await;
        if other_first {
            let other = begin(&h, &app, 12).await;
            move_to(&h, 12, Column::InProgress, "wip-12").await;
            put_state(&h, &other, SessionState::Failed);
            watch(50);
        }
        put_state(&h, &first, SessionState::Failed);
        watch(50);
        let left = "（作業が動いていない）";
        assert!(
            badge(&h, 11).await.unwrap().ends_with(left),
            "{other_first}"
        );
        let state = h.state().await;
        let open = |a: &&AttentionItem| {
            a.status == AttentionStatus::Open && a.id.0.starts_with("stall:session:")
        };
        let told: Vec<_> = state.attention.iter().filter(open).collect();
        assert_eq!(told.len(), 1, "{other_first}");
        let dismiss = AttentionAnswer::Dismiss(DismissAnswer { reason: None });
        let closed = answer(&h, &told[0].id, dismiss, "close").await;
        assert!(closed.status().is_success());
        watch(60);
        assert!(
            badge(&h, 11).await.unwrap().ends_with(left),
            "{other_first}"
        );

        for (state, ci, shown) in [
            (PrState::Draft, CiState::Failed, true),
            (PrState::Open, CiState::Failed, true),
            (PrState::Open, CiState::Passed, false),
            (PrState::Closed, CiState::Passed, true),
        ] {
            {
                let mut works = h.works.lock().unwrap();
                let ten = works.works.iter_mut().find(|w| w.work.issue.0 == 10);
                let mut now = pr(state);
                now.ci = Some(ci);
                ten.unwrap().pr = Some(now);
            }
            h.service.poll_works().unwrap();
            let label = badge(&h, 11).await.unwrap();
            assert_eq!(label.ends_with(left), shown, "{state:?} {ci:?}: {label}");
        }

        // 見張りが次に回る前に、始め直した会話の手が空いた。
        let again = begin(&h, &app, 10).await;
        put_state(&h, &again, SessionState::Idle);
        let label = badge(&h, 11).await.unwrap();
        assert!(!label.ends_with(left), "{label}");

        // あとから始めた会話が先に終わっていても、残った会話の失敗を出す。
        put_state(&h, &again, SessionState::Done);
        put_state(&h, &first, SessionState::Working);
        watch(10);
        put_state(&h, &first, SessionState::Failed);
        watch(50);
        let label = badge(&h, 11).await.unwrap();
        assert!(label.ends_with(left), "{other_first}: {label}");
    }
}

/// 自動の開始に失敗しても、別の形で進んで PR が開いていれば、もう失敗とは言わない。
#[tokio::test]
async fn a_failed_start_is_not_shown_once_a_pr_is_open() {
    let (h, _app) = open_house(false, Some(ROOMY)).await;
    put_after(&h, 11, &[10]).await;
    set_started(&h, Some("用意できない")).await;
    let failed = "（自動の開始に失敗）";
    assert!(badge(&h, 11).await.unwrap().ends_with(failed));
    for (state, shown) in [(PrState::Open, false), (PrState::Closed, true)] {
        {
            let mut works = h.works.lock().unwrap();
            let ten = works.works.iter_mut().find(|w| w.work.issue.0 == 10);
            ten.unwrap().pr = Some(pr(state));
        }
        h.service.poll_works().unwrap();
        let label = badge(&h, 11).await.unwrap();
        assert_eq!(label.ends_with(failed), shown, "{label}");
    }
}

/// Done に入った待つ側には、前の Track の問題を出さない。
#[tokio::test]
async fn a_done_card_does_not_show_the_trouble_before_it() {
    let (h, _app) = open_house(false, Some(ROOMY)).await;
    put_after(&h, 11, &[10]).await;
    set_started(&h, Some("用意できない")).await;
    let failed = "（自動の開始に失敗）";
    assert!(badge(&h, 11).await.unwrap().ends_with(failed));
    move_to(&h, 11, Column::Done, "done").await;
    let label = badge(&h, 11).await.unwrap_or_default();
    assert!(!label.contains(failed), "{label}");
}

/// 前の Track の問題が変わったら、その Track に何も起きなくても、待つ側のカードを1回出し直す。
#[tokio::test]
async fn the_card_waiting_for_a_troubled_track_is_shown_again_once() {
    let (h, app) = open_house(false, Some(ROOMY)).await;
    put_after(&h, 11, &[10]).await;
    let first = begin(&h, &app, 10).await;
    h.service.start_ready_tracks().unwrap();
    put_state(&h, &first, SessionState::WaitingInput);
    let rev = h.state().await.rev;
    h.service.start_ready_tracks().unwrap();
    let shown = h.state().await.rev;
    assert!(shown > rev);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(h.state().await.rev, shown);
}

/// 前の Track がいくつもあれば、問題のあるものを先に、重いものから出す。終わった前の Track の問題は出さない。採用していない
/// ことは、問題があっても残す。
#[tokio::test]
async fn the_most_serious_trouble_is_shown_first() {
    let (h, app) = open_house(false, Some(ROOMY)).await;
    put_after(&h, 14, &[11, 12, 10]).await;
    let titles = |state: &StateSnapshot, n| card_of(state, n).track.title;
    let state = h.state().await;
    let twelve = begin(&h, &app, 12).await;
    put_state(&h, &twelve, SessionState::WaitingInput);
    let label = badge(&h, 14).await.unwrap();
    let asking = format!(
        "待ち：「{}」（利用者の答え待ち）ほか2件",
        titles(&state, 12)
    );
    assert_eq!(label, asking);
    set_started(&h, Some("用意できない")).await;
    let failed = format!(
        "待ち：「{}」（自動の開始に失敗）ほか2件",
        titles(&state, 10)
    );
    assert_eq!(badge(&h, 14).await.unwrap(), failed);
    move_to(&h, 14, Column::Idea, "idea").await;
    let label = badge(&h, 14).await.unwrap();
    assert_eq!(label, failed + "（Todo にすると、merge 後に自動で開始）");
    move_to(&h, 14, Column::Todo, "todo").await;
    move_to(&h, 10, Column::Done, "done").await;
    let asking = asking.replace("ほか2件", "ほか1件");
    assert_eq!(badge(&h, 14).await.unwrap(), asking);
}
