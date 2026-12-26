//! bot の停止中も、Deck の画面を開いている人は作業を始められる（#1455）。本番と同じ `ProcessPool` と停止ポートを
//! つなぎ、`claude` だけを偽物にする。

use std::sync::atomic::AtomicI64;

use axum::extract::ConnectInfo;
use deck_agent::{
    ClaudeRuntime, FakeSupervisor, Fence, PoolLimits, Registration, StartedBy, StopPort,
    Supervision, scope_digest,
};
use deck_api::{SCREEN_HEADER, SESSIONS_SCREEN, TOKEN_COOKIE};
use deck_service::{ApiToken, ClientAddr, TailscaleIdentity};
use deck_store::{BotControlCommit, BotControlStore, BotTable};

use crate::bot_control::pause;
use crate::common::*;
use crate::start_queue::OpenCli;

const HOST: &str = "127.0.0.1:18767";
const ALICE: &str = "alice@example.com";
/// 無操作でプロセスを止めるまでの秒数。
const IDLE: i64 = 900;

pub(crate) type Headers = Vec<(&'static str, String)>;

pub(crate) fn token() -> String {
    "0123456789abcdef".repeat(4)
}

pub(crate) fn cookie() -> Headers {
    vec![("cookie", format!("{TOKEN_COOKIE}={}", token()))]
}

pub(crate) fn tailscale() -> Headers {
    vec![("tailscale-user-login", ALICE.into())]
}

/// API のトークンの要求（`deck-cli`・アプリ・エージェント）。
pub(crate) fn bearer() -> Headers {
    vec![("authorization", format!("Bearer {}", token()))]
}

/// 画面が付ける見出し。
pub(crate) fn screen() -> Headers {
    vec![
        (SCREEN_HEADER, SESSIONS_SCREEN.into()),
        ("origin", format!("http://{HOST}")),
    ]
}

/// Deck の画面を開いている人。
fn person() -> Headers {
    [cookie(), screen()].concat()
}

/// トークンと Tailscale の利用者を求める。
pub(crate) fn lock_api(service: &Service) {
    service
        .enable_api_token(ApiToken::new(&token()).unwrap())
        .unwrap();
    service
        .enable_tailscale_identity(TailscaleIdentity::new(&[ALICE.into()], false))
        .unwrap();
}

/// 同じ PC から届いた要求。
pub(crate) fn asked(
    method: &str,
    path: &str,
    headers: Headers,
    body: &impl Serialize,
) -> Request<Body> {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, HOST)
        .header(header::CONTENT_TYPE, "application/json");
    for (name, value) in headers {
        request = request.header(name, value);
    }
    let body = Body::from(serde_json::to_vec(body).unwrap());
    let mut request = request.body(body).unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(ClientAddr::relayed(
            "127.0.0.1:40000".parse().unwrap(),
            "127.0.0.1:50000".parse().unwrap(),
        )));
    request
}

struct Deck {
    h: Harness,
    cli: OpenCli,
    port: StopPort,
    /// プールの時計。
    time: Arc<AtomicI64>,
}

/// 保存先。開き直すと、サービスを起動し直した形になる。
struct Place(tempfile::TempDir);

impl Place {
    fn new() -> Self {
        for folder in ["/tmp/ws", "/tmp/ws-work"] {
            std::fs::create_dir_all(folder).unwrap();
        }
        Self(tempfile::tempdir().unwrap())
    }

    fn store(&self) -> SqliteStore {
        SqliteStore::open(StoreLocation {
            database: self.0.path().join("deck.sqlite3"),
            backup_dir: self.0.path().join("backups"),
        })
        .unwrap()
    }

    fn open(&self, max_live_processes: Option<u32>) -> Deck {
        let d = self.unlocked(max_live_processes);
        d.lock();
        d
    }

    /// 前の Track が終わっていて、次の回に Deck が自分で作業を1つ始める Deck。担当の bot はいない。
    async fn open_with_waiting_track(&self, max_live_processes: Option<u32>) -> Deck {
        let d = self.unlocked(max_live_processes);
        let track = crate::start_queue::track_id(&d.h, 1).await;
        adopt(&d.h, &track, "adopt").await;
        crate::start_queue::wait_after_done(&d.h, 1).await;
        d.lock();
        d
    }

