//! 待っている作業に今の決まりを当て直し、許しがなければ止めて1回だけ聞く（#236）。

use deck_agent::RateLimitKind;
use serde_json::json;

use crate::common::*;
use crate::limit_move::{HERE, TEAM_FIRST, ask_start, deck_with, limit, started, stop_by_limit};
use crate::limit_resume::{start_issue, two_issues};
use crate::start_queue::*;

const PREFIX: &str = "start-wait:";

fn pick(index: u32) -> AttentionAnswer {
    AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![index],
        edits: None,
        reason: None,
    })
}

/// 開いている「始めてよいですか」。
async fn asks(h: &Harness) -> Vec<AttentionItem> {
    let open = h.state().await.attention.into_iter();
    open.filter(|item| item.id.0.starts_with(PREFIX)).collect()
}

async fn mode(h: &Harness, mode: ApprovalMode, k: &str) {
    set_mode(h, DotWriteKind::StartSession, mode, k).await;
}

/// 10秒ごとの見回りを `times` 回。
fn look(h: &Harness, times: usize) {
    for _ in 0..times {
        h.advance(10);
        h.service.start_ready_tracks().unwrap();
    }
}

async fn shown(h: &Harness) -> Delegation {
    read(h.get(DELEGATION_PATH).await).await
}

async fn move_to(h: &Harness, issue: u32, column: Column, k: &str) {
    let update = UpdateTrackRequest {
        column: Some(column),
        ..track_change(k)
    };
    let path = format!("/v2/tracks/{}", track_id(h, issue).await);
    assert!(h.post(&path, &update).await.status().is_success());
}

/// 待つ所。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// ホストの空き。
    Host,
    /// 同じ区画の #1。
    Lane,
}

/// #1 が動いていて、bot の頼んだ #2 が待っている Deck。
struct Waits {
    h: Harness,
    app: Router,
    first: String,
    place: Place,
}

impl Waits {
    async fn at(place: Place) -> Self {
        let (h, app) = match place {
            Place::Host => one_slot(None).await,
            Place::Lane => {
                let (h, app) = open_queue(devices()).await;
                monitor(&h, ROOMY);
                (h, app)
            }
        };
        let waits = Self {
            first: started_session(&Self::ask(&h, &app, place, 1).await),
            h,
            app,
            place,
        };
        put_state(&waits.h, &waits.first, SessionState::Working);
        let held = waits.ask_again().await;
        assert_eq!(held["status"], "waiting", "{held}");
        waits
    }

    async fn ask(h: &Harness, app: &Router, place: Place, issue: u32) -> serde_json::Value {
        let mut args = json!({
            "track": track_id(h, issue).await,
            "prompt": format!("#{issue} を実装する"),
        });
        if place == Place::Lane {
            args["lanes"] = json!(["tracks"]);
        }
        let (is_error, text) = tool(app, "project-p", "start_track_session", args).await;
        assert!(!is_error, "{text}");
        serde_json::from_str(&text).unwrap()
    }

    async fn ask_again(&self) -> serde_json::Value {
        Self::ask(&self.h, &self.app, self.place, 2).await
    }

    /// #1 が終わり、#2 の番が来る。
    async fn free(&self) {
        put_state(&self.h, &self.first, SessionState::Idle);
        if self.place == Place::Lane {
            move_to(&self.h, 1, Column::Done, "done-1").await;
        }
    }

    fn started(&self) -> usize {
        starts(&self.h, "#2 を実装する").len()
    }

    async fn only_ask(&self) -> AttentionItem {
        let mut open = asks(&self.h).await;
        assert_eq!(open.len(), 1, "{:?} {open:?}", self.place);
        open.remove(0)
    }

    async fn answer(&self, given: AttentionAnswer, k: &str) -> Response {
        let ask = self.only_ask().await;
        answer(&self.h, &ask.id, given, k).await
    }
}

/// 番が来る前でも1つだけ聞き、空いても始めない。「始めてよい」のあと、番が来た見回りで1回だけ始まる。
#[tokio::test]
async fn a_wait_without_permission_is_asked_once_and_starts_after_a_yes() {
    for place in [Place::Host, Place::Lane] {
        let waits = Waits::at(place).await;
        let h = &waits.h;
        look(h, 1);
        assert!(asks(h).await.is_empty(), "許しがある間は聞かない");
        let before = shown(h).await;
        assert_eq!(before.waits_unpermitted, 0);
        assert_eq!(before.waits[0].basis, Some(ActBasis::ProjectSetting));

        mode(h, ApprovalMode::Manual, "manual").await;
        look(h, 3);
        let ask = waits.only_ask().await;
        assert_eq!(ask.work, Some(work_ref(2)));
        assert_eq!(ask.options.len(), 2);
        assert!(ask.premise.unwrap().contains("#2 を実装する"));
        let label = badge(h, 2).await.unwrap();
        assert!(label.contains("承認を待っています"), "{place:?} {label}");
        let now = shown(h).await;
        assert_eq!(now.waits_unpermitted, 1);
        let [wait] = now.waits.as_slice() else {
            panic!("{now:?}");
        };
        assert_eq!((wait.basis, wait.reason), (None, Some(StartWait::Approval)));
        assert_eq!(wait.ask.as_ref(), Some(&ask.id));
        assert_eq!(wait.issue, "o/r#2");

        for (given, k) in [
            (
                AttentionAnswer::Text(TextAnswer {
                    text: "はい".into(),
                }),
                "text",
            ),
            (
                AttentionAnswer::Dismiss(DismissAnswer { reason: None }),
                "dismiss",
            ),
        ] {
            assert!(waits.answer(given, k).await.status().is_client_error());
        }
        assert!(waits.answer(pick(0), "yes").await.status().is_success());
        look(h, 2);
        assert_eq!(waits.started(), 0, "空くまで始めない");
        assert_eq!(shown(h).await.waits[0].basis, Some(ActBasis::UserApproved));
        assert!(!badge(h, 2).await.unwrap().contains("承認"));
        waits.free().await;
        look(h, 3);
        assert_eq!(waits.started(), 1, "{place:?}");
        assert!(asks(h).await.is_empty());
        assert!(shown(h).await.waits.is_empty());
    }
}

