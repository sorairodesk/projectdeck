use std::os::unix::fs::PermissionsExt;
use std::thread;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use deck_agent::fake::FakeAgentRuntime;
use deck_agent::{StartFrom, StartedBy};
use deck_api::{
    AgentSession, DeckEvent, ForkSessionRequest, IdempotencyKey, SessionResponse, SessionState,
};
use tower::ServiceExt;

use super::super::checkpoints::tests::{service as plain_service, work_session};
use super::super::diff::DiffPlaces;
use super::super::launch_spec;
use super::super::restart_permission::SessionOrigin;
use super::*;
use crate::workspace::preview::tests::{FAKE_SERVER, approve_preview, wait_until, worktree};

/// 試験の Deck。フォルダは最後まで残す。
struct Deck {
    service: Arc<Service>,
    dir: tempfile::TempDir,
}

impl Deck {
    /// `chrome` の設定を書いた Deck。
    fn new(chrome: &Path, max: usize) -> Self {
        Self::with_files(chrome, max, json!({}))
    }

    /// 画面のファイルの形も決めた Deck。
    fn with_files(chrome: &Path, max: usize, files: Value) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let service = Arc::new(plain_service(dir.path()));
        service
            .enable_session_diff(DiffPlaces {
                roots: vec![dir.path().canonicalize().unwrap()],
                bases: Default::default(),
            })
            .unwrap();
        fs::write(
            dir.path().join(SCREEN_FILE),
            json!({ "chrome": chrome, "max": max, "files": files }).to_string(),
        )
        .unwrap();
        assert_eq!(
            service.enable_screen(dir.path(), "http://127.0.0.1:1"),
            Ok(true)
        );
        Self { service, dir }
    }

    /// Chrome を使わない試験用。
    fn without_chrome() -> Self {
        Self::new(Path::new("/nonexistent/chrome"), 2)
    }

    /// 本物の Chrome を使う試験用。
    fn with_chrome(max: usize) -> Self {
        Self::with_chrome_and(max, json!({}))
    }

    fn with_chrome_and(max: usize, files: Value) -> Self {
        let chrome = std::env::var_os("DECK_SCREEN_CHROME")
            .expect("DECK_SCREEN_CHROME に Chrome の実行ファイルを渡す");
        Self::with_files(Path::new(&chrome), max, files)
    }

    /// `session` を、企画 `p` の `track` につなぐ。
    fn link(&self, track: &TrackId, session: &SessionId) {
        let now = self.service.clock.now();
        let mut inner = lock(&self.service.inner);
        let binding = deck_api::WorkBinding {
            target: deck_api::BindingTarget::Track(track.clone()),
            session: session.clone(),
        };
        let stored = json!({
            "id": track, "project": "p", "title": "題", "column": "in_progress",
            "created_at": now, "updated_at": now,
        });
        let stored = serde_json::from_value(stored).unwrap();
        for event in [
            DeckEvent::TrackUpdated(stored),
            DeckEvent::BindingAdded(binding),
        ] {
            self.service.record(&mut inner, now, event).unwrap();
        }
    }

    /// 承認した `preview` のある worktree。
    fn worktree(&self, name: &str) -> PathBuf {
        let dir = self.dir.path().join(name);
        fs::create_dir(&dir).unwrap();
        let (path, _) = worktree(&dir);
        approve_preview(&path, FAKE_SERVER);
        path
    }

    /// `worktree` で作業を起こしたのと同じ形で渡し、結ぶ。合言葉とセッションを返す。
    fn session(&self, worktree: &Path) -> (String, SessionId) {
        let spec = self.launch(worktree);
        let id = work_session(&self.service, worktree);
        self.service
            .bind_screen(spec.mcp_config.as_deref().unwrap(), &id);
        (token_of(&spec), id)
    }

    fn launch(&self, worktree: &Path) -> LaunchSpec {
        let mut spec = launch_spec(
            SessionRole::Work,
            worktree.to_path_buf(),
            StartFrom::New,
            None,
        );
        self.service.add_mcp_servers(&mut spec);
        spec
    }

    /// 起動ごとのファイルの数（使える合言葉の数）。
    fn launches(&self) -> usize {
        fs::read_dir(self.dir.path().join(LAUNCHES))
            .unwrap()
            .count()
    }

    fn call(&self, token: &str, tool: &str, arguments: Value) -> Result<String, String> {
        match self.service.screen_call(token, tool, &arguments)? {
            ScreenReply::Text(text) => Ok(text),
            ScreenReply::Photo { .. } => panic!("写真が返った"),
        }
    }

    fn open(&self, token: &str) -> Result<String, String> {
        self.call(token, "screen_open", json!({ "path": "/" }))
    }

    /// 使い捨てのフォルダの数（動いているブラウザの数）。
    fn browsers(&self) -> usize {
        fs::read_dir(self.dir.path().join(BROWSERS)).map_or(0, |dir| dir.count())
    }
}

/// 渡したファイルの中身。
fn config_of(spec: &LaunchSpec) -> Value {
    serde_json::from_str(&fs::read_to_string(spec.mcp_config.as_ref().unwrap()).unwrap()).unwrap()
}

fn token_of(spec: &LaunchSpec) -> String {
    let config = config_of(spec);
    let servers = config["mcpServers"].as_object().unwrap();
    let url = servers
        .iter()
        .find(|(name, _)| name.starts_with(SCREEN_MCP_SERVER))
        .unwrap()
        .1["url"]
        .as_str()
        .unwrap();
    url.strip_prefix("http://127.0.0.1:1/mcp-screen/")
        .unwrap()
        .to_owned()
}

/// 窓口に1つ頼む。
async fn ask(
    service: &Arc<Service>,
    token: &str,
    head: &[(&str, &str)],
    body: Value,
) -> (StatusCode, Value) {
    let mut request = Request::post(format!("{SCREEN_MCP_PATH}/{token}"));
    for (name, value) in head {
        request = request.header(*name, *value);
    }
    let answer = crate::mcp_router(Arc::clone(service))
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = answer.status();
    let bytes = to_bytes(answer.into_body(), 1 << 24).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

const LOCAL: [(&str, &str); 1] = [("host", "127.0.0.1:1")];

fn message(method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params })
}

