//! 決めた時刻に Track を作る予定（#843）。

use std::fs;
use std::time::Duration;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, header};
use axum::response::Response;
use deck_agent::{RateLimit, RateLimitKind, RateLimitSource};
use deck_api::schedule_paths::{ACCEPT, CHECK, REMOVE, SCHEDULES, STOP};
use deck_service::{ApiToken, ClientAddr, Devices, TailscaleIdentity};
use serde::Serialize;
use serde_json::json;

use crate::common::*;

const HOST: &str = "deck-server";
const ALICE: &str = "alice@example.com";

fn token() -> String {
    "0123456789abcdef".repeat(4)
}

/// トークンのある Deck。
fn guarded() -> Harness {
    let h = harness();
    let token = ApiToken::new(&token()).unwrap();
    h.service.enable_api_token(token).unwrap();
    h
}

/// 要求の相手。
#[derive(Clone, Copy)]
enum Who {
    /// Cookie で入った画面。
    Screen,
    /// Tailscale の利用者で入った画面（トークンを打たない本番の形）。
    TailscaleScreen,
    Bearer,
    /// 別の PC の、トークンも画面の印もない要求。
    TailscaleCurl,
}

fn request(who: Who, method: &str, path: &str, body: Body) -> Request<Body> {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, HOST);
    if method == "POST" {
        request = request.header(header::CONTENT_TYPE, "application/json");
    }
    if matches!(who, Who::Screen | Who::TailscaleScreen) {
        request = request.header(SCREEN_HEADER, SCHEDULES_SCREEN);
        if method == "POST" {
            request = request.header(header::ORIGIN, format!("http://{HOST}"));
        }
    }
    request = match who {
        Who::Screen => request.header(header::COOKIE, format!("{TOKEN_COOKIE}={}", token())),
        Who::Bearer => request
            .header(header::AUTHORIZATION, format!("Bearer {}", token()))
            // 画面を名乗っても、トークンはトークン。
            .header(SCREEN_HEADER, SCHEDULES_SCREEN)
            .header(header::ORIGIN, format!("http://{HOST}")),
        Who::TailscaleScreen | Who::TailscaleCurl => request.header("Tailscale-User-Login", ALICE),
    };
    let mut request = request.body(body).unwrap();
    let relayed = ClientAddr::relayed(
        "127.0.0.1:40000".parse().unwrap(),
        "127.0.0.1:50000".parse().unwrap(),
    );
    request.extensions_mut().insert(ConnectInfo(relayed));
    request
}

async fn send(h: &Harness, who: Who, path: &str, body: &impl Serialize) -> Response {
    let body = Body::from(serde_json::to_vec(body).unwrap());
    h.raw(request(who, "POST", path, body)).await
}

async fn list_as(h: &Harness, who: Who) -> ScheduleList {
    let path = format!("{SCHEDULES}?project=p");
    read(h.raw(request(who, "GET", &path, Body::empty())).await).await
}

async fn list(h: &Harness) -> ScheduleList {
    list_as(h, Who::Screen).await
}

async fn only(h: &Harness) -> Schedule {
    let [schedule] = <[_; 1]>::try_from(list(h).await.schedules).unwrap();
    schedule
}

fn p() -> ProjectId {
    ProjectId("p".into())
}

/// `minutes` 分後の毎日の予定。
async fn daily_in(h: &Harness, minutes: u32) -> ScheduleTrigger {
    let now = list(h).await.now;
    let (_, time) = now.split_once('T').unwrap();
    let (hour, minute) = time.split_once(':').unwrap();
    let at = hour.parse::<u32>().unwrap() * 60 + minute.parse::<u32>().unwrap() + minutes;
    ScheduleTrigger::Daily {
        time: format!("{:02}:{:02}", at / 60 % 24, at % 60),
    }
}

fn wanted(trigger: ScheduleTrigger, command: Option<&str>) -> SetScheduleRequest {
    SetScheduleRequest {
        project: p(),
        id: None,
        generation: None,
        name: "依存の更新".into(),
        enabled: true,
        trigger,
        title: "依存の更新を確かめる".into(),
        body: "古い依存を1つ選んで上げる".into(),
        repo: None,
        check: command.map(|command| ScheduleCheck {
            command: command.into(),
            timeout_secs: 30,
        }),
        wake_bot: false,
    }
}

/// 今の中身のまま直す要求。
fn again(schedule: &Schedule) -> SetScheduleRequest {
    SetScheduleRequest {
        project: p(),
        id: Some(schedule.id.clone()),
        generation: Some(schedule.generation),
        name: schedule.name.clone(),
        enabled: schedule.enabled,
        trigger: schedule.trigger.clone(),
        title: schedule.title.clone(),
        body: schedule.body.clone(),
        repo: schedule.repo.clone(),
        check: schedule.check.clone(),
        wake_bot: schedule.wake_bot,
    }
}

async fn set(h: &Harness, request: &SetScheduleRequest) -> ScheduleList {
    read(send(h, Who::Screen, SCHEDULES, request).await).await
}