/// 企画の判断待ちが多くて新しい作業を止めていても、聞くのは止めない。
#[tokio::test]
async fn a_project_held_by_its_questions_is_still_asked() {
    let waits = Waits::at(Place::Host).await;
    let h = &waits.h;
    let many = (0..30).map(|n| {
        let mut item = attention(&format!("q{n}"), AttentionKind::Decision);
        item.work = Some(work_ref(1));
        DeckEvent::AttentionOpened(item)
    });
    h.emit(many.collect());
    look(h, 1);
    let reason = shown(h).await.waits[0].reason;
    assert_eq!(reason, Some(StartWait::Attention));
    mode(h, ApprovalMode::Manual, "manual").await;
    waits.free().await;
    look(h, 3);
    waits.only_ask().await;
    assert_eq!(waits.started(), 0);
}

/// 答えがなければ、空いても始まらない。許しが戻れば Deck が閉じ、また切れたら聞き直す。
#[tokio::test]
async fn the_ask_follows_the_permission() {
    for place in [Place::Host, Place::Lane] {
        let waits = Waits::at(place).await;
        let h = &waits.h;
        mode(h, ApprovalMode::Manual, "manual").await;
        waits.free().await;
        look(h, 3);
        assert_eq!(waits.started(), 0);
        let first = waits.only_ask().await.id;

        crate::bot_control::pause(&h.service);
        mode(h, ApprovalMode::Auto, "auto-2").await;
        look(h, 2);
        assert_eq!(waits.started(), 0, "bot の停止中は始めない");
        assert_eq!(waits.only_ask().await.id, first, "停止中は閉じない");
        crate::bot_control::carry_on(&h.service);
        mode(h, ApprovalMode::Manual, "manual-2").await;
        look(h, 1);
        assert_eq!(waits.only_ask().await.id, first);

        if place == Place::Host {
            put_state(h, &waits.first, SessionState::Working);
        }
        mode(h, ApprovalMode::Auto, "auto-3").await;
        look(h, 1);
        if place == Place::Host {
            assert!(asks(h).await.is_empty());
            mode(h, ApprovalMode::Manual, "manual-3").await;
            look(h, 2);
            assert_ne!(waits.only_ask().await.id, first, "もう一度1つだけ聞く");
            mode(h, ApprovalMode::Auto, "auto-4").await;
            put_state(h, &waits.first, SessionState::Idle);
            look(h, 2);
        }
        assert_eq!(waits.started(), 1, "{place:?}");
        assert!(asks(h).await.is_empty());
    }
}

/// 「待ちをやめる」で、待ちと、Deck が足した前の Track が外れる。二度と聞かず、始まらず、bot に伝わる。
#[tokio::test]
async fn a_no_ends_the_wait() {
    for place in [Place::Host, Place::Lane] {
        let waits = Waits::at(place).await;
        let h = &waits.h;
        if place == Place::Lane {
            assert_eq!(card_of(&h.state().await, 2).track.after.len(), 1);
        }
        h.trick_titles();
        mode(h, ApprovalMode::Manual, "manual").await;
        look(h, 1);
        assert!(waits.answer(pick(1), "no").await.status().is_success());
        let track = card_of(&h.state().await, 2).track;
        assert!(
            track.after.is_empty() && track.auto_start.is_none(),
            "{track:?}"
        );
        let label = badge(h, 2).await.unwrap_or_default();
        assert!(!label.contains("承認"), "{label}");
        waits.free().await;
        look(h, 3);
        assert_eq!(waits.started(), 0);
        assert!(asks(h).await.is_empty());
        assert!(shown(h).await.waits.is_empty());
        let told = format!("{:?}", h.runtime.calls());
        assert!(told.contains("始めるのをやめました"), "{place:?} {told}");
        h.assert_told_titles_inside("始めるのをやめました");

        mode(h, ApprovalMode::Auto, "auto-2").await;
        assert_eq!(waits.ask_again().await["status"], "done", "頼み直せる");
    }
}

/// 利用者が決めた待ちは、企画の設定が「手動」でも聞かない。指示を bot が書き換えたら聞く。
#[tokio::test]
async fn what_the_user_decided_is_not_asked_again() {
    // 1件ずつ許可したもの。
    for place in [Place::Host, Place::Lane] {
        let waits = Waits::at(place).await;
        let h = &waits.h;
        mode(h, ApprovalMode::Manual, "manual").await;
        let asked = waits.ask_again().await;
        assert_eq!(asked["status"], "awaiting_approval", "{asked}");
        let id = AttentionId(asked["attention"].as_str().unwrap().into());
        assert!(answer(h, &id, allow(), "allow").await.status().is_success());
        look(h, 2);
        assert!(asks(h).await.is_empty(), "{place:?}");
        assert_eq!(waits.started(), 0);
        waits.free().await;
        look(h, 2);
        assert_eq!(waits.started(), 1, "{place:?}");
    }
    // 画面で付けた自動の開始。
    let (h, app) = one_slot(None).await;
    mode(&h, ApprovalMode::Manual, "manual").await;
    let after = SetTrackAfterRequest {
        after: vec![TrackId(track_id(&h, 1).await)],
        auto_start: true,
        prompt: Some("利用者の指示".into()),
        idempotency_key: key("by-user"),
    };
    let path = format!("/v2/tracks/{}/after", track_id(&h, 2).await);
    let _: Track = read(h.post(&path, &after).await).await;
    look(&h, 2);
    assert!(asks(&h).await.is_empty());
    assert_eq!(shown(&h).await.waits[0].basis, Some(ActBasis::UserSet));
    let mut track = card_of(&h.state().await, 2).track;
    track.auto_start.as_mut().unwrap().prompt = Some("別の指示".into());
    h.emit(vec![DeckEvent::TrackUpdated(track.clone())]);
    look(&h, 2);
    assert_eq!(asks(&h).await.len(), 1);
    track.auto_start.as_mut().unwrap().prompt = Some("利用者の指示".into());
    h.emit(vec![DeckEvent::TrackUpdated(track)]);
    move_to(&h, 1, Column::Done, "done-1").await;
    look(&h, 2);
    assert_eq!(starts(&h, "利用者の指示").len(), 1);
    assert!(asks(&h).await.is_empty());
    drop(app);
}