    /// トークンをまだ求めない Deck。
    fn unlocked(&self, max_live_processes: Option<u32>) -> Deck {
        let cli = OpenCli::default();
        let port = StopPort::new(0);
        let time = Arc::new(AtomicI64::new(T0));
        let clock = time.clone();
        let host = || HostId("deck-server".into());
        let runtime = ClaudeRuntime::new(cli.clone(), host())
            .with_stop_port(port.clone())
            .with_close_grace(Duration::from_millis(10));
        let limits = PoolLimits {
            max_live_processes,
            idle_stop_secs: Some(IDLE as u32),
        };
        let pool = deck_agent::ProcessPool::new(runtime, limits, host())
            .with_clock(move || at(clock.load(Ordering::SeqCst)));
        let h = harness_kept_on(self.store(), self.0.path().join("data"), Box::new(pool));
        h.service.set_bot_stop_port(port.clone());
        h.service.poll_works().unwrap();
        Deck { h, cli, port, time }
    }

    /// 会話の起動元の行を書く。`None` なら消す（行を残さなかった前の版の形）。
    fn write_origin(&self, id: &SessionId, body: Option<&str>) {
        let row = (BotTable::SessionOrigins, id.0.clone());
        let docs = body.map(|body| (row.0, row.1.clone(), body.into()));
        self.store()
            .bot_control_commit(&BotControlCommit {
                at: at(T0),
                expected_revision: 0,
                control: None,
                audit: vec![],
                remove: Vec::from_iter(docs.is_none().then_some(row)),
                docs: Vec::from_iter(docs),
                boots: vec![],
            })
            .unwrap();
    }

    fn origin(&self, id: &str) -> serde_json::Value {
        let body = self.store().bot_doc(BotTable::SessionOrigins, id).unwrap();
        serde_json::from_str(&body.unwrap()).unwrap()
    }
}

fn message(text: &str, k: &str) -> SendRequest {
    SendRequest {
        text: text.into(),
        interrupt: false,
        idempotency_key: key(k),
        attachments: Vec::new(),
    }
}

impl Deck {
    fn lock(&self) {
        lock_api(&self.h.service);
    }

    async fn request(
        &self,
        method: &str,
        path: &str,
        headers: Headers,
        body: &impl Serialize,
    ) -> Response {
        self.h.raw(asked(method, path, headers, body)).await
    }

    async fn post(&self, path: &str, headers: Headers, body: &impl Serialize) -> Response {
        self.request("POST", path, headers, body).await
    }

    async fn start(&self, headers: Headers, prompt: &str) -> Response {
        let request = StartSessionRequest {
            prompt: Some(prompt.into()),
            ..start_request(SessionRole::Work, prompt)
        };
        self.post("/v2/sessions", headers, &request).await
    }

    async fn started(&self, headers: Headers, prompt: &str) -> SessionId {
        let started: SessionResponse = read(self.start(headers, prompt).await).await;
        started.session.id
    }

    async fn say(&self, headers: Headers, id: &SessionId, text: &str) -> Response {
        let path = format!("/v2/sessions/{}/messages", id.0);
        self.post(&path, headers, &message(text, text)).await
    }

    /// 起こした `claude` の数。
    fn launched(&self) -> usize {
        self.cli.opened.lock().unwrap().len()
    }

    /// `index` の `claude` が受け取った発言。
    fn said(&self, index: usize) -> Vec<String> {
        let written = self.cli.script.written.lock().unwrap()[index].clone();
        let lines = written.lock().unwrap();
        lines
            .iter()
            .filter_map(|line| {
                let line: serde_json::Value = serde_json::from_str(line).unwrap();
                line["message"]["content"].as_str().map(str::to_owned)
            })
            .collect()
    }

    fn pump(&self, secs: i64) {
        self.time.fetch_add(secs, Ordering::SeqCst);
        self.h.service.pump_runtime();
    }

    /// `index` の `claude` のターンを終える。
    fn finish(&self, index: usize) {
        self.cli.finish_turn(index);
        self.h.service.pump_runtime();
    }