/// 渡すのは、設定があり、`preview` のある worktree の作業用のセッションだけ。
#[test]
fn only_work_with_a_preview_gets_the_tools() {
    let deck = Deck::without_chrome();
    let path = deck.worktree("a");
    let spec = deck.launch(&path);
    let config = Path::new(spec.mcp_config.as_ref().unwrap());
    assert_eq!(config.parent().unwrap(), deck.dir.path().join(LAUNCHES));
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(config), 0o600);
    assert_eq!(mode(config.parent().unwrap()), 0o700);
    let [server] = spec.mcp_server_names.as_slice() else {
        panic!("{:?}", spec.mcp_server_names);
    };
    let own: Vec<&String> = spec
        .allowed_tools
        .iter()
        .filter(|tool| tool.starts_with("mcp__"))
        .collect();
    assert_eq!(
        own,
        tool_names(server)
            .collect::<Vec<_>>()
            .iter()
            .collect::<Vec<_>>()
    );
    assert_eq!(
        deck.service.screen_tools_of(&spec),
        tool_names(server).collect::<Vec<_>>()
    );
    assert!(spec.system_prompt_texts.iter().any(|text| text == GUIDE));
    // 合言葉は、名前にもファイルの名前にも出ない。
    let token = token_of(&spec);
    assert_eq!(token.len(), 64);
    assert!(!format!("{:?}{:?}", spec.mcp_server_names, config).contains(&token[..12]));

    // もう一度起こすと、合言葉もファイルも別。起動の記録は同じ設定とみなす。
    let again = deck.launch(&path);
    assert_ne!(token_of(&again), token);
    assert_ne!(again.mcp_config, spec.mcp_config);
    assert_ne!(again.mcp_server_names, spec.mcp_server_names);
    let hash = |spec: &LaunchSpec| {
        deck_agent::launch_stamp("claude_code", spec, deck.service.clock.now()).settings_hash
    };
    assert_eq!(hash(&spec), hash(&again));

    let mut chat = launch_spec(SessionRole::Chat, path.clone(), StartFrom::New, None);
    deck.service.add_mcp_servers(&mut chat);
    assert_eq!(chat.mcp_config, None);
    approve_preview(&path, r#"{"setup": ["true"]}"#);
    assert_eq!(deck.launch(&path).mcp_config, None);

    // 設定がなければ、今までどおり。
    let home = tempfile::tempdir().unwrap();
    let service = plain_service(home.path());
    assert_eq!(
        service.enable_screen(home.path(), "http://127.0.0.1:1"),
        Ok(false)
    );
    approve_preview(&path, FAKE_SERVER);
    let mut spec = launch_spec(SessionRole::Work, path, StartFrom::New, None);
    service.add_mcp_servers(&mut spec);
    assert_eq!(spec.mcp_config, None);
    assert!(!home.path().join(LAUNCHES).exists());
}