/// 利用者の自動の開始が待つ間に、bot の「今始める」が先に始まっても、残った自動の開始は利用者のもの。聞かずに届く。
#[tokio::test]
async fn the_users_wait_stays_the_users_after_the_bot_started_first() {
    let (h, app) = open_queue(devices()).await;
    monitor(&h, ROOMY);
    let after = SetTrackAfterRequest {
        after: vec![TrackId(track_id(&h, 1).await)],
        auto_start: true,
        prompt: Some("利用者の指示".into()),
        idempotency_key: key("by-user"),
    };
    let path = format!("/v2/tracks/{}/after", track_id(&h, 2).await);
    let _: Track = read(h.post(&path, &after).await).await;
    let begun = started_session(&start(&h, &app, 2).await);
    mode(&h, ApprovalMode::Manual, "manual").await;
    look(&h, 2);
    assert!(asks(&h).await.is_empty());
    assert_eq!(shown(&h).await.waits[0].basis, Some(ActBasis::UserSet));
    put_state(&h, &begun, SessionState::Idle);
    move_to(&h, 1, Column::Done, "done-1").await;
    look(&h, 2);
    let begun = SessionId(begun);
    assert_eq!(crate::limit_move::sent_to(&h, &begun, "利用者の指示"), 1);
}

/// 採用していない待ちは聞かず、始めない。Todo に戻すと聞く。
#[tokio::test]
async fn a_wait_out_of_the_adopted_columns_is_not_asked() {
    let waits = Waits::at(Place::Lane).await;
    let h = &waits.h;
    mode(h, ApprovalMode::Manual, "manual").await;
    look(h, 1);
    let first = waits.only_ask().await.id;
    move_to(h, 2, Column::Idea, "idea").await;
    waits.free().await;
    look(h, 2);
    assert!(asks(h).await.is_empty());
    assert_eq!(shown(h).await.waits_unpermitted, 0);
    move_to(h, 2, Column::Todo, "todo").await;
    look(h, 2);
    assert_ne!(waits.only_ask().await.id, first);
    assert_eq!(waits.started(), 0);
}

/// 昼に聞いて答えのないものは、夜の許しで始まり、朝のまとめに載る。夜の間は、新しく聞かない。
#[tokio::test]
async fn at_night_the_wait_goes_on_and_is_listed_in_the_morning() {
    for (place, asked_before) in [
        (Place::Host, true),
        (Place::Host, false),
        (Place::Lane, true),
        (Place::Lane, false),
    ] {
        let waits = Waits::at(place).await;
        let h = &waits.h;
        mode(h, ApprovalMode::Manual, "manual").await;
        if asked_before {
            look(h, 1);
        }
        crate::overnight::night_until(h, T0 + 3_600);
        look(h, 2);
        assert_eq!(asks(h).await.len(), usize::from(asked_before));
        assert_eq!(shown(h).await.waits[0].basis, Some(ActBasis::Overnight));
        waits.free().await;
        look(h, 2);
        assert_eq!(waits.started(), 1, "{place:?} {asked_before}");
        assert!(asks(h).await.is_empty());
        let act = &shown(h).await.acts[0];
        assert_eq!(
            (act.state, act.basis),
            (ActState::Started, ActBasis::Overnight)
        );
        h.advance(3_600);
        let summary: OvernightSummary = read(h.get("/v2/overnight/summary").await).await;
        let decided: Vec<_> = summary.decided.iter().map(|d| d.id.0.as_str()).collect();
        assert_eq!(decided.len(), usize::from(asked_before), "{decided:?}");
        assert!(decided.iter().all(|id| id.starts_with(PREFIX)));
        assert!(summary.undo.len() == decided.len());
    }
    // 夜が先に終わったら、1つだけ聞く。
    let waits = Waits::at(Place::Lane).await;
    mode(&waits.h, ApprovalMode::Manual, "manual").await;
    crate::overnight::night_until(&waits.h, T0 + 60);
    look(&waits.h, 1);
    waits.h.advance(120);
    waits.h.service.overnight_tick();
    look(&waits.h, 3);
    waits.only_ask().await;
}

/// 問いは「判断待ちが多い」に数えない。数えると、夜の許しで始められる作業まで、答えるまで止まる。
#[tokio::test]
async fn the_ask_does_not_hold_the_project() {
    let waits = Waits::at(Place::Lane).await;
    let h = &waits.h;
    let limit = SetAttentionLimitRequest {
        project: ProjectId("p".into()),
        hold_limit: Some(1),
        daily_target: None,
        idempotency_key: key("limit"),
    };
    let _: AttentionLimits = read(h.post("/v2/attention-limits", &limit).await).await;
    mode(h, ApprovalMode::Manual, "manual").await;
    look(h, 1);
    waits.only_ask().await;
    crate::overnight::night_until(h, T0 + 3_600);
    waits.free().await;
    look(h, 2);
    assert_eq!(waits.started(), 1);
}