    /// 利用者の会話を1つ始め、無操作でプロセスを止める。
    async fn asleep(&self, prompt: &str) -> SessionId {
        let id = self.started(person(), prompt).await;
        self.finish(self.cli.last());
        self.pump(IDLE);
        let slept = self.h.service.session(&id).unwrap().session.state;
        assert_eq!(slept, SessionState::Idle);
        id
    }

    /// 終わったと確かめていない実行。
    fn live(&self) -> Vec<String> {
        let mut live: Vec<String> = self
            .port
            .registered()
            .into_iter()
            .map(|(run, _, _)| run.execution_id)
            .collect();
        live.sort();
        live
    }

    /// 止めて、停止済みにする。
    fn paused(&self) {
        pause(&self.h.service);
        self.h.service.bot_drive().unwrap();
        self.stays_paused();
    }

    fn resume(&self) {
        let mut resume = bot_command(&self.h.service, BotOperation::Resume);
        resume.confirm = true;
        try_bot_command(&self.h.service, resume).unwrap();
    }

    fn stays_paused(&self) {
        let status = self.h.service.bot_status().unwrap();
        assert_eq!(status.phase, BotPhase::Paused);
        assert!(status.unresolved.is_empty(), "{:?}", status.unresolved);
    }

    async fn thread(&self) -> String {
        let create = CreateTextThreadRequest {
            idempotency_key: key("thread"),
            title: "相談".into(),
            body: "本文".into(),
            author: None,
            anchor: None,
        };
        let made: NewThread =
            read(self.post("/v2/projects/p/threads", bearer(), &create).await).await;
        format!("/v2/threads/{}/messages", made.thread.0)
    }
}

async fn refused(response: Response) -> String {
    let refused = error(response, ApiErrorKind::Conflict).await;
    assert!(
        refused.message.starts_with("bot_pause_fenced: "),
        "{refused:?}"
    );
    refused.message
}

/// 停止の途中でも、停止済みでも、画面の人は作業を始め、fork し、止まっている会話とスレッドに話しかけられる。始めた
/// 作業は停止の確認に入らず、動いたまま停止済みになる。
#[tokio::test]
async fn a_person_at_the_screen_starts_work_while_the_bot_is_paused() {
    for who in [cookie(), tailscale()] {
        let place = Place::new();
        let d = place.open(None);
        let person = || [who.clone(), screen()].concat();
        let sleepers = [d.asleep("一").await, d.asleep("二").await];
        let thread = d.thread().await;
        pause(&d.h.service);
        for (n, id) in sleepers.iter().enumerate() {
            let status = d.h.service.bot_status().unwrap();
            assert_eq!(status.phase, [BotPhase::Pausing, BotPhase::Paused][n]);
            let before = d.launched();
            let mine = d.started(person(), &format!("始める{n}")).await;
            assert_eq!(d.said(before), [format!("始める{n}")]);
            assert!(
                d.say(person(), id, &format!("続き{n}"))
                    .await
                    .status()
                    .is_success()
            );
            assert_eq!(d.said(before + 1), [format!("続き{n}")]);
            let fork = ForkSessionRequest {
                prompt: Some("分ける".into()),
                idempotency_key: key(&format!("fork{n}")),
            };
            let path = format!("/v2/sessions/{}/fork", mine.0);
            let forked = d.post(&path, person(), &fork).await;
            assert!(forked.status().is_success());
            let sent = d
                .post(&thread, person(), &message("聞く", &format!("t{n}")))
                .await;
            assert!(sent.status().is_success());
            // スレッドの会話は、2回目は動いている。
            assert_eq!(d.launched(), before + 4 - n);
            d.h.service.bot_drive().unwrap();
            d.stays_paused();
        }
        assert!(d.live().len() >= 5, "始めた作業を止めた");
    }
}