/// 知らない合言葉と、終わったセッションの合言葉は 404。ブラウザのページからの要求は受けない。
#[tokio::test]
async fn the_endpoint_knows_only_living_sessions() {
    let deck = Deck::without_chrome();
    let path = deck.worktree("a");
    let (token, id) = deck.session(&path);
    let list = || message("tools/list", json!({}));
    let (status, answer) = ask(&deck.service, &token, &LOCAL, list()).await;
    assert_eq!(status, StatusCode::OK);
    let names: Vec<&str> = answer["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, SCREEN_TOOLS);

    for head in [
        &[("host", "example.com")][..],
        &[("host", "127.0.0.1:1"), ("origin", "http://127.0.0.1:1")],
    ] {
        let (status, _) = ask(&deck.service, &token, head, list()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let other = "0".repeat(64);
    let (status, answer) = ask(&deck.service, &other, &LOCAL, list()).await;
    assert_eq!((status, answer), (StatusCode::NOT_FOUND, Value::Null));

    // 使った側に見せるわけは、エラーの返事として返す。
    let call = message(
        "tools/call",
        json!({ "name": "screen_look", "arguments": {} }),
    );
    let (status, answer) = ask(&deck.service, &token, &LOCAL, call).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer["result"]["isError"], true);
    let text = answer["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("まだ画面を開いていない"), "{text}");

    end(&deck.service, &id);
    let (status, _) = ask(&deck.service, &token, &LOCAL, list()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // 1分ごとの見回りで、終わったもののファイルを消す。使い始める前のものは残す。
    assert_eq!(deck.launches(), 1);
    deck.launch(&path);
    assert_eq!(deck.launches(), 1);
    deck.service.sweep_screens();
    assert_eq!(deck.launches(), 1);
    // Deck を止めるとき。
    deck.service.shutdown();
    assert_eq!(deck.launches(), 0);
}

/// `id` の、`worktree` で動く作業のセッション。
fn recorded(service: &Service, id: &str, worktree: &Path, state: SessionState) -> AgentSession {
    let like = work_session(service, worktree);
    AgentSession {
        id: SessionId(id.into()),
        state,
        ..service.find_session(&lock(&service.inner), &like).unwrap()
    }
}

/// `deck` で新しい作業を起こす。起動が記録を出すところは、本物の実行環境と同じにする。
fn start(
    deck: &Deck,
    runtime: &mut FakeAgentRuntime,
    worktree: &Path,
    id: &str,
) -> Result<SessionResponse, deck_api::ApiError> {
    let session = recorded(&deck.service, id, worktree, SessionState::Idle);
    let events = [DeckEvent::SessionUpdated(session)];
    runtime.pending_events.extend(events);
    let mut spec = launch_spec(SessionRole::Work, worktree.into(), StartFrom::New, None);
    spec.session_id = Some(SessionId(id.into()));
    let settings = Default::default();
    let source = (deck_api::ModelSource::Request, None);
    deck.service
        .launch(runtime, spec, Vec::new(), settings, None, source)
}

/// 起こした作業に渡した合言葉は、起動が済めばその作業に結ばれ、済まなければ残らない。
#[test]
fn a_started_session_holds_its_own_tools() {
    let deck = Deck::without_chrome();
    let path = deck.worktree("a");
    let mut runtime = FakeAgentRuntime::default();
    runtime.fail_start = true;
    start(&deck, &mut runtime, &path, "s0").unwrap_err();
    assert_eq!(deck.launches(), 0);

    runtime.fail_start = false;
    start(&deck, &mut runtime, &path, "s1").unwrap();
    assert_eq!(deck.launches(), 1);
    let (token, session) = only_grant(&deck);
    assert_eq!(session, Some(SessionId("s1".into())));
    let error = deck.call(&token, "screen_look", json!({})).unwrap_err();
    assert!(error.contains("まだ画面を開いていない"), "{error}");
}

/// 紐づけられなかった起動の合言葉は残らない。
#[test]
fn a_session_that_could_not_be_bound_leaves_nothing() {
    let deck = Deck::without_chrome();
    let path = deck.worktree("a");
    let spec = launch_spec(SessionRole::Work, path, StartFrom::New, None);
    let mut runtime = FakeAgentRuntime::default();
    let settings = Default::default();
    let source = (deck_api::ModelSource::Request, None);
    // 起動は済むが、記録が出ない。
    deck.service
        .launch(&mut runtime, spec, Vec::new(), settings, None, source)
        .unwrap_err();
    assert_eq!(deck.launches(), 0);
}

/// プロセスが終わり、続きを頼めるように残した会話の合言葉は使えない。
#[test]
fn a_session_kept_for_later_has_no_tools() {
    let deck = Deck::without_chrome();
    let path = deck.worktree("a");
    let (token, id) = deck.session(&path);
    end(&deck.service, &id);
    deck.service.keep_resumable(&id);
    assert!(!deck.service.knows_screen(&token));
    assert_eq!(deck.launches(), 0);
}

/// 閉じるように言っても終わらず、管もつないだままの偽の Chrome。ほかの命令には、決まった返事をする。
const STUBBORN_CHROME: &str = r#"#!/usr/bin/python3
import json, os
buf = b""
while True:
    chunk = os.read(3, 65536)
    if not chunk:
        break
    buf += chunk
    while b"\0" in buf:
        one, buf = buf.split(b"\0", 1)
        asked = json.loads(one)
        if asked["method"] != "Browser.close":
            answer = {"id": asked["id"], "result": {"targetId": "t", "sessionId": "s"}}
            os.write(4, json.dumps(answer).encode() + b"\0")
"#;

/// Deck を止めるとき、閉じないブラウザがいくつあっても、会話を再開できる形で残す記録と bot への知らせは、
/// 閉じるのを待つ前に保存する（待つあいだに Deck が落ちても残る）。待つ時間も、ブラウザの数だけは延びない（#1814）。
#[test]
fn stopping_saves_first_and_closes_browsers_together() {
    let chrome = tempfile::tempdir().unwrap();
    let chrome = chrome.path().join("chrome");
    fs::write(&chrome, STUBBORN_CHROME).unwrap();
    fs::set_permissions(&chrome, fs::Permissions::from_mode(0o755)).unwrap();
    // ほかの試験の子プロセスが書き込みの fd を持っていると、すぐには動かせない。
    let busy = || {
        let tried = std::process::Command::new(&chrome).output();
        tried.is_err_and(|error| error.kind() == std::io::ErrorKind::ExecutableFileBusy)
    };
    assert!(wait_until(|| !busy()));
    let deck = Deck::new(&chrome, 4);
    let service = &deck.service;
    let setup = service.screens.setup.get().unwrap();
    let watched = Watched { port: 1, bot: None };
    let ids: Vec<SessionId> = (0..4)
        .map(|n| {
            let (token, id) = deck.session(&deck.worktree(&format!("w{n}")));
            let until = Instant::now() + Duration::from_secs(20);
            let mut held = service.screens.borrow(&token, true, until).unwrap();
            let start = || Screen::start(&chrome, &setup.browsers, 1, || true);
            held.start(watched.clone(), start).unwrap();
            id
        })
        .collect();
    assert_eq!(deck.browsers(), 4);
    let project = json!({
        "id": "p", "name": "企画", "column": "in_progress", "active": true, "repos": [],
    });
    let project = serde_json::from_value(project).unwrap();
    let now = service.clock.now();
    let event = DeckEvent::ProjectUpdated(project);
    service
        .record(&mut lock(&service.inner), now, event)
        .unwrap();
    let dot = service
        .ensure_project_coordinator(&deck_api::ProjectId("p".into()))
        .unwrap();
    service.push_dot_result(&dot, Vec::new(), "知らせ".into());

    let saved = || {
        let inner = lock(&service.inner);
        let state = inner.store.state().unwrap();
        let target = deck_store::QueueTarget::Coordinator(dot.clone());
        let told = inner.store.bot_messages_for(&target).unwrap();
        let mut kept = state.sessions.iter().filter(|s| ids.contains(&s.id));
        kept.all(|s| s.state == SessionState::Unknown) && told.len() == 1
    };
    assert!(!saved());
    let began = Instant::now();
    thread::scope(|scope| {
        let stopping = scope.spawn(|| service.shutdown());
        assert!(wait_until(saved));
        assert_eq!(
            deck.browsers(),
            4,
            "記録より先に、ブラウザを閉じるのを待った"
        );
        stopping.join().unwrap();
    });
    // 1つにつき、閉じるのを3秒待ってから KILL を送る。順に閉じると12秒かかる。
    assert!(began.elapsed() < Duration::from_secs(8));
    assert_eq!(deck.browsers(), 0);
    assert_eq!(deck.launches(), 0);
}

fn only_grant(deck: &Deck) -> (String, Option<SessionId>) {
    let state = lock(&deck.service.screens.shared.state);
    assert_eq!(state.grants.len(), 1);
    let (token, grant) = state.grants.iter().next().unwrap();
    (token.clone(), grant.session.clone())
}

/// 起こし直した会話には新しい合言葉を結び、前の起動のものは使えなくする。起こし直せなければ残さない。
#[test]
fn a_revived_session_gets_new_tools() {
    let deck = Deck::without_chrome();
    let path = deck.worktree("a");
    let mut runtime = FakeAgentRuntime::default();
    let id = SessionId("s1".into());
    start(&deck, &mut runtime, &path, &id.0).unwrap();
    let (before, _) = only_grant(&deck);
    let lost = || {
        let session = recorded(&deck.service, &id.0, &path, SessionState::Unknown);
        let now = deck.service.clock.now();
        let mut inner = lock(&deck.service.inner);
        let event = DeckEvent::SessionUpdated(session);
        deck.service.record(&mut inner, now, event).unwrap();
    };
    lost();
    runtime.owned.clear();
    runtime.fail_start = true;
    let revive = |runtime: &mut FakeAgentRuntime| {
        deck.service
            .revive_if_unknown(runtime, &id, StartedBy::Manual, false)
    };
    revive(&mut runtime).unwrap_err();
    assert_eq!(only_grant(&deck).0, before);

    runtime.fail_start = false;
    revive(&mut runtime).unwrap();
    let (after, session) = only_grant(&deck);
    assert_ne!(after, before);
    assert_eq!(session, Some(id.clone()));
    assert_eq!(deck.launches(), 1);
    assert!(!deck.service.knows_screen(&before));
}

/// fork で始めた作業も、直前に始めた数に入る（#877）。
#[test]
fn a_forked_work_counts_as_just_started() {
    let deck = Deck::without_chrome();
    let path = deck.worktree("a");
    let parent = work_session(&deck.service, &path);
    // 次に偽の実行環境が付ける ID を、先に記録しておく。
    let fork = recorded(&deck.service, "fake-session-3", &path, SessionState::Idle);
    let now = deck.service.clock.now();
    let event = DeckEvent::SessionUpdated(fork);
    deck.service
        .record(&mut lock(&deck.service.inner), now, event)
        .unwrap();
    let starting = || {
        let host = deck.service.devices.service_host();
        let now = deck.service.clock.now();
        deck.service.devices.capacity().starting(host, now)
    };
    assert_eq!(starting(), 0);
    let request = ForkSessionRequest {
        prompt: None,
        idempotency_key: IdempotencyKey("f1".into()),
    };
    let forked = deck.service.fork_session(&parent, request, false).unwrap();
    assert_eq!(forked.session.id.0, "fake-session-3");
    assert_eq!(starting(), 1);
}

/// bot が起こしたセッションにする。
fn by_bot(service: &Service, id: &SessionId) {
    let origin = SessionOrigin {
        session: id.0.clone(),
        bot: Some("dot-1".into()),
        provider: Value::Null,
        bot_work: false,
    };
    service
        .bot_write_session_origin(&id.0, serde_json::to_string(&origin).unwrap())
        .unwrap();
}

/// セッションを終わった記録にする。
fn end(service: &Service, id: &SessionId) {
    let mut inner = lock(&service.inner);
    let mut session = service.find_session(&inner, id).unwrap();
    session.state = deck_api::SessionState::Done;
    let now = service.clock.now();
    service
        .record(
            &mut inner,
            now,
            deck_api::DeckEvent::SessionUpdated(session),
        )
        .unwrap();
}

/// 結ぶ前・承認の前・bot の停止中・片付けたあとは、ブラウザを起こさずに、わけを返す。
#[test]
fn a_call_that_must_wait_says_why() {
    let deck = Deck::without_chrome();
    let path = deck.worktree("a");
    let unbound = token_of(&deck.launch(&path));
    assert!(deck.service.knows_screen(&unbound));
    let error = deck.open(&unbound).unwrap_err();
    assert!(error.contains("起こしている途中"), "{error}");

    let (token, id) = deck.session(&path);
    for (tool, arguments, why) in [
        ("screen_open", json!({}), "path が要る"),
        ("screen_open", json!({ "path": 1 }), "文字列"),
        (
            "screen_open",
            json!({ "path": "/", "width": "tablet" }),
            "pc か phone",
        ),
        ("screen_act", json!({ "do": "click" }), "ref が要る"),
        ("screen_act", json!({ "do": "eval", "text": "1" }), "do は"),
        (
            "screen_act",
            json!({ "do": "scroll", "text": "left" }),
            "up か down",
        ),
        ("screen_eval", json!({}), "という道具はない"),
    ] {
        let error = deck.call(&token, tool, arguments).unwrap_err();
        assert!(error.contains(why), "{error}");
    }
    // Chrome がなければ、dev server も始めない。
    let error = deck.open(&token).unwrap_err();
    assert!(error.contains("いまは画面を開けない"), "{error}");
    assert_eq!(preview::status(&path), None);

    // 残りの時間が少なければ、起こし始めない。
    let caller = Caller {
        session: SessionId("s".into()),
        worktree: path.clone(),
        bot: None,
    };
    let watched = Watched { port: 1, bot: None };
    let soon = Instant::now() + OPEN_NEEDS / 2;
    let error = deck.service.opened(&token, &caller, watched, soon).err();
    assert!(error.unwrap().contains("続きから開く"));
    assert_eq!(lock(&deck.service.screens.shared.state).running, 0);

    // 渡した worktree と違う所で動くセッションに結んだ。
    let other = deck.worktree("b");
    let config = deck.launch(&path);
    let elsewhere = work_session(&deck.service, &other);
    deck.service
        .bind_screen(config.mcp_config.as_deref().unwrap(), &elsewhere);
    let error = deck.open(&token_of(&config)).unwrap_err();
    assert!(error.contains("変わっている"), "{error}");

    // 停止を見るのは、bot が起こしたセッションだけ。
    let look = |token: &str| deck.call(token, "screen_look", json!({})).unwrap_err();
    deck.service.bot_test_pause_now();
    assert!(look(&token).contains("まだ画面を開いていない"));
    by_bot(&deck.service, &id);
    assert_eq!(look(&token), BOT_STOPPED);
}

/// 記録より先に結んでも、はじめの挨拶を断らない。片付けもしない。
#[test]
fn a_session_not_yet_recorded_is_starting() {
    let deck = Deck::without_chrome();
    let path = deck.worktree("a");
    let spec = deck.launch(&path);
    deck.service.bind_screen(
        spec.mcp_config.as_deref().unwrap(),
        &SessionId("not-yet".into()),
    );
    assert!(deck.service.knows_screen(&token_of(&spec)));
    deck.launch(&path);
    assert!(deck.service.knows_screen(&token_of(&spec)));
}

/// 許可待ちで止めない企画（#810）では、渡した道具の名前を Deck の決まりにも入れる。
#[test]
fn the_tools_run_without_asking_under_work_autonomy() {
    let deck = Deck::without_chrome();
    let path = deck.worktree("a");
    let bases = [("p".to_owned(), ["develop".to_owned()].into())].into();
    let text = r#"{"projects": {"p": {"enabled": true}}}"#;
    let settings =
        super::super::work_autonomy::WorkAutonomySettings::read(text, &bases, &[]).unwrap();
    deck.service.enable_work_autonomy(settings).unwrap();
    let mut spec = deck.launch(&path);
    spec.push_branch = Some("feature/a".into());
    let target = deck_api::BindingTarget::Project(deck_api::ProjectId("p".into()));
    deck.service
        .apply_work_autonomy(&mut spec, &[target])
        .unwrap();
    let tree = deck_agent::Worktree::local(&path);
    let judge = |tool: &str| {
        let autonomy = spec.autonomy.as_ref().unwrap();
        autonomy.judge(tool, &json!({ "path": "/" }), None, Some(&tree))
    };
    for tool in deck.service.screen_tools_of(&spec) {
        assert_eq!(judge(&tool), deck_agent::Verdict::Read, "{tool}");
    }
    let other = judge("mcp__deck_screen_zzzzzz__screen_open");
    assert!(matches!(other, deck_agent::Verdict::Ask(_)));
}

/// 自分の worktree の dev server だけを始め、Deck を止めるときに止める。承認がまだなら始めない。
#[test]
fn the_own_dev_server_is_started_and_stopped_with_the_deck() {
    let deck = Deck::without_chrome();
    let (mine, other) = (deck.worktree("a"), deck.worktree("b"));
    let status = deck.service.start_worktree_preview(&mine).unwrap();
    assert!(wait_until(|| is_serving(&mine, status.port)));
    assert_eq!(preview::status(&other), None);
    assert!(!is_serving(&mine, status.port + 1));
    deck.service.stop_previews();
    assert!(!is_serving(&mine, status.port));

    fs::write(
        mine.join(hooks::HOOKS_FILE),
        r#"{"preview": "exec sleep 60"}"#,
    )
    .unwrap();
    let error = deck.service.start_worktree_preview(&mine).unwrap_err();
    assert!(error.message.contains("承認"), "{}", error.message);
}

/// 前の Deck が残したファイルだけを、使い始めるときに消す。
#[test]
fn leftovers_of_a_gone_deck_are_removed_at_the_start() {
    let home = tempfile::tempdir().unwrap();
    let launches = home.path().join(LAUNCHES);
    fs::create_dir(&launches).unwrap();
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let gone = launches.join(format!("{}-a.json", child.id()));
    child.wait().unwrap();
    // 並んで動いている前の版の Deck のもの。
    let living = launches.join(format!("{}-a.json", std::os::unix::process::parent_id()));
    for file in [&gone, &living] {
        fs::write(file, "{}").unwrap();
    }
    let folder = home.path().join(BROWSERS).join(gone.file_name().unwrap());
    fs::create_dir_all(&folder).unwrap();
    fs::write(home.path().join(SCREEN_FILE), r#"{"chrome": "/c"}"#).unwrap();
    let service = plain_service(home.path());
    assert_eq!(
        service.enable_screen(home.path(), "http://127.0.0.1:1"),
        Ok(true)
    );
    assert!(!gone.exists() && living.exists() && !folder.exists());
    assert!(
        service
            .enable_screen(home.path(), "http://127.0.0.1:1")
            .is_err()
    );

    // 設定を消して起こしたときも消す。
    fs::write(&gone, "{}").unwrap();
    fs::create_dir(&folder).unwrap();
    fs::remove_file(home.path().join(SCREEN_FILE)).unwrap();
    let service = plain_service(home.path());
    assert_eq!(
        service.enable_screen(home.path(), "http://127.0.0.1:1"),
        Ok(false)
    );
    assert!(!gone.exists() && living.exists() && !folder.exists());
}

/// 返事をしない Chrome を確かめている途中でも、Deck はすぐ止まる。
#[test]
fn a_silent_chrome_does_not_hold_the_stop() {
    let home = tempfile::tempdir().unwrap();
    let deck = Deck::new(&crate::screen::tests::silent_chrome(home.path()), 1);
    let path = deck.worktree("a");
    let (token, _) = deck.session(&path);
    thread::scope(|scope| {
        let calling = scope.spawn(|| deck.open(&token));
        assert!(wait_until(|| deck.browsers() == 1));
        thread::sleep(Duration::from_millis(200));
        let began = Instant::now();
        deck.service.shutdown();
        calling.join().unwrap().unwrap_err();
        assert!(began.elapsed() < Duration::from_secs(8));
    });
    assert_eq!(deck.browsers(), 0);
}

/// `text` を書いた `index.html` を置く。
fn page(worktree: &Path, body: &str) {
    fs::write(
        worktree.join("index.html"),
        format!("<!doctype html><meta charset=utf-8><title>見本</title>{body}"),
    )
    .unwrap();
}

/// 開く・押す・撮る・読む。止めると、次の呼び出しがわけを返し、開き直せる。
#[test]
#[ignore = "Chrome が要る"]
fn a_session_works_on_its_own_screen() {
    let deck = Deck::with_chrome(2);
    let path = deck.worktree("a");
    page(
        &path,
        "<p id=x>はじめ</p><button onclick=\"x.textContent='押した'; console.error('だめ')\">押す</button>",
    );
    let (token, id) = deck.session(&path);
    let list = deck.open(&token).unwrap();
    println!("{list}");
    assert!(list.starts_with("dev server は "), "{list}");
    assert!(list.contains("はじめ"), "{list}");
    // `/.deck-build` を返さないアプリでは、組み立てのことは言わない。
    assert!(!list.contains("組み立て"), "{list}");
    let line = list.lines().find(|line| line.contains("\"押す\"")).unwrap();
    let at = &line[line.rfind('[').unwrap() + 1..line.len() - 1];
    let acted = deck
        .call(&token, "screen_act", json!({ "do": "click", "ref": at }))
        .unwrap();
    assert!(acted.contains("押した"), "{acted}");
    let errors = deck.call(&token, "screen_errors", json!({})).unwrap();
    assert!(errors.contains("だめ"), "{errors}");
    let Ok(ScreenReply::Photo { png, text }) =
        deck.service.screen_call(&token, "screen_photo", &json!({}))
    else {
        panic!("写真が返らない");
    };
    assert!(
        png.starts_with(b"\x89PNG") && text.contains("1280×800"),
        "{text}"
    );
    assert_eq!(deck.browsers(), 1);

    let look = || deck.call(&token, "screen_look", json!({}));
    // 使わないでいる。
    deck.service.screen_tick(Duration::ZERO);
    assert_eq!(deck.browsers(), 0);
    let error = look().unwrap_err();
    assert!(error.contains("しばらく使わなかった"), "{error}");
    // dev server が止まる。見張りのスレッドが気づく。
    deck.open(&token).unwrap();
    deck.service.stop_preview(&path);
    assert!(wait_until(|| deck.browsers() == 0));
    let error = look().unwrap_err();
    assert!(error.contains("dev server が止まった"), "{error}");
    // セッションが終わる。
    deck.open(&token).unwrap();
    assert_eq!(deck.browsers(), 1);
    end(&deck.service, &id);
    assert!(wait_until(|| deck.browsers() == 0));
    assert!(!deck.service.knows_screen(&token));
    assert_eq!(look(), Err(GONE.into()));
    assert!(wait_until(
        || !lock(&deck.service.screens.shared.state).watching
    ));
    deck.service.stop_previews();
}

/// 組み立ての様子と画面のファイルが、開いたときと同じ写真だけを残す。
#[test]
fn a_photo_must_show_the_screen_of_now() {
    let at = |build: Option<(&str, &str)>, files: &str| Seen {
        build: Ok(build.map(|(id, state)| {
            serde_json::from_value(json!({"deck_build": 1, "id": id, "state": state})).unwrap()
        })),
        stamp: Ok(Stamp {
            head: None,
            files: Some(files.into()),
        }),
    };
    let same = |before: Seen, now: Seen| {
        same_screen(&Ok((before, 1)), (now, 1)).map(|(stamp, known)| (stamp.files, known))
    };
    let ready = |id| Some((id, "ready"));
    let shown = Ok((Some("f".to_owned()), true));
    assert_eq!(same(at(None, "f"), at(None, "f")), shown);
    assert_eq!(same(at(ready("1"), "f"), at(ready("1"), "f")), shown);
    let silent = || Seen {
        build: Err(Silent),
        ..at(None, "f")
    };
    let refused = [
        // 開く → 変える（組み立ての前・途中・済んだあと）。
        (at(None, "f"), at(None, "g")),
        (at(ready("1"), "f"), at(Some(("1", "stale")), "g")),
        (at(ready("1"), "f"), at(Some(("1", "building")), "g")),
        (at(ready("1"), "f"), at(ready("2"), "g")),
        // 変えて戻した。
        (at(ready("1"), "f"), at(ready("2"), "f")),
        // 変える → 組み立ての前か途中に開く → 済む。
        (at(Some(("1", "stale")), "g"), at(ready("2"), "g")),
        (at(Some(("1", "building")), "g"), at(ready("2"), "g")),
        (at(Some(("1", "building")), "g"), at(ready("1"), "g")),
        // 失敗と、聞けなかったとき。名前を付けないアプリ。
        (
            at(Some(("1", "failed")), "g"),
            at(Some(("1", "failed")), "g"),
        ),
        (at(ready("1"), "f"), at(Some(("1", "failed")), "f")),
        (at(ready("1"), "f"), at(None, "f")),
        (at(None, "f"), at(ready("1"), "f")),
        (silent(), silent()),
        (silent(), at(None, "f")),
        (at(None, "f"), silent()),
        (at(ready(""), "f"), at(ready(""), "f")),
    ];
    for (n, (before, now)) in refused.into_iter().enumerate() {
        assert!(same(before, now).is_err(), "{n}");
    }
    let unread = Seen {
        stamp: Err("読めない".into()),
        ..at(None, "f")
    };
    let error = same(unread, at(None, "f")).unwrap_err();
    assert!(error.contains("読めない") && error.contains("開き直して"));
    // 開けていない・自分で読み直された。
    assert!(same_screen(&Err(NOT_OPENED), (at(None, "f"), 1)).is_err());
    assert!(same_screen(&Ok((at(None, "f"), 1)), (at(None, "f"), 2)).is_err());
    // 名前を付けないアプリには、ファイルが変わったとは言わない。
    let error = same(at(ready(""), "f"), at(ready(""), "f")).unwrap_err();
    assert!(error.contains("id を返さない"), "{error}");
    // 画面のファイルを決めていなければ、組み立ての様子が分かるときだけ確かめたと言う。
    let loose = |build| Seen {
        stamp: Ok(Stamp {
            head: None,
            files: None,
        }),
        ..at(build, "")
    };
    assert_eq!(same(loose(None), loose(None)), Ok((None, false)));
    assert_eq!(same(loose(ready("1")), loose(ready("1"))), Ok((None, true)));
}

/// 写真を Track に残す。開いたあとに画面のファイルを変えたら、開き直すまで残さない。
#[test]
#[ignore = "Chrome が要る"]
fn photos_are_kept_for_the_track() {
    let deck = Deck::with_chrome_and(1, json!({ "p": ["index.html"] }));
    let path = deck.worktree("a");
    page(&path, "<p>一</p>");
    let (token, id) = deck.session(&path);
    let keep = || {
        let kept = json!({ "keep": true });
        deck.service
            .screen_call(&token, "screen_photo", &kept)
            .map(|reply| match reply {
                ScreenReply::Photo { text, .. } => text,
                ScreenReply::Text(text) => text,
            })
    };
    deck.open(&token).unwrap();
    let error = keep().unwrap_err();
    assert!(error.contains("Track につながっていない"), "{error}");

    let track = TrackId("t".into());
    deck.link(&track, &id);
    let kept = |end: &str| {
        let photos = deck.dir.path().join(PHOTOS);
        let files = fs::read_dir(photos::folder(&photos, &track));
        let names = files.into_iter().flatten().flatten();
        names
            .filter(|file| file.file_name().to_string_lossy().ends_with(end))
            .count()
    };
    let error = keep().unwrap_err();
    assert!(error.contains("開き直して"), "{error}");
    deck.open(&token).unwrap();
    assert!(keep().unwrap().contains("Deck に残した"));
    assert_eq!((kept("-pc.png"), kept("-pc.json")), (1, 1));

    page(&path, "<p>二</p>");
    let error = keep().unwrap_err();
    assert!(error.contains("変わっている"), "{error}");
    let phone = json!({ "path": "/", "width": "phone" });
    deck.call(&token, "screen_open", phone).unwrap();
    assert!(keep().unwrap().contains("Deck に残した"));
    assert_eq!((kept("-phone.png"), kept("-pc.png")), (1, 1));

    // 画面の中のリンクで別の文書へ移っても、何も変えていなければ残せる。
    let press = |list: &str, name: &str| {
        let name = format!("\"{name}\"");
        let line = list.lines().find(|line| line.contains(&name)).unwrap();
        let at = &line[line.rfind('[').unwrap() + 1..line.len() - 1];
        let press = json!({ "do": "click", "ref": at });
        deck.call(&token, "screen_act", press).unwrap()
    };
    let first = "<p>一</p><a href='/?2'>次</a><button onclick='history.back()'>前</button>";
    page(&path, first);
    let list = deck.open(&token).unwrap();
    press(&list, "次");
    keep().unwrap();
    // 直してから「戻る」を押すと、前に読んだ画面がそのまま出ることがある。
    let list = deck.call(&token, "screen_look", json!({})).unwrap();
    page(&path, "<p>二</p>");
    press(&list, "前");
    let error = keep().unwrap_err();
    assert!(error.contains("変わってから"), "{error}");
    // 直してから別の道のりを開いたときは、その前に開いた画面へは戻らない。
    page(&path, "<p>一</p>");
    deck.open(&token).unwrap();
    page(
        &path,
        "<p>二</p><button onclick='history.go(-2)'>前の前</button>",
    );
    let second = json!({ "path": "/?2" });
    let list = deck.call(&token, "screen_open", second).unwrap();
    assert!(!press(&list, "前の前").contains("一"));
    // 直す前に先読みしたものを、リンクの先に出さない。更新の時刻が古いファイルは、ブラウザが使い回す。
    let ahead = |text: &str| {
        let rules = r#"{"prefetch": [{"urls": ["/?3"], "eagerness": "immediate"}]}"#;
        page(
            &path,
            &format!(
                "<script type=speculationrules>{rules}</script><p>{text}</p><a href='/?3'>先</a>"
            ),
        );
        let old = std::time::SystemTime::now() - Duration::from_secs(2 * 24 * 60 * 60);
        let file = fs::File::options()
            .append(true)
            .open(path.join("index.html"));
        file.unwrap().set_modified(old).unwrap();
    };
    ahead("一");
    deck.open(&token).unwrap();
    thread::sleep(Duration::from_millis(500));
    ahead("二");
    let list = deck.open(&token).unwrap();
    press(&list, "先");
    let list = deck.call(&token, "screen_look", json!({})).unwrap();
    assert!(list.contains("二") && !list.contains("一"), "{list}");
    // 直す → 移る → 元に戻す。
    page(&path, first);
    let list = deck.open(&token).unwrap();
    page(&path, "<p>二</p>");
    assert!(press(&list, "次").contains("二"));
    page(&path, first);
    let error = keep().unwrap_err();
    assert!(error.contains("変わってから"), "{error}");
    // ページが自分で読み直したあとと、開けなかったあとは、開き直すまで残さない。
    page(
        &path,
        "<p>三</p><script>if (!location.hash) setTimeout(() => { location.hash = 'x'; location.reload() }, 1500)</script>",
    );
    deck.open(&token).unwrap();
    thread::sleep(Duration::from_secs(2));
    let error = keep().unwrap_err();
    assert!(error.contains("読み直された"), "{error}");
    let odd = json!({ "path": "//x" });
    deck.call(&token, "screen_open", odd).unwrap_err();
    let error = keep().unwrap_err();
    assert!(error.contains("画面を開けていない"), "{error}");
    deck.service.shutdown();
}

/// 画面のファイルを読めないときは、別の画面へ移っても、読めないわけを返す。
#[test]
#[ignore = "Chrome が要る"]
fn a_photo_without_files_says_so_after_a_move() {
    let deck = Deck::with_chrome_and(1, json!({ "p": ["nothing/**"] }));
    let path = deck.worktree("a");
    page(&path, "<a href='/?2'>次</a>");
    let (token, id) = deck.session(&path);
    deck.link(&TrackId("t".into()), &id);
    let list = deck.open(&token).unwrap();
    let at = &list[list.rfind("[e").unwrap() + 1..];
    let press = json!({ "do": "click", "ref": &at[..at.find(']').unwrap()] });
    deck.call(&token, "screen_act", press).unwrap();
    let kept = json!({ "keep": true });
    let error = deck.service.screen_call(&token, "screen_photo", &kept);
    let error = error.unwrap_err();
    assert!(error.contains("画面のファイルが1つもない"), "{error}");
    deck.service.shutdown();
}

/// 画面のファイルを変えた bot の作業が Preview に進んだとき、今の画面の写真がそろっていなければ、1回だけ頼む。
#[test]
fn a_work_without_photos_is_asked_once() {
    let deck = Deck::with_files(
        Path::new("/nonexistent/chrome"),
        1,
        json!({ "p": ["index.html"] }),
    );
    let service = &deck.service;
    let path = deck.worktree("a");
    let git = |arguments: &[&str]| {
        let git = std::process::Command::new("git")
            .arg("-C")
            .arg(&path)
            .args(arguments)
            .output();
        assert!(git.unwrap().status.success(), "{arguments:?}");
    };
    git(&["update-ref", "refs/remotes/origin/develop", "HEAD"]);
    let (_, id) = deck.session(&path);
    let track = TrackId("t".into());
    deck.link(&track, &id);
    let wanted = || service.photos_wanted(&track).unwrap();
    // 利用者が始めた作業と、画面を変えていない作業には頼まない。
    page(&path, "<p>一</p>");
    assert_eq!(wanted(), None);
    by_bot(service, &id);
    assert_eq!(wanted(), Some(id.clone()));
    fs::rename(path.join("index.html"), path.join("other.html")).unwrap();
    assert_eq!(wanted(), None);
    page(&path, "<p>一</p>");
    // コミットしても、起点とは違う。
    let who = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
    git(&["add", "index.html"]);
    git(&[&who[..], &["commit", "-qm", "x"]].concat());
    assert_eq!(wanted(), Some(id.clone()));

    // 今の画面の写真が2枚そろっていれば、頼まない。
    let keep = |width: Width| {
        let patterns = vec!["index.html".to_owned()];
        let until = Instant::now() + STAMP_MAX;
        let stamp = photos::stamp(&path, &patterns, until).unwrap();
        let note = Note {
            track: track.clone(),
            session: id.clone(),
            taken_at: service.clock.now(),
            head: None,
            files: stamp.files,
            patterns,
        };
        let photo = Photo {
            width,
            png: b"png".to_vec(),
        };
        photos::keep(&deck.dir.path().join(PHOTOS), &photo, &note).unwrap();
    };
    keep(Width::Pc);
    assert_eq!(wanted(), Some(id.clone()));
    keep(Width::Phone);
    assert_eq!(wanted(), None);
    page(&path, "<p>二</p>");
    assert_eq!(wanted(), Some(id.clone()));

    // 列が Preview に進んだときに頼む。動いている作業には、ターンのあとで渡す。
    let record = |event: DeckEvent| {
        let mut inner = lock(&service.inner);
        let now = service.clock.now();
        service.record(&mut inner, now, event).unwrap();
    };
    let session = {
        let inner = lock(&service.inner);
        let mut session = service.find_session(&inner, &id).unwrap();
        session.state = SessionState::Working;
        session
    };
    record(DeckEvent::SessionUpdated(session));
    let asked = || {
        let messages = lock(&service.inner).store.bot_messages().unwrap();
        let messages = messages.into_iter().map(|one| one.message.text);
        messages
            .filter(|text| text.contains("screen_photo"))
            .count()
    };
    let now = service.clock.now();
    let item = json!({ "repo": { "owner": "o", "name": "r" }, "number": 1 });
    let linked = json!({
        "id": track, "project": "p", "title": "題", "column": "in_progress",
        "links": [{ "item": { "kind": "issue", "data": item }, "origin": "auto" }],
        "created_at": now, "updated_at": now,
    });
    record(DeckEvent::TrackUpdated(
        serde_json::from_value(linked).unwrap(),
    ));
    service.advance_track_progress().unwrap();
    assert_eq!(asked(), 0);
    let work = json!({
        "work": { "project": "p", "repo": { "owner": "o", "name": "r" }, "issue": 1 },
        "title": "題", "column": "in_progress",
        "pr": { "number": 2, "url": "https://example.com/2", "state": "open" },
    });
    record(DeckEvent::WorkUpdated(
        serde_json::from_value(work).unwrap(),
    ));
    service.advance_track_progress().unwrap();
    assert_eq!(asked(), 1);
    service.ask_for_photos(&track);
    assert_eq!(asked(), 1);
    end(service, &id);
    assert_eq!(wanted(), None);
}

/// いっぱいなら、途中でないものを閉じて空ける。途中のものは閉じない。
#[test]
#[ignore = "Chrome が要る"]
fn the_longest_unused_browser_makes_room() {
    let deck = Deck::with_chrome(1);
    let (a, b) = (deck.worktree("a"), deck.worktree("b"));
    page(&a, "<p>あ</p>");
    page(&b, "<p>い</p>");
    let (first, _) = deck.session(&a);
    let (second, _) = deck.session(&b);
    assert!(deck.open(&first).unwrap().contains("あ"));
    assert!(deck.open(&second).unwrap().contains("い"));
    assert_eq!(deck.browsers(), 1);
    let error = deck.call(&first, "screen_look", json!({})).unwrap_err();
    assert!(error.contains("ほかの作業がブラウザを使う"), "{error}");

    // 途中のものがあるあいだは待ち、空いたら続ける。
    let until = Instant::now() + Duration::from_secs(20);
    let held = deck.service.screens.borrow(&second, false, until).unwrap();
    let soon = Instant::now() + Duration::from_millis(300);
    let refused = deck.service.screens.borrow(&first, true, soon);
    assert!(refused.err().unwrap().contains("ほかの作業"));
    // 同じセッションの2つ目の呼び出しも待つ。
    let refused = deck.service.screens.borrow(&second, false, soon);
    assert!(refused.err().unwrap().contains("前の操作"));
    thread::scope(|scope| {
        let waiting = scope.spawn(|| deck.open(&first));
        thread::sleep(Duration::from_millis(500));
        assert_eq!(deck.browsers(), 1);
        drop(held);
        assert!(waiting.join().unwrap().unwrap().contains("あ"));
    });
    assert_eq!(deck.browsers(), 1);
    deck.service.stop_screens();
    assert_eq!(deck.browsers(), 0);
    deck.service.stop_previews();
}

/// 2つまでのとき、3つめは、いちばん長く使っていないものを閉じる。閉じ終わるまで、次を起こさない。
#[test]
#[ignore = "Chrome が要る"]
fn the_limit_holds_while_a_browser_is_closing() {
    let deck = Deck::with_chrome(2);
    let works = ["a", "b", "c"].map(|name| {
        let path = deck.worktree(name);
        page(&path, "<p>あ</p>");
        deck.session(&path).0
    });
    let look = |token: &str| deck.call(token, "screen_look", json!({}));
    deck.open(&works[0]).unwrap();
    deck.open(&works[1]).unwrap();
    // 先に開いたほうを、あとから使った。
    look(&works[0]).unwrap();
    deck.open(&works[2]).unwrap();
    assert!(look(&works[0]).is_ok());
    assert!(look(&works[1]).unwrap_err().contains("ほかの作業"));

    // 使ったばかりのものと途中のものは、無操作としては閉じない。
    let screens = &deck.service.screens;
    screens.close(&works[0], "無操作", Some(IDLE));
    assert!(look(&works[0]).is_ok());
    let held = screens
        .borrow(&works[0], false, Instant::now() + IDLE)
        .unwrap();
    screens.close(&works[0], "無操作", Some(Duration::ZERO));
    drop(held);
    assert!(look(&works[0]).is_ok());

    let most = std::sync::atomic::AtomicUsize::new(0);
    let done = std::sync::atomic::AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::SeqCst) {
                most.fetch_max(deck.browsers(), Ordering::SeqCst);
                thread::sleep(Duration::from_millis(1));
            }
        });
        let closing = scope.spawn(|| screens.close(&works[0], BOT_STOPPED, None));
        thread::sleep(Duration::from_millis(5));
        let opened = deck.open(&works[1]);
        closing.join().unwrap();
        done.store(true, Ordering::SeqCst);
        opened.unwrap();
    });
    assert_eq!(most.into_inner(), 2);
    // 1つ閉じている途中なので、残りのものまでは閉じない。
    assert!(look(&works[2]).is_ok());

    // 途中のものも、Deck を止めるときは閉じ終わるまで待つ。
    let held = screens
        .borrow(&works[1], false, Instant::now() + IDLE)
        .unwrap();
    thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(Duration::from_millis(300));
            drop(held);
        });
        deck.service.stop_screens();
        assert_eq!(deck.browsers(), 0);
    });
    assert_eq!(lock(&screens.shared.state).running, 0);
    deck.service.stop_previews();
}