/// #1 と #3 の Track で、bot の頼んだ #3 が、#2 の持つ区画を待っている Deck。
async fn third_issue_waits() -> (Harness, Router, TrackId) {
    let (h, app) = open_queue(devices()).await;
    monitor(&h, ROOMY);
    let track = two_issues(&h).await;
    let holder = Waits::ask(&h, &app, Place::Lane, 2).await;
    put_state(&h, &started_session(&holder), SessionState::Working);
    let mut own = card_of(&h.state().await, 1).track;
    own.lanes = vec!["tracks".into()];
    h.emit(vec![DeckEvent::TrackUpdated(own)]);
    let held = start_issue(&app, &track, 3, "opus").await;
    assert_eq!(held["status"], "waiting", "{held}");
    assert_eq!(shown(&h).await.waits[0].issue, "o/r#3");
    (h, app, track)
}

/// #1 の指示で始めた会話。
fn first_work(h: &Harness) -> String {
    starts(h, "#1 を実装する")[0].session_id.clone().unwrap().0
}

/// 答えを待つ間に、同じ Track の別の Issue が始まっても、待ちと問いは残る。許可すれば、始まっている別の Issue の会話へは
/// 送らず、新しい会話で始まる（#1794）。
#[tokio::test]
async fn another_issue_of_the_track_does_not_end_the_wait() {
    let (h, app, track) = third_issue_waits().await;
    mode(&h, ApprovalMode::Manual, "manual").await;
    move_to(&h, 2, Column::Done, "done-2").await;
    look(&h, 1);
    let ask = asks(&h).await.remove(0);
    let other = start_issue(&app, &track, 1, "opus").await;
    let id = AttentionId(other["attention"].as_str().unwrap().into());
    assert!(
        answer(&h, &id, allow(), "allow")
            .await
            .status()
            .is_success()
    );
    assert_eq!(starts(&h, "#1 を実装する").len(), 1);
    look(&h, 2);
    let open: Vec<_> = asks(&h).await.into_iter().map(|item| item.id).collect();
    assert_eq!(open, std::slice::from_ref(&ask.id));
    assert!(starts(&h, "#3 を実装する").is_empty());
    let yes = answer(&h, &ask.id, pick(0), "yes").await;
    assert!(yes.status().is_success());
    look(&h, 2);
    let begun = SessionId(first_work(&h));
    put_state(&h, &begun.0, SessionState::Idle);
    look(&h, 13);
    let told = crate::limit_move::sent_to(&h, &begun, "#3 を実装する");
    assert_eq!((told, starts(&h, "#3 を実装する").len()), (0, 1));
    assert!(shown(&h).await.waits.is_empty());
}

/// ホストの空きを待つ #3 は、同じ Track の #1 が始まっても、始められなくても消えない（#1848）。Issue に紐づかない会話が
/// 始まったら、どの Issue も進め得るので、今までどおり外す。
#[tokio::test]
async fn another_issue_of_the_track_does_not_end_the_wait_for_the_host() {
    for case in ["bot", "bot が失敗", "利用者", "Track だけ"] {
        let (h, app) = one_slot(None).await;
        let track = two_issues(&h).await;
        let holder = started_session(&start(&h, &app, 2).await);
        put_state(&h, &holder, SessionState::Working);
        let held = start_issue(&app, &track, 3, "opus").await;
        assert_eq!(held["status"], "waiting", "{held}");
        let since = shown(&h).await.waits[0].since;
        mode(&h, ApprovalMode::Manual, "manual").await;
        look(&h, 1);
        let ask = asks(&h).await.remove(0);
        put_state(&h, &holder, SessionState::Idle);
        if case.starts_with("bot") {
            let other = start_issue(&app, &track, 1, "opus").await;
            let id = AttentionId(other["attention"].as_str().unwrap().into());
            h.runtime.0.lock().unwrap().fake.fail_start = case == "bot が失敗";
            let given = answer(&h, &id, allow(), "allow").await;
            assert_eq!(given.status().is_success(), case == "bot", "{case}");
            h.runtime.0.lock().unwrap().fake.fail_start = false;
        } else {
            let target = match case {
                "利用者" => BindingTarget::Work(work_ref(1)),
                _ => BindingTarget::Track(track.clone()),
            };
            let request = StartSessionRequest {
                target,
                ..start_request(SessionRole::Work, "by-user")
            };
            let _: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
        }
        look(&h, 2);
        let open: Vec<_> = asks(&h).await.into_iter().map(|item| item.id).collect();
        let waits = shown(&h).await.waits;
        if case == "Track だけ" {
            assert!(open.is_empty() && waits.is_empty(), "{case}");
            continue;
        }
        assert_eq!(open, std::slice::from_ref(&ask.id), "{case}");
        assert_eq!((waits.len(), waits[0].since), (1, since), "{case}");
        assert_eq!(waits[0].issue, "o/r#3");
        let ids = h.launched().into_iter().filter_map(|spec| spec.session_id);
        for id in ids {
            put_state(&h, &id.0, SessionState::Idle);
        }
        let yes = answer(&h, &ask.id, pick(0), "yes").await;
        assert!(yes.status().is_success());
        look(&h, 13);
        assert_eq!(starts(&h, "#3 を実装する").len(), 1, "{case}");
        assert!(shown(&h).await.waits.is_empty(), "{case}");
    }
}

/// 区画 `tracks` を持つ #2 が動いている間に、#3 が順番待ちに、#1 が区画の待ちに入った Track。#2 の会話も返す。
async fn both_wait() -> (Harness, TrackId, String) {
    let (h, app) = one_slot(None).await;
    let track = two_issues(&h).await;
    let holder = started_session(&Waits::ask(&h, &app, Place::Lane, 2).await);
    put_state(&h, &holder, SessionState::Working);
    let held = start_issue(&app, &track, 3, "opus").await;
    assert_eq!(held["reason"], "host", "{held}");
    h.advance(30);
    lane_ask(&app, &track, "#1 を実装する").await;
    look(&h, 2);
    assert_eq!(waiting_issues(&h).await, ["o/r#1", "o/r#3"]);
    (h, track, holder)
}