/// 画面の人でなければ、停止中は今までどおり断る。動いている会話には送れる。
#[tokio::test]
async fn anyone_else_is_refused_while_the_bot_is_paused() {
    let place = Place::new();
    let d = place.open(None);
    let slept = d.asleep("一").await;
    let awake = d.started(bearer(), "二").await;
    let thread = d.thread().await;
    d.paused();
    let before = d.launched();
    let others: [(&str, Headers); 6] = [
        ("トークン", bearer()),
        ("トークンで画面を名乗る", [bearer(), screen()].concat()),
        ("印のない Cookie", cookie()),
        ("見出しだけの Tailscale", tailscale()),
        (
            "ほかの画面の印",
            [
                cookie(),
                vec![
                    (SCREEN_HEADER, deck_api::BOT_CONTROL_SCREEN.into()),
                    ("origin", format!("http://{HOST}")),
                ],
            ]
            .concat(),
        ),
        (
            "Origin がない",
            [cookie(), vec![(SCREEN_HEADER, SESSIONS_SCREEN.into())]].concat(),
        ),
    ];
    for (who, headers) in others {
        let told = refused(d.start(headers.clone(), who).await).await;
        assert!(told.contains("Deck の画面"), "{who}: {told}");
        refused(d.say(headers.clone(), &slept, who).await).await;
        refused(d.post(&thread, headers.clone(), &message(who, who)).await).await;
        let fork = ForkSessionRequest {
            prompt: None,
            idempotency_key: key(who),
        };
        let path = format!("/v2/sessions/{}/fork", awake.0);
        refused(d.post(&path, headers, &fork).await).await;
    }
    // 別のオリジンのページからは、停止していなくても受けない。
    let foreign = [
        cookie(),
        vec![
            (SCREEN_HEADER, SESSIONS_SCREEN.into()),
            ("origin", "https://example.com".into()),
        ],
    ]
    .concat();
    assert!(!d.start(foreign, "別").await.status().is_success());
    assert_eq!(d.launched(), before);
    // 前のターンの途中なので、順番待ちに入り、終わると渡る。
    assert!(d.say(bearer(), &awake, "次").await.status().is_success());
    d.finish(d.cli.last());
    d.h.service.pump_runtime();
    assert_eq!(d.said(d.cli.last()), ["二", "次"]);
    assert_eq!(d.launched(), before);
}

/// 停止の状態を復元するまでは、画面の人も始められない。
#[tokio::test]
async fn nobody_starts_before_the_stop_state_is_restored() {
    let place = Place::new();
    let d = place.open(None);
    d.port.set_fence(Fence::Unknown);
    let told = refused(d.start(person(), "早い").await).await;
    assert!(told.contains("少し待ってから"), "{told}");
    d.port.set_fence(Fence::Open);
    assert!(d.start(person(), "始める").await.status().is_success());
}