/// 開いたまま bot を止める・版の切り替えに入ると、見張りが閉じ、そのあとの呼び出しも断る。
#[test]
#[ignore = "Chrome が要る"]
fn a_pause_and_a_switch_close_the_screen() {
    let deck = Deck::with_chrome(2);
    let (a, b) = (deck.worktree("a"), deck.worktree("b"));
    let (by_hand, _) = deck.session(&a);
    let (bots, id) = deck.session(&b);
    by_bot(&deck.service, &id);
    deck.open(&by_hand).unwrap();
    deck.open(&bots).unwrap();
    deck.service.bot_test_pause_now();
    assert!(wait_until(|| deck.browsers() == 1));
    assert_eq!(deck.open(&bots), Err(BOT_STOPPED.into()));
    let look = || deck.call(&by_hand, "screen_look", json!({}));
    look().unwrap();
    deck.service.start_drain(60, false).unwrap();
    assert!(wait_until(|| deck.browsers() == 0));
    assert_eq!(look(), Err(SWITCHING.into()));
    deck.service.stop_drain().unwrap();
    assert!(look().unwrap_err().contains("screen_open で開く"));
    deck.service.stop_previews();
}

/// 途中の呼び出しも、止めるとすぐ、わけを返して終わる。
#[test]
#[ignore = "Chrome が要る"]
fn a_running_call_ends_with_the_reason() {
    let deck = Deck::with_chrome(2);
    let path = deck.worktree("a");
    page(&path, "<button onclick=\"for(;;);\">回る</button>");
    let (token, _) = deck.session(&path);
    let list = deck.open(&token).unwrap();
    let line = list.lines().find(|line| line.contains("\"回る\"")).unwrap();
    let at = line[line.rfind('[').unwrap() + 1..line.len() - 1].to_owned();
    let began = Instant::now();
    thread::scope(|scope| {
        let call =
            scope.spawn(|| deck.call(&token, "screen_act", json!({ "do": "click", "ref": at })));
        thread::sleep(Duration::from_secs(2));
        deck.service.screens.close(&token, BOT_STOPPED, None);
        let error = call.join().unwrap().unwrap_err();
        assert!(error.starts_with(BOT_STOPPED), "{error}");
        assert!(error.contains("届いたかもしれない"), "{error}");
    });
    assert!(began.elapsed() < Duration::from_secs(8));
    assert_eq!(deck.browsers(), 0);
    let error = deck.call(&token, "screen_look", json!({})).unwrap_err();
    assert!(error.contains(BOT_STOPPED), "{error}");
    deck.service.stop_previews();
}