/// #1 を始める頼みが、区画の待ちに入る。
async fn lane_ask(app: &Router, track: &TrackId, prompt: &str) {
    let args = json!({ "track": track, "repo": "o/r", "issue": 1, "prompt": prompt,
                       "lanes": ["tracks"] });
    let (is_error, text) = tool(app, "project-p", "start_track_session", args).await;
    assert!(!is_error && text.contains("waiting"), "{text}");
}

async fn waiting_issues(h: &Harness) -> Vec<String> {
    let waits = shown(h).await.waits.into_iter();
    let mut waits: Vec<_> = waits.map(|w| w.issue).collect();
    waits.sort();
    waits
}

/// #3 が順番を待つ間に、#1 の頼みが区画の待ちに入っても、どちらも残り、どちらも届く。
#[tokio::test]
async fn the_wait_for_the_host_and_for_the_lane_stay_side_by_side() {
    let (h, track, holder) = both_wait().await;
    // 同じ設定を画面で保存し直しても、#3 は残る。
    let again = SetTrackAfterRequest {
        after: vec![TrackId(track_id(&h, 2).await)],
        auto_start: true,
        prompt: Some("#1 を実装する".into()),
        idempotency_key: key("again"),
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{track}/after"), &again).await).await;
    look(&h, 1);
    assert_eq!(waiting_issues(&h).await, ["o/r#1", "o/r#3"]);
    put_state(&h, &holder, SessionState::Idle);
    move_to(&h, 2, Column::Done, "done-2").await;
    look(&h, 1);
    let begun = starts(&h, "#3 を実装する");
    assert_eq!(begun.len(), 1);
    let begun = begun[0].session_id.clone().unwrap();
    put_state(&h, &begun.0, SessionState::Idle);
    look(&h, 13);
    let told = crate::limit_move::sent_to(&h, &begun, "#1 を実装する");
    assert_eq!(told + starts(&h, "#1 を実装する").len(), 1);
    assert!(shown(&h).await.waits.is_empty());
}

/// 聞かれて答えのない #3 は、許可した #1 を止めない。#1 をやめても、#3 の待ち始めは変わらない（#1848）。
#[tokio::test]
async fn the_answer_to_one_issue_does_not_touch_the_other() {
    for yes in [true, false] {
        let (h, _track, holder) = both_wait().await;
        put_state(&h, &holder, SessionState::Idle);
        look(&h, 1);
        let label = badge(&h, 1).await.unwrap();
        assert!(
            !label.contains("ホスト"),
            "空いているのは区画でない: {label}"
        );
        mode(&h, ApprovalMode::Manual, "manual").await;
        look(&h, 1);
        let find = |waits: Vec<WaitingStart>, issue: &str| {
            waits
                .into_iter()
                .find(|w| w.issue == issue)
                .map(|w| w.since)
        };
        let since = find(shown(&h).await.waits, "o/r#3").unwrap();
        let open = asks(&h).await;
        let one = open.iter().find(|a| a.work == Some(work_ref(1))).unwrap();
        let answered = answer(&h, &one.id, pick(u32::from(!yes)), "one").await;
        assert!(answered.status().is_success());
        if yes {
            move_to(&h, 2, Column::Done, "done-2").await;
        }
        look(&h, 2);
        assert_eq!(starts(&h, "#1 を実装する").len(), usize::from(yes));
        assert!(starts(&h, "#3 を実装する").is_empty());
        assert_eq!(waiting_issues(&h).await, ["o/r#3"]);
        assert_eq!(find(shown(&h).await.waits, "o/r#3"), Some(since), "{yes}");
        assert_eq!(asks(&h).await.len(), 1);
    }
}

/// 同じ Track の別の Issue の作業が先に始まっても、聞かずに受けた頼みの記録は待ちのまま残り、始まったら始まったと残る。
/// 先に始まった作業の、次の段の頼みは、前の会話で済んだことにしない（#1848）。
#[tokio::test]
async fn the_records_of_two_issues_are_kept_apart() {
    let (h, app) = one_slot(None).await;
    let track = two_issues(&h).await;
    let holder = started_session(&Waits::ask(&h, &app, Place::Lane, 2).await);
    put_state(&h, &holder, SessionState::Working);
    let held = start_issue(&app, &track, 3, "opus").await;
    assert_eq!(held["status"], "waiting", "{held}");
    let state_of = async || {
        let acts = shown(&h).await.acts.into_iter();
        let mut acts = acts.filter(|act| act.target.issues == ["o/r#3"]);
        acts.next().unwrap().state
    };
    assert_eq!(state_of().await, ActState::Waiting);
    h.advance(5);
    put_state(&h, &holder, SessionState::Idle);
    let first = started_session(&start_issue(&app, &track, 1, "opus").await);
    assert_eq!(state_of().await, ActState::Waiting);
    put_state(&h, &first, SessionState::Idle);
    put_state(&h, &holder, SessionState::Working);
    h.advance(60);
    lane_ask(&app, &track, "#1 の次の段").await;
    mode(&h, ApprovalMode::Manual, "manual").await;
    look(&h, 2);
    assert_eq!(waiting_issues(&h).await, ["o/r#1", "o/r#3"]);
    assert_eq!(asks(&h).await.len(), 2);

    mode(&h, ApprovalMode::Auto, "auto-2").await;
    put_state(&h, &holder, SessionState::Idle);
    move_to(&h, 2, Column::Done, "done-2").await;
    look(&h, 1);
    look(&h, 13);
    assert_eq!(starts(&h, "#3 を実装する").len(), 1);
    assert_eq!(state_of().await, ActState::Started);
}

/// 同じ種類の待ちは Track に1つなので、別の Issue の頼みに替わる。外れた頼みは bot に1回知らせる。同じ Issue の頼み直しは
/// 知らせない（#1794）。
#[tokio::test]
async fn a_wait_replaced_by_another_issue_is_told() {
    const GONE: &str = "待っていた Issue #3 の作業は";
    for place in [Place::Host, Place::Lane] {
        let (h, app, track) = match place {
            Place::Lane => third_issue_waits().await,
            Place::Host => {
                let (h, app) = one_slot(None).await;
                let track = two_issues(&h).await;
                let holder = started_session(&start(&h, &app, 2).await);
                put_state(&h, &holder, SessionState::Working);
                let held = start_issue(&app, &track, 3, "opus").await;
                assert_eq!(held["status"], "waiting", "{held}");
                (h, app, track)
            }
        };
        h.trick_titles();
        let since = shown(&h).await.waits[0].since.unwrap();
        for (issue, told) in [(3, 0), (1, 1), (1, 1)] {
            h.advance(600);
            let held = start_issue(&app, &track, issue, "opus").await;
            assert_eq!(held["status"], "waiting", "{held}");
            look(&h, 2);
            assert_eq!(
                crate::limit_move::told(&h, GONE),
                told,
                "{place:?} #{issue}"
            );
            let waits = shown(&h).await.waits;
            assert_eq!(waits.len(), 1, "{place:?}");
            assert_eq!(waits[0].issue, format!("o/r#{issue}"), "{place:?}");
            // 順番待ちの待ち始めは、同じ Issue の頼み直しでは変わらず、替わったら数え直す。
            if place == Place::Host {
                let kept = waits[0].since.unwrap() == since;
                assert_eq!(kept, issue == 3, "#{issue}");
            }
        }
        h.assert_told_titles_inside(GONE);
    }
}

/// 順番待ちの #3 が #1 の頼みに替わっても、同じ #3 が区画の待ちに残っていれば、そちらで1回だけ始まる。頼み直すと2つに
/// なるので、外れたとは知らせない（#1794）。
#[tokio::test]
async fn a_replaced_ask_still_waiting_for_its_lane_is_not_told() {
    let (h, app) = one_slot(None).await;
    let track = two_issues(&h).await;
    let holder = started_session(&Waits::ask(&h, &app, Place::Lane, 2).await);
    put_state(&h, &holder, SessionState::Working);
    let args = json!({ "track": track, "repo": "o/r", "issue": 3, "prompt": "#3 を実装する",
                       "lanes": ["tracks"] });
    let (is_error, text) = tool(&app, "project-p", "start_track_session", args).await;
    assert!(!is_error && text.contains("waiting"), "{text}");
    // 区画だけ空き、ホストはまだふさがっている。
    move_to(&h, 2, Column::Done, "done-2").await;
    for issue in [3, 1] {
        let held = start_issue(&app, &track, issue, "opus").await;
        assert_eq!(held["reason"], "host", "{held}");
    }
    assert_eq!(waiting_issues(&h).await, ["o/r#1", "o/r#3"]);
    put_state(&h, &holder, SessionState::Idle);
    for _ in 0..3 {
        look(&h, 13);
        for id in h.launched().into_iter().filter_map(|spec| spec.session_id) {
            put_state(&h, &id.0, SessionState::Idle);
        }
    }
    assert_eq!(starts(&h, "#3 を実装する").len(), 1);
    assert_eq!(starts(&h, "#1 を実装する").len(), 1);
    assert_eq!(
        crate::limit_move::told(&h, "待っていた Issue #3 の作業は"),
        0
    );
}

/// 待っている作業の指示を画面で直しても、頼まれた Issue で始まる（#1848）。
#[tokio::test]
async fn editing_the_instruction_keeps_the_issue() {
    let (h, _app, track) = third_issue_waits().await;
    let edited = SetTrackAfterRequest {
        after: vec![TrackId(track_id(&h, 2).await)],
        auto_start: true,
        prompt: Some("#3 を小さく直す".into()),
        idempotency_key: key("edit"),
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{track}/after"), &edited).await).await;
    assert_eq!(shown(&h).await.waits[0].issue, "o/r#3");
    move_to(&h, 2, Column::Done, "done-2").await;
    look(&h, 2);
    assert_eq!(starts(&h, "#3 を小さく直す").len(), 1);
    let bindings = h.state().await.bindings;
    let bound = |issue| {
        let target = BindingTarget::Work(work_ref(issue));
        bindings.iter().filter(|b| b.target == target).count()
    };
    assert_eq!((bound(3), bound(1)), (1, 0));
}

/// 順番待ちの1件ずつの許可も、Done に入れるか採用を外してから戻すと切れる（#1848）。
#[tokio::test]
async fn leaving_the_adopted_columns_ends_the_approval_of_queued_work() {
    for column in [Column::Done, Column::Idea] {
        for paused in [false, true] {
            let waits = Waits::at(Place::Host).await;
            let h = &waits.h;
            mode(h, ApprovalMode::Manual, "manual").await;
            let asked = waits.ask_again().await;
            let id = AttentionId(asked["attention"].as_str().unwrap().into());
            assert!(answer(h, &id, allow(), "allow").await.status().is_success());
            look(h, 1);
            assert!(asks(h).await.is_empty());
            if paused {
                pause_bot(h);
            }
            move_to(h, 2, column, "away").await;
            move_to(h, 2, Column::Todo, "back").await;
            waits.free().await;
            if paused {
                resume_bot(h);
            }
            look(h, 2);
            assert_eq!(waits.started(), 0, "{column:?} {paused}");
            waits.only_ask().await;
        }
    }
}

/// だれが付けたかの控えがない自動の開始（ラベルから付いたものなど）は、別の Issue の頼みでは済まない（#1848）。
#[tokio::test]
async fn an_unmarked_automatic_start_outlives_an_ask_for_another_issue() {
    for issue in [1, 3] {
        let (h, app) = open_queue(devices()).await;
        monitor(&h, ROOMY);
        let id = two_issues(&h).await;
        let mut track = card_of(&h.state().await, 1).track;
        track.after = vec![TrackId(track_id(&h, 2).await)];
        track.auto_start = Some(AutoStart {
            prompt: Some("印のない指示".into()),
            started: None,
        });
        h.emit(vec![DeckEvent::TrackUpdated(track)]);
        move_to(&h, 2, Column::Done, "done-2").await;
        let begun = start_issue(&app, &id, issue, "opus").await;
        let begun = started_session(&begun);
        put_state(&h, &begun, SessionState::Idle);
        look(&h, 2);
        let told = crate::limit_move::sent_to(&h, &SessionId(begun), "印のない指示");
        let started = starts(&h, "印のない指示").len();
        assert_eq!((told, started), (0, usize::from(issue == 3)), "#{issue}");
    }
}

/// 利用者が始めてすぐ失敗した会話は、待っている作業が始まったものとは数えない。
#[tokio::test]
async fn work_that_failed_at_once_does_not_end_the_ask() {
    for place in [Place::Host, Place::Lane] {
        let waits = Waits::at(place).await;
        let h = &waits.h;
        mode(h, ApprovalMode::Manual, "manual").await;
        look(h, 1);
        let ask = waits.only_ask().await;
        put_state(h, &waits.first, SessionState::Idle);
        let request = StartSessionRequest {
            target: BindingTarget::Work(work_ref(2)),
            ..start_request(SessionRole::Work, "by-user")
        };
        let by_user: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
        put_state(h, &by_user.session.id.0, SessionState::Failed);
        look(h, 2);
        assert_eq!(waits.only_ask().await.id, ask.id, "{place:?}");
    }
}

/// 利用者が画面で順番だけを保存し直しても、頼まれた Issue で始まる。
#[tokio::test]
async fn saving_the_order_again_keeps_the_issue() {
    let (h, _app, track) = third_issue_waits().await;
    mode(&h, ApprovalMode::Manual, "manual").await;
    for k in ["save-1", "save-2"] {
        let again = SetTrackAfterRequest {
            after: vec![TrackId(track_id(&h, 2).await)],
            auto_start: true,
            prompt: Some("#3 を実装する".into()),
            idempotency_key: key(k),
        };
        let _: Track = read(h.post(&format!("/v2/tracks/{track}/after"), &again).await).await;
        let wait = shown(&h).await.waits.remove(0);
        assert_eq!(wait.issue, "o/r#3");
        assert_eq!(wait.basis, Some(ActBasis::UserSet));
    }
    // Done に入れて戻しても、利用者が決めたもののまま。
    move_to(&h, 1, Column::Done, "done-1").await;
    look(&h, 1);
    move_to(&h, 1, Column::Todo, "todo-1").await;
    move_to(&h, 2, Column::Done, "done-2").await;
    look(&h, 2);
    assert!(asks(&h).await.is_empty());
    let state = h.state().await;
    let bound = |issue| {
        let target = BindingTarget::Work(work_ref(issue));
        state.bindings.iter().filter(|b| b.target == target).count()
    };
    assert_eq!((bound(3), bound(1)), (1, 0));
}

/// 利用者が前の Track を待たせたら、その Track の別の Issue の、枠切れで止まった会話の続きも、次のアカウントで始めない。
/// 別の Issue の頼みは、待たせていないので始まる（#1848）。
#[tokio::test]
async fn waiting_for_another_track_holds_the_continuation_of_any_issue() {
    for issue in [1, 3] {
        for again in [false, true] {
            let (h, app) = deck_with(TEAM_FIRST, 1, None).await;
            let track = two_issues(&h).await;
            let first = started_session(&start_issue(&app, &track, issue, "opus").await);
            stop_by_limit(&h, &SessionId(first), "t1");
            if again {
                // 続きではなく、bot の頼みとして並べる。
                let opus = limit(&h, RateLimitKind::Opus, 60);
                h.service
                    .note_claude_account_limit(None, &HostId(HERE.into()), opus);
                let held = start_issue(&app, &track, issue, "opus").await;
                assert_eq!(held["status"], "waiting", "{held}");
            }
            let after = SetTrackAfterRequest {
                after: vec![TrackId(track_id(&h, 2).await)],
                auto_start: true,
                prompt: Some("#2 のあとで".into()),
                idempotency_key: key("after"),
            };
            let _: Track = read(h.post(&format!("/v2/tracks/{track}/after"), &after).await).await;
            h.advance(70);
            look(&h, 3);
            let begun = if again && issue == 3 { 2 } else { 1 };
            assert_eq!(
                crate::limit_move::starts(&h).len(),
                begun,
                "#{issue} {again}"
            );
        }
    }
}

/// 利用枠が切れて止まった作業の続きは、「手動」でも聞かずに次のアカウントで続ける。bot が頼み直して待っているものは
/// 聞き、やめれば、止まった会話の続きもやめる。
#[tokio::test]
async fn a_continuation_after_a_limit_is_not_a_new_start() {
    let (h, app) = deck_with(TEAM_FIRST, 1, None).await;
    let first = started(&h, &app, 1, "opus").await;
    mode(&h, ApprovalMode::Manual, "manual").await;
    stop_by_limit(&h, &first, "t1");
    crate::limit_move::look(&h);
    assert_eq!(crate::limit_move::starts(&h).len(), 2);
    assert!(asks(&h).await.is_empty());

    let (h, app) = deck_with(TEAM_FIRST, 1, None).await;
    let first = started(&h, &app, 1, "opus").await;
    stop_by_limit(&h, &first, "t1");
    let opus = limit(&h, RateLimitKind::Opus, 3_600);
    h.service
        .note_claude_account_limit(None, &HostId(HERE.into()), opus);
    let held = ask_start(&h, &app, 1, "opus").await;
    assert_eq!(held["status"], "waiting", "{held}");
    mode(&h, ApprovalMode::Manual, "manual").await;
    look(&h, 2);
    let ask = asks(&h).await.remove(0);
    assert!(
        ask.ask.contains("前の会話の続きも止まります"),
        "{}",
        ask.ask
    );
    let no = answer(&h, &ask.id, pick(1), "no").await;
    assert!(no.status().is_success());
    h.advance(3_700);
    look(&h, 3);
    assert_eq!(crate::limit_move::starts(&h).len(), 1);
    assert!(asks(&h).await.is_empty());
}

/// 聞いたあとで指示が変わったか、採用をやめた待ちには、前の問いへの「始めてよい」は効かない。
#[tokio::test]
async fn a_yes_does_not_reach_a_changed_wait() {
    for idea in [false, true] {
        let waits = Waits::at(Place::Lane).await;
        let h = &waits.h;
        mode(h, ApprovalMode::Manual, "manual").await;
        look(h, 1);
        if idea {
            move_to(h, 2, Column::Idea, "idea").await;
        } else {
            let mut track = card_of(&h.state().await, 2).track;
            track.auto_start.as_mut().unwrap().prompt = Some("別の指示".into());
            h.emit(vec![DeckEvent::TrackUpdated(track)]);
        }
        assert!(waits.answer(pick(0), "yes").await.status().is_success());
        waits.free().await;
        look(h, 2);
        assert_eq!(
            h.launched()
                .iter()
                .filter(|s| s.role == SessionRole::Work)
                .count(),
            1
        );
        assert_eq!(asks(h).await.len(), usize::from(!idea), "{idea}");
    }
}

/// 聞いている間に、利用者が画面からその作業を始めたら、閉じて二度と聞かず、もう1つは始めない。
#[tokio::test]
async fn work_the_user_started_meanwhile_is_not_asked() {
    for place in [Place::Host, Place::Lane] {
        let waits = Waits::at(place).await;
        let h = &waits.h;
        mode(h, ApprovalMode::Manual, "manual").await;
        look(h, 1);
        waits.only_ask().await;
        let request = StartSessionRequest {
            target: BindingTarget::Work(work_ref(2)),
            ..start_request(SessionRole::Work, "by-hand")
        };
        if place == Place::Host {
            put_state(h, &waits.first, SessionState::Idle);
        }
        let begun = h.post("/v2/sessions", &request).await;
        assert!(begun.status().is_success(), "{begun:?}");
        look(h, 2);
        assert!(asks(h).await.is_empty(), "{place:?}");
        waits.free().await;
        look(h, 2);
        assert_eq!(waits.started(), 0, "{place:?}");
        assert!(shown(h).await.waits.is_empty());
    }
}

/// 区画を待った作業も、頼まれた Issue で始まる（Track の最初の Issue ではなく）。
#[tokio::test]
async fn the_issue_that_was_asked_for_is_the_one_that_starts() {
    let (h, _app, _) = third_issue_waits().await;
    move_to(&h, 2, Column::Done, "done-2").await;
    look(&h, 2);
    let state = h.state().await;
    let launched = starts(&h, "#3 を実装する");
    assert_eq!(launched.len(), 1);
    let bound = |b: &&WorkBinding| b.target == BindingTarget::Work(work_ref(3));
    assert_eq!(state.bindings.iter().filter(bound).count(), 1);
    assert_eq!(shown(&h).await.acts[0].target.issues, ["o/r#3"]);
}

/// 同じ作業が別に始まったら、開いたままの「作業を始める」の承認待ちは閉じる。別の Issue のものは残る。
#[tokio::test]
async fn an_open_approval_closes_when_the_same_work_starts() {
    let (h, app) = open_queue(devices()).await;
    monitor(&h, ROOMY);
    mode(&h, ApprovalMode::Manual, "manual").await;
    let track = two_issues(&h).await;
    for issue in [1, 3] {
        let asked = start_issue(&app, &track, issue, "opus").await;
        assert_eq!(asked["status"], "awaiting_approval", "{asked}");
    }
    h.advance(1);
    let request = StartSessionRequest {
        target: BindingTarget::Work(work_ref(3)),
        ..start_request(SessionRole::Work, "by-hand")
    };
    assert!(h.post("/v2/sessions", &request).await.status().is_success());
    h.advance(60);
    h.service.tick_coordinators();
    let open = h.state().await.attention;
    let texts: Vec<_> = open.iter().map(|item| format!("{item:?}")).collect();
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(texts[0].contains("#1 を実装する"), "{texts:?}");
}

/// 起こし直しても、問いは1つのまま。控えをなくすか、壊れていたら、利用者が決めたものとは見なさずに聞く。
#[tokio::test]
async fn a_restart_keeps_the_ask_and_a_lost_record_is_asked_again() {
    for (yes, record) in [
        (false, Record::Kept),
        (true, Record::Kept),
        (true, Record::Lost),
        (true, Record::Broken),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let open = || harness_in_data_dir(dir.path());
        let h = open();
        monitor(&h, ROOMY);
        let app = crate::dot::set_up_dot(&h, "").await;
        for issue in [1, 2] {
            Waits::ask(&h, &app, Place::Lane, issue).await;
        }
        mode(&h, ApprovalMode::Manual, "manual").await;
        look(&h, 1);
        let ask = asks(&h).await.remove(0);
        if yes {
            let given = answer(&h, &ask.id, pick(0), "yes").await;
            assert!(given.status().is_success());
        }
        drop(app);
        drop(h);
        let file = dir.path().join("start-waits.json");
        assert!(file.exists());
        match record {
            Record::Kept => {}
            Record::Lost => std::fs::remove_file(&file).unwrap(),
            Record::Broken => std::fs::write(&file, "{").unwrap(),
        }
        let h = open();
        monitor(&h, ROOMY);
        h.service.poll_works().unwrap();
        h.advance(100);
        look(&h, 2);
        let ids: Vec<_> = asks(&h).await.into_iter().map(|item| item.id).collect();
        match (yes, record) {
            (false, _) => assert_eq!(ids, [ask.id]),
            (true, Record::Kept) => assert!(ids.is_empty(), "{ids:?}"),
            (true, _) => assert!(ids.len() == 1 && ids[0] != ask.id, "{record:?} {ids:?}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Record {
    Kept,
    Lost,
    Broken,
}