/// bot が始めたか、bot が仕事を頼んだ会話は、画面の人でも停止中は起こせない。サービスを起動し直しても同じ。起動元の
/// 行を読めない会話も起こさない。
#[tokio::test]
async fn a_bot_session_is_not_woken_even_by_the_person() {
    let rows = [
        (r#"{"session":"s","bot":"dot-1","provider":null}"#, false),
        (
            r#"{"session":"s","bot":null,"provider":null,"bot_work":true}"#,
            false,
        ),
        ("{", false),
        (r#"{"session":"s","bot":null,"provider":null}"#, true),
    ];
    for (row, mine) in rows {
        let place = Place::new();
        let mut d = place.open(None);
        let id = d.asleep("一").await;
        place.write_origin(&id, Some(row));
        d.paused();
        for text in ["二", "起動し直したあと"] {
            let before = d.launched();
            let sent = d.say(person(), &id, text).await;
            if mine {
                assert!(sent.status().is_success(), "{row}");
                assert_eq!(d.said(before), [text]);
            } else {
                let told = refused(sent).await;
                assert!(told.contains("bot が仕事を頼んだ会話"), "{row}: {told}");
                assert_eq!(d.launched(), before);
            }
            d.stays_paused();
            drop(d);
            d = place.open(None);
        }
        // 再開すれば、どの会話も続けられる。
        d.resume();
        assert!(d.say(person(), &id, "三").await.status().is_success());
    }
}

/// 担当の bot がいない企画で Deck が自動で始めた作業も、起動元を残すので、サービスを起動し直したあとも bot の会話と
/// 分かる。起動元を残さなかった前の版で始めたものも、Track の記録で分かる。
#[tokio::test]
async fn work_deck_started_by_itself_stays_the_bots_after_a_restart() {
    let place = Place::new();
    let d = place.open_with_waiting_track(None).await;
    let id = d.started_by_deck();
    assert_eq!(place.origin(&id.0)["bot_work"], true);
    d.finish(d.cli.last());
    d.pump(IDLE);
    pause(&d.h.service);
    refused(d.say(person(), &id, "続き").await).await;
    drop(d);
    for row_kept in [true, false] {
        if !row_kept {
            place.write_origin(&id, None);
        }
        let d = place.open(None);
        let told = refused(d.say(person(), &id, "続き").await).await;
        assert!(told.contains("bot が仕事を頼んだ会話"), "{told}");
        assert_eq!(d.launched(), 0);
    }
}

/// 停止の確認が終わっていない会話は、画面の人でも起こせない。起こすと、停止済みに進まなくなる。
#[tokio::test]
async fn a_session_still_being_confirmed_is_not_woken() {
    let place = Place::new();
    let d = place.open(None);
    let id = d.asleep("一").await;
    // 前の起動の、bot の仕事を受けた実行が、まだ終わったと言えない。
    d.port
        .register(Registration {
            execution_id: id.0.clone(),
            role: "work".into(),
            started_by: StartedBy::Manual,
            bot_work: true,
            scope_digest: scope_digest(&["/tmp/ws", &id.0]),
            supervision: Supervision::ExecutionUnit,
            supervisor: FakeSupervisor::alive(),
        })
        .unwrap();
    pause(&d.h.service);
    d.h.service.bot_drive().unwrap();
    let open = |d: &Deck| {
        let status = d.h.service.bot_status().unwrap();
        assert_eq!(status.phase, BotPhase::Pausing);
        status.unresolved.len()
    };
    assert_eq!(open(&d), 1);
    refused(d.say(person(), &id, "続き").await).await;
    drop(d);
    let d = place.open(None);
    assert_eq!(open(&d), 1);
    let told = refused(d.say(person(), &id, "続き").await).await;
    assert!(told.contains("bot が仕事を頼んだ会話"), "{told}");
    assert_eq!(d.launched(), 0);
}

/// 停止中に始めた利用者の作業を動かしたままサービスを起動し直しても、停止済みのまま。続きを話しかけられる。
#[tokio::test]
async fn a_restart_with_the_users_work_running_stays_paused() {
    let place = Place::new();
    let d = place.open(None);
    d.paused();
    let id = d.started(person(), "一").await;
    drop(d);
    let d = place.open(None);
    d.h.service.bot_drive().unwrap();
    d.stays_paused();
    refused(d.say(bearer(), &id, "二").await).await;
    assert!(d.say(person(), &id, "三").await.status().is_success());
    assert_eq!(d.said(0), ["三"]);
    d.h.service.bot_drive().unwrap();
    d.stays_paused();
}

/// 枠が空くのを待つ間：先に並んだ bot とトークンの作業は飛ばし、画面の人の作業と、画面の人が話しかけた会話だけを
/// 起こす。飛ばした作業は、順番を保って再開を待つ。
#[tokio::test]
async fn a_queued_session_starts_while_paused_only_for_the_person() {
    let place = Place::new();
    let d = place.open_with_waiting_track(Some(1)).await;
    d.started(bearer(), "動いている").await;
    let bot = d.started_by_deck();
    let left = d.started(bearer(), "残る").await;
    let asked = d.started(bearer(), "話しかける").await;
    d.started(person(), "始める").await;
    d.paused_with_queue();
    assert!(
        d.say(person(), &asked, "急いで")
            .await
            .status()
            .is_success()
    );
    assert_eq!(d.launched(), 1);
    // 先に並んだ「話しかける」から起き、ためた発言は、最初のターンのあとに渡る。
    d.finish(0);
    d.pump(5);
    assert_eq!(d.said(1), ["話しかける"]);
    d.finish(1);
    d.h.service.pump_runtime();
    assert_eq!(d.said(1), ["話しかける", "急いで"]);
    d.finish(1);
    d.pump(5);
    assert_eq!(d.said(2), ["始める"]);
    d.finish(2);
    d.pump(5);
    assert_eq!(d.launched(), 3, "bot かトークンの作業を起こした");
    for id in [&bot, &left] {
        let state = d.h.service.session(id).unwrap().session.state;
        assert_eq!(state, SessionState::Queued);
    }
    d.resume();
    d.pump(5);
    assert!(
        d.said(3)[0].contains("続きの作業"),
        "先に並んだ作業から起きる"
    );
}

/// 画面の人がためた発言を取り消すか、画面の外から書き直すと、その発言のためには起こさない。画面から書き直したものは
/// 残る。
#[tokio::test]
async fn a_cancelled_or_rewritten_row_no_longer_wakes_the_session() {
    enum Then {
        Cancel,
        Rewrite(Headers),
    }
    for (then, wakes) in [
        (Then::Cancel, false),
        (Then::Rewrite(bearer()), false),
        (Then::Rewrite(person()), true),
    ] {
        let place = Place::new();
        let d = place.open(Some(1));
        let id = d.asleep("一").await;
        let busy = d.started(person(), "二").await;
        d.paused();
        // 前の起動の会話にして、起こす順番だけを待たせる。
        drop(d);
        let d = place.open(Some(1));
        assert!(d.say(person(), &busy, "動かす").await.status().is_success());
        assert!(d.say(person(), &id, "三").await.status().is_success());
        assert_eq!(d.launched(), 1);
        let queue = d.h.service.session_queue(&id).unwrap();
        let row = deck_api::queue_paths::message(&queue.messages[0].id);
        let done = match then {
            Then::Cancel => {
                let gone = d.request("DELETE", &row, person(), &()).await;
                assert!(d.say(bearer(), &id, "四").await.status().is_success());
                gone
            }
            Then::Rewrite(headers) => {
                let edit = UpdateQueuedMessageRequest { text: "四".into() };
                d.request("PUT", &row, headers, &edit).await
            }
        };
        assert!(done.status().is_success());
        d.finish(0);
        for _ in 0..3 {
            d.pump(5);
        }
        assert_eq!(d.launched(), 1 + usize::from(wakes));
        if wakes {
            assert_eq!(d.said(1), ["四"]);
        } else {
            // 画面から話しかければ、ためた分も一緒に起きる。
            assert!(d.say(person(), &id, "五").await.status().is_success());
            d.pump(5);
            assert_eq!(d.said(1), ["四"]);
        }
        d.stays_paused();
    }
}

/// 画面の人の発言の前に、画面の外の発言がたまっていれば、列の順に渡して起きる。画面の人が取り消したら、残りだけでは
/// 起きない（#1455）。
#[tokio::test]
async fn an_earlier_message_from_elsewhere_wakes_the_session_only_with_the_persons() {
    for cancelled in [false, true] {
        let place = Place::new();
        let d = place.open(Some(1));
        let id = d.asleep("一").await;
        d.started(person(), "二").await;
        d.paused();
        // 版の切り替えの準備の間は、どちらの発言も列に残る。
        d.h.service.start_drain(60, false).unwrap();
        assert!(d.say(bearer(), &id, "外").await.status().is_success());
        assert!(d.say(person(), &id, "画面").await.status().is_success());
        let queue = d.h.service.session_queue(&id).unwrap();
        assert_eq!(queue.messages.len(), 2);
        d.h.service.stop_drain().unwrap();
        d.pump(5);
        if cancelled {
            let row = deck_api::queue_paths::message(&queue.messages[1].id);
            let gone = d.request("DELETE", &row, person(), &()).await;
            assert!(gone.status().is_success());
        }
        let before = d.launched();
        d.finish(d.cli.last());
        for _ in 0..3 {
            d.pump(5);
        }
        assert_eq!(d.launched(), before + usize::from(!cancelled));
        if !cancelled {
            assert_eq!(d.said(before)[0], "外");
            d.finish(before);
            d.pump(5);
            assert_eq!(d.said(before), ["外", "画面"]);
        }
        d.stays_paused();
    }
}

/// 画面の人の発言がたまったあとに、画面の外の発言で起きる順番に並んだ会話も、画面の人の発言のために停止中に起こす。
/// 並ぶときの印には画面の人の分が入っていないので、渡す回が知らせ直す（#1809）。
#[tokio::test]
async fn a_row_older_than_the_place_in_line_still_wakes_the_session() {
    for by_person in [true, false] {
        let place = Place::new();
        let d = place.open(Some(1));
        let id = d.asleep("一").await;
        let busy = d.started(person(), "二").await;
        drop(d);
        // 前の起動の会話にして、起こす順番だけを待たせる。
        let d = place.open(Some(1));
        assert!(d.say(person(), &busy, "動かす").await.status().is_success());
        // 版の切り替えの準備の間は、起こさずに列へ入れる。
        d.h.service.start_drain(60, false).unwrap();
        let first = if by_person { person() } else { bearer() };
        assert!(d.say(first, &id, "先").await.status().is_success());
        d.h.service.stop_drain().unwrap();
        assert!(d.say(bearer(), &id, "外").await.status().is_success());
        let state = d.h.service.session(&id).unwrap().session.state;
        assert_eq!(state, SessionState::Queued);
        d.paused_with_queue();
        d.pump(5);
        assert_eq!(d.launched(), 1);
        d.finish(0);
        for _ in 0..3 {
            d.pump(5);
        }
        assert_eq!(d.launched(), 1 + usize::from(by_person));
        if by_person {
            assert_eq!(d.said(1), ["先"]);
            d.finish(1);
            d.pump(5);
            assert_eq!(d.said(1), ["先", "外"]);
        }
        d.stays_paused();
    }
}

/// 停止と、画面の人・トークン・bot の開始が同時に来ても、停止を受け付けたあとに bot の実行は1つも始まらない。画面の
/// 人の作業は必ず始まる。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_racing_with_starts_never_lets_the_bot_through() {
    for round in 0..30 {
        let place = Place::new();
        let d = Arc::new(place.open_with_waiting_track(None).await);
        let begin = Arc::new(tokio::sync::Barrier::new(5));
        let starting = [("一", true), ("二", true), ("三", false)].map(|(prompt, by_person)| {
            let (d, begin) = (d.clone(), begin.clone());
            tokio::spawn(async move {
                let headers = if by_person { person() } else { bearer() };
                begin.wait().await;
                (
                    by_person,
                    d.start(headers, prompt).await.status().is_success(),
                )
            })
        });
        let bot = {
            let (d, begin) = (d.clone(), begin.clone());
            tokio::spawn(async move {
                begin.wait().await;
                tokio::task::spawn_blocking(move || d.h.service.start_ready_tracks().unwrap())
                    .await
                    .unwrap();
            })
        };
        begin.wait().await;
        let stop = d.clone();
        let seen = tokio::task::spawn_blocking(move || {
            // 回ごとに少しずつ遅らせて、停止が先の回と後の回の両方を作る。
            std::thread::sleep(Duration::from_micros(round * 150));
            pause(&stop.h.service);
            stop.bots()
        })
        .await
        .unwrap();
        for start in starting {
            let (by_person, started) = start.await.unwrap();
            assert!(started || !by_person, "画面の人の作業が始まらない");
        }
        bot.await.unwrap();
        d.pump(5);
        assert_eq!(d.bots(), seen, "停止のあとに bot の実行が始まった");
        assert!(d.port.pending().is_empty());
        assert!(d.live().len() >= 2);
    }
}

impl Deck {
    /// bot が動かしている実行。
    fn bots(&self) -> Vec<String> {
        let mut bots: Vec<String> = self
            .port
            .registered()
            .into_iter()
            .map(|(run, _, _)| run.execution_id)
            .filter(|id| {
                self.port
                    .unproven()
                    .iter()
                    .any(|run| &run.execution_id == id && run.started_by == StartedBy::Bot)
            })
            .collect();
        bots.sort();
        bots
    }

    /// Deck が自分で始めた作業（[`Place::open_with_waiting_track`]）。
    fn started_by_deck(&self) -> SessionId {
        self.h.service.start_ready_tracks().unwrap();
        let card = card_of(&self.h.service.snapshot().unwrap(), 1);
        let started = card.track.auto_start.unwrap().started.unwrap();
        started
            .session
            .unwrap_or_else(|| panic!("{:?}", started.error))
    }

    /// 順番待ちの bot の作業があるまま止める。
    fn paused_with_queue(&self) {
        pause(&self.h.service);
        self.h.service.bot_drive().unwrap();
        assert!(!self.h.service.bot_running());
    }
}