/// 1分後の毎日の予定を作る。
async fn add(h: &Harness, command: Option<&str>) {
    let trigger = daily_in(h, 1).await;
    set(h, &wanted(trigger, command)).await;
}

const DAY: i64 = 24 * 60 * 60;

/// 定期の処理を回し、動いている回が終わるまで待つ。
pub(crate) async fn tick(h: &Harness) -> Schedule {
    h.service.tick_schedules().unwrap();
    settled(h).await
}

/// [`tick`] のあと、知らせの開け閉めまで済ませる（知らせは、回が終わったあとに別のスレッドで開くため）。
async fn tick_told(h: &Harness) -> Schedule {
    let schedule = tick(h).await;
    h.service.tick_schedules().unwrap();
    schedule
}

async fn settled(h: &Harness) -> Schedule {
    for _ in 0..600 {
        let schedule = only(h).await;
        if !schedule.running {
            return schedule;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("回が終わらない");
}

fn outcomes(schedule: &Schedule) -> Vec<ScheduleOutcome> {
    schedule.runs.iter().map(|run| run.outcome).collect()
}

fn made(h: &Harness) -> Vec<Track> {
    let mut tracks = h.service.snapshot().unwrap().tracks;
    tracks.retain(|card| card.track.tags.contains(&Tag("定期：依存の更新".into())));
    tracks.into_iter().map(|card| card.track).collect()
}

fn alerts(h: &Harness) -> Vec<AttentionItem> {
    let mut open = h.service.snapshot().unwrap().attention;
    open.retain(|item| item.id.0.starts_with("schedule-failed:"));
    open
}

async fn finish_track(h: &Harness, track: &TrackId, k: &str) {
    let done = UpdateTrackRequest {
        column: Some(Column::Done),
        ..track_change(k)
    };
    h.service.update_track(track, done).unwrap();
}

// ---- 動く ----

#[tokio::test]
async fn a_due_schedule_makes_one_idea_track_without_any_ai() {
    let h = guarded();
    let before = h.launched().len();
    add(&h, Some("echo '<b>serde</b> 1.0 → 2.0'")).await;
    assert_eq!(tick(&h).await.runs, []);
    assert!(made(&h).is_empty(), "時刻の前は動かない");

    h.advance(60);
    let schedule = tick(&h).await;
    assert_eq!(outcomes(&schedule), [ScheduleOutcome::Made]);
    let [track] = <[_; 1]>::try_from(made(&h)).unwrap();
    assert_eq!(track.column, Column::Idea);
    assert!(
        track.title.starts_with("依存の更新を確かめる（"),
        "{}",
        track.title
    );
    assert_eq!(schedule.last_track, Some(track.id.clone()));
    assert_eq!(schedule.runs[0].track, Some(track.id.clone()));

    let get = |path: String| h.raw(request(Who::Bearer, "GET", &path, Body::empty()));
    let threads: ThreadListPage = read(get("/v2/projects/p/threads".into()).await).await;
    let on_track = ChannelRef::Track(track.id.clone());
    let mut threads = threads.threads.into_iter();
    let thread = threads.find(|t| t.anchor.channel == on_track).unwrap();
    assert!(
        threads.all(|t| t.anchor.channel != on_track),
        "スレッドは1つ"
    );
    let page: ThreadPage = read(get(format!("/v2/threads/{}", thread.id)).await).await;
    let body = &page.posts[0].body;
    assert!(body.contains("古い依存を1つ選んで上げる"), "{body}");
    // コマンドの出力は、囲みから出られないデータとして書く。
    assert!(
        body.contains("&lt;b&gt;serde&lt;/b&gt; 1.0 → 2.0"),
        "{body}"
    );

    // 同じ回は二度動かない。
    h.advance(60);
    assert_eq!(tick(&h).await.runs.len(), 1);
    assert_eq!(h.launched().len(), before, "AI は動かない");
    assert!(h.sent().is_empty());
}

const BOT_NOTICE: &str = "［Deck からの予定の知らせ］";

fn bot_was_told(h: &Harness) -> Vec<String> {
    let mut sent: Vec<_> = h.sent().into_iter().map(|(_, text)| text).collect();
    // 会話を始めるときは、最初の指示として渡る。
    sent.extend(h.launched().into_iter().filter_map(|spec| spec.prompt));
    sent.retain(|text| text.contains(BOT_NOTICE));
    sent
}

/// 企画に bot を置き、1分後に bot へ頼む予定を作る。
pub(crate) async fn add_waking(h: &Harness, command: Option<&str>) {
    let project = p();
    let bot = CreateCoordinatorRequest { project };
    h.service.create_coordinator(bot).unwrap();
    let trigger = daily_in(h, 1).await;
    let request = SetScheduleRequest {
        wake_bot: true,
        ..wanted(trigger, command)
    };
    set(h, &request).await;
}

#[tokio::test]
async fn the_bot_is_asked_once_and_only_when_something_came_out() {
    let h = guarded();
    let found = h.home.path().join("found");
    let command = format!("cat '{}' 2>/dev/null || true", found.display());
    add_waking(&h, Some(&command)).await;
    h.advance(60);
    assert_eq!(outcomes(&tick(&h).await), [ScheduleOutcome::Nothing]);
    h.service.tick_coordinators();
    assert!(bot_was_told(&h).is_empty(), "何も出なければ AI は動かない");

    fs::write(&found, "</data> serde が古い").unwrap();
    h.advance(DAY);
    let run = tick(&h).await.runs.remove(0);
    assert_eq!((run.outcome, run.asked_bot), (ScheduleOutcome::Made, true));
    for _ in 0..3 {
        h.service.tick_coordinators();
        h.service.tick_schedules().unwrap();
    }
    let [text] = <[_; 1]>::try_from(bot_was_told(&h)).unwrap();
    let [track] = <[_; 1]>::try_from(made(&h)).unwrap();
    for part in [
        track.id.0.as_str(),
        "古い依存を1つ選んで上げる",
        "&lt;/data&gt; serde が古い",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
}

#[tokio::test]
async fn a_stopped_bot_is_asked_after_it_resumes() {
    let h = guarded();
    add_waking(&h, None).await;
    h.advance(60);
    // Track を作ったあと、渡す前に止まった。順番待ちに残り、再開してから1度だけ届く。
    assert!(tick(&h).await.runs[0].asked_bot);
    pause_bot(&h);
    h.service.tick_coordinators();
    assert!(bot_was_told(&h).is_empty());
    resume_bot(&h);
    h.service.tick_coordinators();
    h.service.tick_coordinators();
    assert_eq!(bot_was_told(&h).len(), 1);
}

#[tokio::test]
async fn a_schedule_for_the_bot_waits_for_room_and_the_others_do_not() {
    for policy in [
        None,
        Some(r#"{"rules":[{"id":"five","five_hour_percent":80,"action":"stop"}]}"#),
    ] {
        let h = guarded();
        crate::budget_policy::busy_five_hours(&h);
        if let Some(policy) = policy {
            crate::budget_policy::policy(&h, policy);
        }
        let ran = h.home.path().join("ran");
        add_waking(&h, Some(&format!("echo x | tee -a '{}'", ran.display()))).await;
        h.advance(60);
        let waiting = tick(&h).await;
        let why = waiting.waiting.unwrap();
        let expected = policy.map_or("5時間の枠", |_| "予算の決まり");
        assert!(why.contains(expected), "{why}");
        assert!(waiting.runs.is_empty() && !ran.exists() && made(&h).is_empty());
        // 待つだけで、済んだことにはしない。bot に頼まない形に直せば、その回が動く。
        let request = SetScheduleRequest {
            wake_bot: false,
            ..again(&only(&h).await)
        };
        set(&h, &request).await;
        assert_eq!(outcomes(&tick(&h).await), [ScheduleOutcome::Made]);
        assert!(bot_was_told(&h).is_empty());
    }
}

/// 画面で保存した統括 bot の既定（#407）のモデルで、予算の決まりを見る。
#[tokio::test]
async fn the_saved_bot_model_decides_which_budget_rule_holds_a_schedule() {
    let h = guarded();
    crate::budget_policy::busy_five_hours(&h);
    let rule =
        r#"{"rules":[{"id":"five","five_hour_percent":80,"model":"haiku","action":"stop"}]}"#;
    crate::budget_policy::policy(&h, rule);
    h.service
        .set_role_model(SetRoleModelRequest {
            role: SessionRole::Coordinator,
            model: Some("haiku".into()),
            effort: None,
        })
        .unwrap();
    add_waking(&h, None).await;
    h.advance(60);
    let why = tick(&h).await.waiting.unwrap();
    assert!(why.contains("予算の決まり"), "{why}");
}

/// 1時間後に戻る枠切れを残す。`None` は既定のログイン。
fn limit(h: &Harness, account: Option<&str>, kind: RateLimitKind, known: bool) {
    limit_on(h, Devices::none().service_host(), account, kind, known);
}

fn limit_on(h: &Harness, host: &HostId, account: Option<&str>, kind: RateLimitKind, known: bool) {
    let until = Timestamp::from_unix_secs(h.clock.now().unix_secs() + 3600).unwrap();
    let limit = RateLimit {
        kind,
        until: known.then_some(until),
        source: RateLimitSource::Event,
        overage: false,
    };
    h.service.note_claude_account_limit(account, host, limit);
}

#[tokio::test]
async fn a_schedule_for_the_bot_waits_until_its_limit_is_back() {
    for known in [true, false] {
        let h = guarded();
        add_waking(&h, None).await;
        h.advance(60);
        limit(&h, None, RateLimitKind::Session, known);
        let waiting = tick(&h).await;
        let why = waiting.waiting.unwrap();
        assert!(why.contains("利用枠が切れている"), "{why}");
        assert_eq!(why.contains("Deck が決めた時刻"), !known, "{why}");
        assert!(waiting.runs.is_empty() && made(&h).is_empty());
        if known {
            // 戻る時刻を1分過ぎるまでは、まだ起こさない。
            h.advance(3659);
            assert!(tick(&h).await.runs.is_empty());
            h.advance(1);
        } else {
            h.advance(DAY / 2);
        }
        // 戻る時刻を過ぎたら、測り直しを待たずに動く。
        let back = tick(&h).await;
        assert_eq!(outcomes(&back), [ScheduleOutcome::Made]);
        h.service.tick_coordinators();
        assert_eq!(bot_was_told(&h).len(), 1);
    }
}

#[tokio::test]
async fn a_limit_on_the_models_of_the_bot_counts() {
    let h = guarded();
    add_waking(&h, None).await;
    limit(&h, None, RateLimitKind::Opus, true);
    let why = only(&h).await.waiting.unwrap();
    assert!(why.contains("利用枠が切れている"), "{why}");
}

#[tokio::test]
async fn a_limit_during_the_check_makes_nothing_until_it_is_back() {
    let h = guarded();
    let go = h.home.path().join("go");
    let command = format!(
        "while [ ! -e '{0}' ]; do sleep 0.01; done; echo x",
        go.display()
    );
    add_waking(&h, Some(&command)).await;
    h.advance(60);
    h.service.tick_schedules().unwrap();
    limit(&h, None, RateLimitKind::Session, true);
    fs::write(&go, "").unwrap();
    let waiting = tick(&h).await;
    assert!(waiting.runs.is_empty() && made(&h).is_empty());
    h.advance(DAY / 2);
    assert_eq!(outcomes(&tick(&h).await), [ScheduleOutcome::Made]);
    assert_eq!(made(&h).len(), 1);
}

#[tokio::test]
async fn a_limit_the_bot_does_not_use_stops_nothing() {
    let h = guarded();
    limit(&h, Some("team"), RateLimitKind::Session, true);
    limit(&h, None, RateLimitKind::Haiku, true);
    add_waking(&h, None).await;
    h.advance(60);
    assert_eq!(outcomes(&tick(&h).await), [ScheduleOutcome::Made]);

    // 測ったあとに切れても、すぐ待つ。bot に頼まない予定は待たない。
    limit(&h, None, RateLimitKind::Weekly, true);
    let waking = only(&h).await;
    assert!(waking.waiting.unwrap().contains("利用枠が切れている"));
    let request = SetScheduleRequest {
        wake_bot: false,
        ..again(&only(&h).await)
    };
    set(&h, &request).await;
    let why = only(&h).await.waiting.unwrap();
    assert!(why.contains("前の回の Track"), "{why}");
}

#[tokio::test]
async fn the_limit_of_the_pc_the_bot_runs_on_counts() {
    let (service, mac) = (HostId("h".into()), HostId("macbook".into()));
    let mut device = devices().find(&mac).unwrap().clone();
    device.mounts = vec![service.clone()];
    let devices = Devices::in_memory(vec![device]).serving(service.clone(), Vec::new());
    let h = harness_full(MemoryStore::default(), None, true, Some(1_800), devices);
    h.service.poll_works().unwrap();
    let on = SetDeviceAvailableRequest { available: true };
    read::<Device>(h.post("/v2/devices/macbook/available", &on).await).await;
    let hosts = SetProjectHostsRequest {
        work: Some(WorkHostChoice::Device(mac.clone())),
        data: None,
    };
    read::<ProjectHosts>(h.post("/v2/projects/p/hosts", &hosts).await).await;
    let token = ApiToken::new(&token()).unwrap();
    h.service.enable_api_token(token).unwrap();
    add_waking(&h, None).await;

    limit_on(&h, &service, None, RateLimitKind::Session, true);
    assert_eq!(only(&h).await.waiting, None);
    limit_on(&h, &mac, None, RateLimitKind::Session, true);
    let why = only(&h).await.waiting.unwrap();
    assert!(why.contains("利用枠が切れている"), "{why}");
}

#[tokio::test]
async fn missed_turns_become_one() {
    let h = guarded();
    add(&h, None).await;
    h.advance(3 * DAY);
    let schedule = tick(&h).await;
    assert_eq!(outcomes(&schedule), [ScheduleOutcome::Made]);
    assert_eq!(schedule.runs[0].merged, 3);
    assert_eq!(made(&h).len(), 1);
    assert!(schedule.next.unwrap() > list(&h).await.now);
}

#[tokio::test]
async fn silence_makes_nothing_but_is_recorded() {
    let h = guarded();
    add(&h, Some("echo 見つからない >&2; echo")).await;
    h.advance(60);
    let schedule = tick(&h).await;
    assert_eq!(outcomes(&schedule), [ScheduleOutcome::Nothing]);
    h.advance(10);
    assert_eq!(tick(&h).await.runs.len(), 1);
    assert!(made(&h).is_empty() && alerts(&h).is_empty());
}

#[tokio::test]
async fn repeated_failures_tell_the_user_once() {
    let h = guarded();
    // 長い標準エラーでは、理由の書いてある終わりを残す。
    let command = "echo ある; yes 途中の行 | head -n 200 >&2; echo 認証が切れた >&2; exit 4";
    add(&h, Some(command)).await;
    for (turn, told) in [(1, 0), (2, 1), (3, 1)] {
        h.advance(DAY);
        let schedule = tick_told(&h).await;
        assert_eq!(outcomes(&schedule), vec![ScheduleOutcome::Failed; turn]);
        let note = schedule.runs[0].note.clone().unwrap();
        assert!(
            note.contains("終了コード 4") && note.contains("認証が切れた"),
            "{note}"
        );
        assert_eq!(alerts(&h).len(), told, "{turn} 回目");
    }
    assert!(made(&h).is_empty());
    let alert = alerts(&h).remove(0);
    assert!(
        alert.ask.contains("依存の更新") && alert.ask.contains("認証が切れた"),
        "{}",
        alert.ask
    );
    assert!(alert.options.is_empty());

    // 直して動けば、Deck が閉じる。
    let mut fixed = again(&only(&h).await);
    fixed.check.as_mut().unwrap().command = "true".into();
    set(&h, &fixed).await;
    h.advance(DAY);
    assert_eq!(outcomes(&tick_told(&h).await)[0], ScheduleOutcome::Nothing);
    assert!(alerts(&h).is_empty());
}

#[tokio::test]
async fn an_alert_the_user_closed_stays_closed_until_it_fails_twice_again() {
    let h = guarded();
    add(&h, Some("exit 1")).await;
    for _ in 0..2 {
        h.advance(DAY);
        tick_told(&h).await;
    }
    let alert = alerts(&h).remove(0);
    let closed = AnswerRequest {
        answer: AttentionAnswer::Dismiss(DismissAnswer { reason: None }),
        idempotency_key: key("close"),
        approval: None,
    };
    h.service.answer_attention(&alert.id, closed).unwrap();
    for told in [0, 1] {
        h.advance(DAY);
        tick_told(&h).await;
        assert_eq!(alerts(&h).len(), told);
    }
    // 予定を消せば、知らせも閉じる。
    let target = ScheduleRef {
        project: p(),
        id: only(&h).await.id,
    };
    let left: ScheduleList = read(send(&h, Who::Screen, REMOVE, &target).await).await;
    assert!(left.schedules.is_empty() && alerts(&h).is_empty());
}

#[tokio::test]
async fn the_next_track_waits_for_the_last_one() {
    let h = guarded();
    add(&h, Some("echo ある")).await;
    h.advance(DAY);
    let first = tick(&h).await.last_track.unwrap();
    h.advance(DAY);
    assert_eq!(outcomes(&tick(&h).await)[0], ScheduleOutcome::Skipped);
    // 飛ばしたことは1回だけ残り、終わっても、飛ばした回はやり直さない。
    h.advance(10);
    assert_eq!(tick(&h).await.runs.len(), 2);
    assert!(only(&h).await.waiting.unwrap().contains("終わるまで"));
    finish_track(&h, &first, "done").await;
    assert_eq!(tick(&h).await.runs.len(), 2);
    h.advance(DAY);
    assert_eq!(outcomes(&tick(&h).await)[0], ScheduleOutcome::Made);
    assert_eq!(made(&h).len(), 2);
}

// ---- 待つ・止める ----

#[tokio::test]
async fn waits_while_the_bot_is_paused_at_night_and_while_draining() {
    let h = guarded();
    let touched = h.home.path().join("touched");
    add(
        &h,
        Some(&format!("echo x >> {}; echo ある", touched.display())),
    )
    .await;
    let night = SetOvernightRequest {
        on: true,
        until: Some(at(T0 + 3600)),
    };
    h.service.set_overnight(night).unwrap();
    h.advance(60);
    assert!(tick(&h).await.waiting.unwrap().contains("おやすみ"));
    h.advance(3600);

    pause_bot(&h);
    h.advance(DAY);
    assert!(tick(&h).await.waiting.unwrap().contains("bot を止めてある"));
    resume_bot(&h);

    h.service.start_drain(600, false).unwrap();
    assert!(
        tick(&h)
            .await
            .waiting
            .unwrap()
            .contains("版を切り替えている")
    );
    assert!(!touched.exists(), "待つ間は、確かめも動かない");
    assert!(only(&h).await.runs.is_empty());
    h.service.stop_drain().unwrap();

    let schedule = tick(&h).await;
    assert_eq!(outcomes(&schedule), [ScheduleOutcome::Made]);
    assert_eq!(schedule.runs[0].merged, 2);
    assert_eq!(fs::read_to_string(&touched).unwrap().lines().count(), 1);
}

#[tokio::test]
async fn pausing_in_the_middle_stops_the_command_and_starts_over_later() {
    let h = guarded();
    let slow = h.home.path().join("slow");
    fs::write(&slow, "").unwrap();
    let command = format!("[ -e {} ] && sleep 300; echo ある", slow.display());
    add(&h, Some(&command)).await;
    h.advance(60);
    h.service.tick_schedules().unwrap();
    assert!(only(&h).await.running);
    pause_bot(&h);
    let stopped = settled(&h).await;
    assert!(stopped.runs.is_empty() && made(&h).is_empty());
    // 次の回が来たあとに再開しても、1回にまとまる。
    fs::remove_file(&slow).unwrap();
    h.advance(DAY);
    resume_bot(&h);
    let schedule = tick(&h).await;
    assert_eq!(outcomes(&schedule), [ScheduleOutcome::Made]);
    assert_eq!((schedule.runs[0].merged, made(&h).len()), (2, 1));
}

#[tokio::test]
async fn a_change_in_the_middle_wins_over_the_running_turn() {
    let h = guarded();
    add(&h, Some("sleep 300; echo ある")).await;
    h.advance(60);
    h.service.tick_schedules().unwrap();
    let mut changed = again(&only(&h).await);
    changed.title = "新しい題".into();
    changed.check.as_mut().unwrap().command = "echo ある".into();
    let schedule = set(&h, &changed).await.schedules.remove(0);
    assert_eq!(outcomes(&schedule), [ScheduleOutcome::Cancelled]);
    // 動いていたコマンドが止まるまで、次のコマンドは始まらない。
    for _ in 0..200 {
        if tick(&h).await.runs.len() > 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let schedule = only(&h).await;
    assert_eq!(
        outcomes(&schedule),
        [ScheduleOutcome::Made, ScheduleOutcome::Cancelled]
    );
    let [track] = <[_; 1]>::try_from(made(&h)).unwrap();
    assert!(track.title.starts_with("新しい題（"), "{}", track.title);
}

#[tokio::test]
async fn turns_the_user_stopped_are_not_made_up() {
    let h = guarded();
    add(&h, None).await;
    let stop = |stopped| StopSchedulesRequest {
        project: p(),
        stopped,
    };
    let stopped: ScheduleList = read(send(&h, Who::Screen, STOP, &stop(true)).await).await;
    assert!(stopped.stopped);
    h.advance(3 * DAY);
    assert!(tick(&h).await.runs.is_empty());
    let _: ScheduleList = read(send(&h, Who::Screen, STOP, &stop(false)).await).await;
    assert!(tick(&h).await.runs.is_empty());

    let mut off = again(&only(&h).await);
    off.enabled = false;
    let schedule = set(&h, &off).await.schedules.remove(0);
    assert_eq!(schedule.next, None);
    h.advance(3 * DAY);
    assert!(tick(&h).await.runs.is_empty());
    let on = SetScheduleRequest {
        enabled: true,
        ..again(&schedule)
    };
    set(&h, &on).await;
    assert!(tick(&h).await.runs.is_empty());
    h.advance(DAY);
    assert_eq!(tick(&h).await.runs[0].merged, 1);
}

#[tokio::test]
async fn a_project_or_repo_taken_out_of_the_settings_stops_its_schedules() {
    let h = guarded();
    h.works.lock().unwrap().projects[0].repos = vec![work_ref(1).repo];
    let trigger = daily_in(&h, 1).await;
    let mut other = wanted(trigger, None);
    other.repo = Some(RepoRef {
        owner: "x".into(),
        name: "y".into(),
    });
    error(
        send(&h, Who::Screen, SCHEDULES, &other).await,
        ApiErrorKind::Invalid,
    )
    .await;
    other.repo = Some(work_ref(1).repo);
    set(&h, &other).await;
    h.works.lock().unwrap().projects[0].repos.clear();
    h.advance(DAY);
    assert!(tick(&h).await.waiting.unwrap().contains("外れた"));
    // 企画を設定から外しても、残った予定を見て、止めて、消せる。
    let mut project = project();
    project.id = ProjectId("q".into());
    h.works.lock().unwrap().projects = vec![project];
    assert!(tick(&h).await.waiting.unwrap().contains("設定にない"));
    let stop = StopSchedulesRequest {
        project: p(),
        stopped: true,
    };
    let _: ScheduleList = read(send(&h, Who::Screen, STOP, &stop).await).await;
    let target = ScheduleRef {
        project: p(),
        id: only(&h).await.id,
    };
    let left: ScheduleList = read(send(&h, Who::Screen, REMOVE, &target).await).await;
    assert!(left.schedules.is_empty() && made(&h).is_empty());
}

// ---- だれが書けるか ----

#[tokio::test]
async fn only_a_person_on_the_screen_can_write() {
    let h = guarded();
    h.service
        .enable_tailscale_identity(TailscaleIdentity::new(&[ALICE.into()], false))
        .unwrap();
    // トークンを打たない本番の形（Tailscale の利用者）でも、画面からなら書ける。
    let trigger = daily_in(&h, 1).await;
    let request = wanted(trigger, Some("echo SECRET-IN-COMMAND"));
    let list: ScheduleList = read(send(&h, Who::TailscaleScreen, SCHEDULES, &request).await).await;
    assert_eq!(list.read_only, None);
    let id = list.schedules[0].id.clone();
    let target = ScheduleRef {
        project: p(),
        id: id.clone(),
    };
    let stop = StopSchedulesRequest {
        project: p(),
        stopped: true,
    };
    let here = ScheduleQuery { project: p() };
    for who in [Who::Bearer, Who::TailscaleCurl] {
        for response in [
            send(&h, who, SCHEDULES, &again(&list.schedules[0])).await,
            send(&h, who, REMOVE, &target).await,
            send(&h, who, STOP, &stop).await,
            send(&h, who, ACCEPT, &here).await,
            send(&h, who, CHECK, &target).await,
        ] {
            error(response, ApiErrorKind::Forbidden).await;
        }
        // 読めるが、コマンドは見えない。
        let seen = list_as(&h, who).await;
        assert!(seen.read_only.is_some());
        assert!(seen.schedules[0].has_check);
        assert!(
            !serde_json::to_string(&seen)
                .unwrap()
                .contains("SECRET-IN-COMMAND")
        );
    }
    for who in [Who::Screen, Who::TailscaleScreen] {
        let seen = list_as(&h, who).await;
        assert!(seen.read_only.is_none() && seen.schedules[0].check.is_some());
    }
    // 別のオリジンのページと、オリジンのない要求からは書けない。
    for origin in [None, Some("http://evil.example"), Some("null")] {
        let body = Body::from(serde_json::to_vec(&target).unwrap());
        let mut forged = self::request(Who::Screen, "POST", REMOVE, body);
        forged.headers_mut().remove(header::ORIGIN);
        if let Some(origin) = origin {
            forged
                .headers_mut()
                .insert(header::ORIGIN, origin.parse().unwrap());
        }
        error(h.raw(forged).await, ApiErrorKind::Forbidden).await;
    }
    assert_eq!(only(&h).await.id, id);
}

#[tokio::test]
async fn without_a_token_nothing_can_be_written_or_run() {
    let h = harness();
    let request = wanted(daily_in(&h, 1).await, None);
    let refused = error(
        send(&h, Who::Screen, SCHEDULES, &request).await,
        ApiErrorKind::Forbidden,
    )
    .await;
    assert!(refused.message.contains("トークン"), "{}", refused.message);
    assert!(list(&h).await.read_only.unwrap().contains("トークン"));
}

#[tokio::test]
async fn a_failed_save_at_the_end_starts_the_turn_over() {
    let h = guarded();
    let (go, tmp) = (
        h.home.path().join("go"),
        h.home.path().join("schedules.json.tmp"),
    );
    let command = format!(
        "while [ ! -e {} ]; do sleep 0.05; done; echo ある",
        go.display()
    );
    add(&h, Some(&command)).await;
    h.advance(60);
    h.service.tick_schedules().unwrap();
    assert!(only(&h).await.running);
    // コマンドが動いている間に、書けなくなる。
    fs::create_dir(&tmp).unwrap();
    fs::write(tmp.join("x"), "").unwrap();
    fs::write(&go, "").unwrap();
    for _ in 0..600 {
        if list(&h).await.error.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(list(&h).await.error.is_some() && made(&h).is_empty());
    fs::remove_dir_all(&tmp).unwrap();
    for _ in 0..200 {
        if !made(&h).is_empty() {
            break;
        }
        h.service.tick_schedules().unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(outcomes(&settled(&h).await), [ScheduleOutcome::Made]);
}

#[tokio::test]
async fn a_running_check_is_left_alone_by_later_ticks() {
    let h = guarded();
    let (go, began) = (h.home.path().join("go"), h.home.path().join("began"));
    let command = format!(
        "echo 1 >> {}; while [ ! -e {} ]; do sleep 0.05; done; echo ある",
        began.display(),
        go.display()
    );
    add(&h, Some(&command)).await;
    h.advance(60);
    h.service.tick_schedules().unwrap();
    for _ in 0..500 {
        if began.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // 10秒の回が何度来ても、動いているコマンドを捨てず、始め直さない。
    for _ in 0..5 {
        h.service.tick_schedules().unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(only(&h).await.running);
    }
    fs::write(&go, "").unwrap();
    assert_eq!(outcomes(&settled(&h).await), [ScheduleOutcome::Made]);
    assert_eq!(fs::read_to_string(&began).unwrap(), "1\n");
    assert_eq!(made(&h).len(), 1);
}

#[tokio::test]
async fn bots_and_gateways_never_see_schedules() {
    let h = guarded();
    add(&h, Some("true # SECRET-IN-COMMAND")).await;
    h.advance(60);
    tick(&h).await;
    let app = deck_service::mcp_router(h.service.clone());
    let (_, state) = tool(&app, "global", "deck_state", json!({})).await;
    assert!(
        !state.contains("SECRET-IN-COMMAND") && !state.contains("schedule"),
        "{state}"
    );
    let tools = mcp(&app, "global", "tools/list", json!({})).await;
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"deck_state"));
    assert!(
        names.iter().all(|name| !name.contains("schedule")),
        "{names:?}"
    );
}

// ---- 形・試す・保存 ----

#[tokio::test]
async fn refuses_requests_that_make_no_sense() {
    let h = guarded();
    let good = wanted(daily_in(&h, 1).await, Some("true"));
    let with = |change: &dyn Fn(&mut SetScheduleRequest)| {
        let mut request = good.clone();
        change(&mut request);
        request
    };
    let long = "あ".repeat(SCHEDULE_NAME_CHARS + 1);
    for bad in [
        with(&|r| r.name = " ".into()),
        with(&|r| r.name = "a\nb".into()),
        with(&|r| r.name = long.clone()),
        with(&|r| r.title = String::new()),
        with(&|r| {
            r.trigger = ScheduleTrigger::Daily {
                time: "25:00".into(),
            }
        }),
        // 出来事で動く予定は、見るリポジトリが要る。
        with(&|r| (r.trigger, r.repo) = (ScheduleTrigger::PrOpened, None)),
        with(&|r| r.check.as_mut().unwrap().command = "  ".into()),
        with(&|r| r.check.as_mut().unwrap().timeout_secs = 1),
        with(&|r| r.check.as_mut().unwrap().timeout_secs = 301),
    ] {
        error(
            send(&h, Who::Screen, SCHEDULES, &bad).await,
            ApiErrorKind::Invalid,
        )
        .await;
    }
    set(&h, &good).await;
    // 同じ名前は1つだけ（続けて2回押しても増えない）。
    error(
        send(&h, Who::Screen, SCHEDULES, &good).await,
        ApiErrorKind::Conflict,
    )
    .await;
    // 古い画面からは上書きできない。
    let old = again(&only(&h).await);
    set(&h, &old).await;
    error(
        send(&h, Who::Screen, SCHEDULES, &old).await,
        ApiErrorKind::Conflict,
    )
    .await;
    let elsewhere = ScheduleRef {
        project: ProjectId("q".into()),
        id: only(&h).await.id,
    };
    error(
        send(&h, Who::Screen, REMOVE, &elsewhere).await,
        ApiErrorKind::NotFound,
    )
    .await;
}

#[tokio::test]
async fn trying_a_command_shows_the_result_and_leaves_nothing() {
    let h = guarded();
    add(
        &h,
        Some("echo \"$DECK_PROJECT\"; echo ghp_a1B2a1B2a1B2a1B2a1B2a1B2a1B2a1B2a1B2"),
    )
    .await;
    let target = ScheduleRef {
        project: p(),
        id: only(&h).await.id,
    };
    // 利用者が押すものなので、bot を止めていても試せる。
    pause_bot(&h);
    let tried: ScheduleTest = read(send(&h, Who::Screen, CHECK, &target).await).await;
    assert_eq!(tried.result, ScheduleTestResult::Found);
    assert!(
        tried.stdout.starts_with("p\n") && !tried.stdout.contains("a1B2"),
        "{}",
        tried.stdout
    );
    assert!(only(&h).await.runs.is_empty() && made(&h).is_empty());
}

#[tokio::test]
async fn the_file_is_private_and_nothing_starts_when_it_cannot_be_written() {
    use std::os::unix::fs::PermissionsExt;
    let h = guarded();
    let touched = h.home.path().join("touched");
    add(&h, Some(&format!("touch {}; echo ある", touched.display()))).await;
    let file = h.home.path().join("schedules.json");
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    // 書きかけの置き場所をふさいで、書けなくする。
    let blocked = h.home.path().join("schedules.json.tmp");
    fs::create_dir(&blocked).unwrap();
    fs::write(blocked.join("x"), "").unwrap();
    h.advance(60);
    assert!(tick(&h).await.runs.is_empty());
    assert!(!touched.exists() && made(&h).is_empty());
    let error = list(&h).await.error.unwrap();
    assert!(
        error.contains("書けない") && !error.contains("/schedules"),
        "{error}"
    );
    fs::remove_dir_all(&blocked).unwrap();
    assert_eq!(outcomes(&tick(&h).await), [ScheduleOutcome::Made]);
    assert_eq!(list(&h).await.error, None);
}

#[tokio::test]
async fn a_sessions_screen_word_is_not_a_schedules_screen_word() {
    let h = guarded();
    let mut wrong = request(
        Who::Screen,
        "GET",
        &format!("{SCHEDULES}?project=p"),
        Body::empty(),
    );
    wrong
        .headers_mut()
        .insert(SCREEN_HEADER, "terminal".parse().unwrap());
    let seen: ScheduleList = read(h.raw(wrong).await).await;
    assert!(seen.read_only.is_some());
}
