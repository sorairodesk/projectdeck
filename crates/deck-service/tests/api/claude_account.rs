//! 企画ごとの Claude のアカウント（#646、docs/claude-accounts.md）。偽の claude（ログインの確かめ）で
//! 起動の設定と判断待ちを確かめる。

use std::sync::{Arc, Mutex};

use crate::common::*;
use deck_agent::{
    ClaudeAccount, LimitSeen, LimitSignal, LoginCheck, LoginState, RateLimit, RateLimitKind,
    RateLimitSource,
};
use deck_service::ClaudeAccounts;
use deck_store::AgentConfigStore;

/// 確かめた端末（サービスの PC は `None`）とフォルダ。
type Calls = Arc<Mutex<Vec<(Option<HostId>, String)>>>;

/// 偽のログインの確かめ。答えを差し替えられ、呼ばれた端末とフォルダを残す。
#[derive(Clone)]
struct FakeLogin {
    state: Arc<Mutex<LoginState>>,
    calls: Calls,
}

impl FakeLogin {
    fn new(state: LoginState) -> Self {
        Self {
            state: Arc::new(Mutex::new(state)),
            calls: Arc::default(),
        }
    }

    fn set(&self, state: LoginState) {
        *self.state.lock().unwrap() = state;
    }

    fn calls(&self) -> Vec<(Option<HostId>, String)> {
        self.calls.lock().unwrap().clone()
    }
}

impl LoginCheck for FakeLogin {
    fn check(&self, remote: Option<&RemoteHost>, account: &ClaudeAccount) -> LoginState {
        self.calls
            .lock()
            .unwrap()
            .push((remote.map(|r| r.host.clone()), account.config_dir.clone()));
        self.state.lock().unwrap().clone()
    }
}

const LAB: &str = r#"{"accounts": {"lab": {"config_dir": "~/.claude-lab",
                                            "devices": {"macbook": "/Users/user/.claude-lab"}}},
                       "projects": {"p": "lab"}}"#;

fn enable(h: &Harness, text: &str, login: &FakeLogin) {
    let accounts = ClaudeAccounts::read(text, &["server", "macbook", "iphone"], &["p"]).unwrap();
    h.service
        .enable_claude_accounts(accounts, Arc::new(login.clone()))
        .unwrap();
}

fn lab(dir: &str) -> Option<ClaudeAccount> {
    Some(ClaudeAccount {
        name: "lab".into(),
        config_dir: dir.into(),
    })
}

/// 作業フォルダを用意できる Deck。
fn work_harness() -> Harness {
    // サービスの PC は `server`（`limit_for` が枠切れを残す端末）。
    let devices = Devices::none().serving(HostId("server".into()), Vec::new());
    let h = harness_full(MemoryStore::default(), None, true, None, devices);
    h.service.poll_works().unwrap();
    h
}

fn starts(h: &Harness) -> Vec<LaunchSpec> {
    h.runtime
        .calls()
        .into_iter()
        .filter_map(|call| match call {
            RuntimeCall::Start(spec) => Some(spec),
            _ => None,
        })
        .collect()
}

fn last_start(h: &Harness) -> LaunchSpec {
    starts(h).pop().expect("起動していない")
}

fn work_request(k: &str) -> StartSessionRequest {
    let mut request = start_request(SessionRole::Work, k);
    request.target = BindingTarget::Work(work_ref(1));
    request
}

/// 開いている「アカウントを使えない」判断待ち。
async fn account_asks(h: &Harness) -> Vec<AttentionItem> {
    h.state()
        .await
        .attention
        .into_iter()
        .filter(|item| item.id.0.starts_with("claude-account:"))
        .collect()
}

fn closed(h: &Harness, id: &AttentionId) -> AttentionItem {
    h.service
        .resolved_attention()
        .unwrap()
        .items
        .into_iter()
        .find(|item| &item.id == id)
        .unwrap_or_else(|| panic!("{} が閉じていない", id.0))
}

/// #2 の Track を、#1 の Track の PR が merge されたら自動で始める形にする（始める直前まで）。
async fn waiting_track(h: &Harness) {
    h.service.poll_works().unwrap();
    let state = h.state().await;
    let first = card_of(&state, 1).track.id;
    let second = card_of(&state, 2).track.id;
    let after = SetTrackAfterRequest {
        after: vec![first.clone()],
        auto_start: true,
        prompt: None,
        idempotency_key: key("after"),
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{second}/after"), &after).await).await;
    // 始めるのは、利用者が採用した Track だけ（#845）。
    adopt(h, &second.0, "adopt-2").await;
    let link = link_request(TrackItem::Pr(item(7)), "link");
    let _: Track = read(h.post(&format!("/v2/tracks/{first}/links"), &link).await).await;
    let mut work = work_summary(1, Column::Todo);
    work.updated_at = Some(at(T0));
    work.pr = Some(pr(PrState::Merged));
    h.emit(vec![DeckEvent::WorkUpdated(work)]);
}

async fn second_started(h: &Harness) -> Option<AutoStarted> {
    card_of(&h.state().await, 2)
        .track
        .auto_start
        .and_then(|auto| auto.started)
}

/// アカウントを書いていなければ、今までどおり（確かめもしない）。書いた企画でも、会話用と統括 bot は
/// 今までどおり。
#[tokio::test]
async fn without_an_account_nothing_changes_and_only_work_sessions_use_it() {
    let h = work_harness();
    read::<SessionResponse>(h.post("/v2/sessions", &work_request("w0")).await).await;
    assert_eq!(last_start(&h).claude_account, None);

    // どの企画にも書いていなければ、使わない。
    let login = FakeLogin::new(LoginState::Ready);
    let empty =
        ClaudeAccounts::read(r#"{"accounts": {"lab": {"config_dir": "/a/b"}}}"#, &[], &[]).unwrap();
    h.service
        .enable_claude_accounts(empty, Arc::new(login.clone()))
        .unwrap();
    read::<SessionResponse>(h.post("/v2/sessions", &work_request("w1")).await).await;
    assert_eq!(last_start(&h).claude_account, None);
    assert!(login.calls().is_empty());

    let h = work_harness();
    enable(&h, LAB, &login);
    h.start(SessionRole::Chat, "c1").await;
    assert_eq!(last_start(&h).claude_account, None, "会話用は今までどおり");
    assert!(login.calls().is_empty());
}

/// 企画にアカウントを書くと、作業セッション（新規・fork・再開）はそのフォルダで起こす。確かめは少しの
/// 間は覚えておく。
#[tokio::test]
async fn work_sessions_of_the_project_run_on_its_account() {
    let h = work_harness();
    let login = FakeLogin::new(LoginState::Ready);
    enable(&h, LAB, &login);
    let started: SessionResponse = read(h.post("/v2/sessions", &work_request("w1")).await).await;
    let spec = last_start(&h);
    assert_eq!(spec.claude_account, lab("~/.claude-lab"));
    assert_eq!(spec.remote, None);
    assert_eq!(login.calls(), [(None, "~/.claude-lab".to_string())]);

    h.service.pump_runtime();
    h.fork(&started.session.id, "f1").await;
    assert_eq!(last_start(&h).claude_account, lab("~/.claude-lab"));
    assert_eq!(login.calls().len(), 1, "10分のうちは確かめ直さない");

    h.advance(601);
    read::<SessionResponse>(h.post("/v2/sessions", &work_request("w2")).await).await;
    assert_eq!(login.calls().len(), 2);
}

/// 別の端末で動く作業セッションには、その端末のフォルダを渡し、その端末で確かめる。
#[tokio::test]
async fn a_remote_work_session_uses_the_folder_written_for_that_device() {
    let h = harness_full(MemoryStore::default(), None, true, None, devices());
    h.service.poll_works().unwrap();
    let login = FakeLogin::new(LoginState::FolderOnly);
    enable(&h, LAB, &login);
    let on = SetDeviceAvailableRequest { available: true };
    read::<Device>(h.post("/v2/devices/macbook/available", &on).await).await;
    read::<SessionResponse>(h.post("/v2/sessions", &work_request("w1")).await).await;
    let spec = last_start(&h);
    assert_eq!(spec.remote.map(|r| r.host), Some(HostId("macbook".into())));
    assert_eq!(spec.claude_account, lab("/Users/user/.claude-lab"));
    assert_eq!(
        login.calls(),
        [(
            Some(HostId("macbook".into())),
            "/Users/user/.claude-lab".to_string()
        )]
    );
}

/// フォルダがなければ始めず（既定のアカウントには回さない）、Deck が判断待ちを1つだけ出す。直れば
/// 判断待ちは閉じ、止めていた作業は次の見回りでそのアカウントで始まる。
#[tokio::test]
async fn a_missing_folder_holds_the_work_and_the_ask_closes_once_fixed() {
    let h = work_harness();
    let login = FakeLogin::new(LoginState::NoFolder);
    enable(&h, LAB, &login);
    waiting_track(&h).await;

    let before = starts(&h).len();
    for _ in 0..3 {
        h.service.start_ready_tracks().unwrap();
        h.advance(30);
    }
    assert_eq!(starts(&h).len(), before, "始めない");
    assert_eq!(second_started(&h).await, None, "Track は待ったまま");
    let asks = account_asks(&h).await;
    let [ask] = asks.as_slice() else {
        panic!("1件だけ: {asks:?}");
    };
    assert!(
        ask.id.0.starts_with("claude-account:p:lab:"),
        "{}",
        ask.id.0
    );
    assert!(!ask.id.0.contains('/'), "URL の道のりに置ける");
    assert_eq!(ask.kind, AttentionKind::Blocked);
    assert!(ask.options.is_empty());
    assert_eq!(ask.deadline, None);
    assert_eq!(ask.on_timeout, TimeoutDefault::Hold);
    assert!(
        ask.ask
            .contains("CLAUDE_CONFIG_DIR=~/.claude-lab claude auth login"),
        "{}",
        ask.ask
    );
    assert!(ask.ask.contains("既定のアカウントには回しません"));

    // 手で始めても断る。判断待ちは増やさない。
    error(
        h.post("/v2/sessions", &work_request("w1")).await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert_eq!(account_asks(&h).await.len(), 1);
    // 会話用は止めない。
    h.start(SessionRole::Chat, "c1").await;
    assert_eq!(last_start(&h).claude_account, None);

    login.set(LoginState::Ready);
    h.advance(61);
    let before = starts(&h).len();
    h.service.start_ready_tracks().unwrap();
    assert!(account_asks(&h).await.is_empty());
    let done = closed(&h, &ask.id);
    assert_eq!(done.resolution, Some(AttentionResolution::Superseded));
    assert_eq!(starts(&h).len(), before + 1, "次の見回りで始める");
    assert_eq!(last_start(&h).claude_account, lab("~/.claude-lab"));
    let started = second_started(&h).await.unwrap();
    assert!(started.session.is_some());
}

/// 理由が変われば前のものを差し替える。利用者が閉じたら、同じ理由のあいだは出し直さない（始めないまま）。
#[tokio::test]
async fn a_new_reason_replaces_the_ask_and_a_dismissed_one_stays_closed() {
    let h = work_harness();
    let login = FakeLogin::new(LoginState::NoFolder);
    enable(&h, LAB, &login);
    waiting_track(&h).await;
    h.service.start_ready_tracks().unwrap();
    let first = account_asks(&h).await[0].id.clone();

    login.set(LoginState::NotLoggedIn);
    h.advance(61);
    h.service.start_ready_tracks().unwrap();
    let asks = account_asks(&h).await;
    let [second] = asks.as_slice() else {
        panic!("1件だけ: {asks:?}");
    };
    assert_ne!(second.id, first);
    assert_eq!(second.replaces.as_ref(), Some(&first));
    assert!(second.ask.contains("ログインしていない"), "{}", second.ask);

    let dismiss = AttentionAnswer::Dismiss(DismissAnswer { reason: None });
    let _: AttentionItem = read(answer(&h, &second.id, dismiss, "d1").await).await;
    let before = starts(&h).len();
    for _ in 0..2 {
        h.advance(61);
        h.service.start_ready_tracks().unwrap();
    }
    assert!(account_asks(&h).await.is_empty(), "閉じたので出し直さない");
    assert_eq!(starts(&h).len(), before, "始めないまま");
}

/// 端末に書いたフォルダがない端末では始めない（既定のアカウントにも、ほかの端末のフォルダにも回さない）。
#[tokio::test]
async fn an_account_without_a_folder_for_the_host_is_not_used_there() {
    let h = work_harness();
    let login = FakeLogin::new(LoginState::Ready);
    enable(
        &h,
        r#"{"accounts": {"lab": {"devices": {"macbook": "/Users/user/.claude-lab"}}},
            "projects": {"p": "lab"}}"#,
        &login,
    );
    error(
        h.post("/v2/sessions", &work_request("w1")).await,
        ApiErrorKind::Conflict,
    )
    .await;
    let asks = account_asks(&h).await;
    assert_eq!(asks.len(), 1);
    assert!(
        asks[0].ask.contains("claude-accounts.json"),
        "{}",
        asks[0].ask
    );
    assert!(login.calls().is_empty());
}

/// 2つのアカウントを書き、企画 p はファイルで lab にする。
const TWO: &str = r#"{"accounts": {"lab": {"config_dir": "~/.claude-lab"},
                                   "work": {"config_dir": "~/.claude-work"}},
                      "projects": {"p": "lab"}}"#;

fn two(h: &Harness, login: &FakeLogin) {
    enable(h, TWO, login);
}

fn pick(
    project: &str,
    account: Option<&str>,
    default_login: bool,
    k: &str,
) -> SetProjectClaudeAccountRequest {
    SetProjectClaudeAccountRequest {
        project: ProjectId(project.into()),
        account: account.map(Into::into),
        default_login,
        idempotency_key: key(k),
    }
}

fn named(dir: &str, name: &str) -> Option<ClaudeAccount> {
    Some(ClaudeAccount {
        name: name.into(),
        config_dir: dir.into(),
    })
}

/// 起動の記録の最後に残ったアカウントの名前。
async fn recorded(h: &Harness, id: &SessionId) -> Option<String> {
    let shown: SessionResponse = read(h.get(&format!("/v2/sessions/{id}")).await).await;
    shown.launches.last().and_then(|l| l.claude_account.clone())
}

/// 作業セッションの起動の記録には、アカウントの名前だけが残る（フォルダの道のりは残さない）。
#[tokio::test]
async fn the_launch_record_keeps_the_account_name_only() {
    let h = work_harness();
    let login = FakeLogin::new(LoginState::Ready);
    enable(&h, LAB, &login);
    let started: SessionResponse = read(h.post("/v2/sessions", &work_request("w1")).await).await;
    let id = started.session.id;
    assert_eq!(recorded(&h, &id).await.as_deref(), Some("lab"));
    let shown = h.get(&format!("/v2/sessions/{id}")).await;
    let text = String::from_utf8(
        shown
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(!text.contains(".claude-lab"), "{text}");

    // 既定のログインで起こしたセッションには名前を残さない。
    let h = work_harness();
    let started: SessionResponse = read(h.post("/v2/sessions", &work_request("w1")).await).await;
    assert_eq!(recorded(&h, &started.session.id).await, None);
}

/// 画面で選んだ対応はファイルの対応より先に使う。「既定のログイン」は対応を外し、省くとファイルの
/// 対応に戻る。一覧には名前と出どころだけを返す。
#[tokio::test]
async fn the_screen_choice_comes_before_the_file() {
    let h = work_harness();
    let login = FakeLogin::new(LoginState::Ready);
    two(&h, &login);

    let listed: ClaudeAccountsResponse = read(h.get("/v2/claude-accounts").await).await;
    assert_eq!(listed.accounts, ["lab", "work"]);
    assert_eq!(
        listed.selected,
        [ProjectClaudeAccount {
            project: ProjectId("p".into()),
            account: Some("lab".into()),
            source: ClaudeAccountSource::File,
        }]
    );
    let text = serde_json::to_string(&listed).unwrap();
    assert!(!text.contains(".claude"), "フォルダは返さない: {text}");

    let chosen: ClaudeAccountsResponse = read(
        h.post(
            "/v2/project-claude-account",
            &pick("p", Some("work"), false, "c1"),
        )
        .await,
    )
    .await;
    assert_eq!(chosen.selected[0].account.as_deref(), Some("work"));
    assert_eq!(chosen.selected[0].source, ClaudeAccountSource::Screen);
    read::<SessionResponse>(h.post("/v2/sessions", &work_request("w1")).await).await;
    assert_eq!(
        last_start(&h).claude_account,
        named("~/.claude-work", "work")
    );

    let chosen: ClaudeAccountsResponse = read(
        h.post("/v2/project-claude-account", &pick("p", None, true, "c2"))
            .await,
    )
    .await;
    assert_eq!(chosen.selected[0].account, None);
    assert_eq!(chosen.selected[0].source, ClaudeAccountSource::Screen);
    read::<SessionResponse>(h.post("/v2/sessions", &work_request("w2")).await).await;
    assert_eq!(last_start(&h).claude_account, None, "既定のログイン");

    let back: ClaudeAccountsResponse = read(
        h.post("/v2/project-claude-account", &pick("p", None, false, "c3"))
            .await,
    )
    .await;
    assert_eq!(back.selected[0].source, ClaudeAccountSource::File);
    read::<SessionResponse>(h.post("/v2/sessions", &work_request("w3")).await).await;
    assert_eq!(last_start(&h).claude_account, lab("~/.claude-lab"));
}

/// 知らない名前・知らない企画・両方の指定は断る。アカウントを書いていなければ選べない。
#[tokio::test]
async fn unknown_names_and_projects_are_refused() {
    let h = work_harness();
    let login = FakeLogin::new(LoginState::Ready);
    two(&h, &login);
    error(
        h.post(
            "/v2/project-claude-account",
            &pick("p", Some("other"), false, "x1"),
        )
        .await,
        ApiErrorKind::Invalid,
    )
    .await;
    error(
        h.post(
            "/v2/project-claude-account",
            &pick("p", Some("lab"), true, "x2"),
        )
        .await,
        ApiErrorKind::Invalid,
    )
    .await;
    error(
        h.post(
            "/v2/project-claude-account",
            &pick("nope", Some("lab"), false, "x3"),
        )
        .await,
        ApiErrorKind::NotFound,
    )
    .await;
    let listed: ClaudeAccountsResponse = read(h.get("/v2/claude-accounts").await).await;
    assert_eq!(
        listed.selected[0].source,
        ClaudeAccountSource::File,
        "変えていない"
    );

    let h = work_harness();
    let empty: ClaudeAccountsResponse = read(h.get("/v2/claude-accounts").await).await;
    assert!(empty.accounts.is_empty() && empty.selected.is_empty());
    error(
        h.post("/v2/project-claude-account", &pick("p", None, true, "x4"))
            .await,
        ApiErrorKind::Invalid,
    )
    .await;
}

/// bot の道具と窓口からは変えられない（道具に出さず、クラウドの窓口は画面の API に届かない）。
#[tokio::test]
async fn bots_cannot_change_the_account() {
    let h = work_harness();
    let login = FakeLogin::new(LoginState::Ready);
    two(&h, &login);
    let app = mcp_router(h.service.clone());
    let listed = mcp(&app, "global", "tools/list", serde_json::json!({})).await;
    let names: Vec<String> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    assert!(!names.is_empty());
    assert!(
        names.iter().all(|name| !name.contains("account")),
        "{names:?}"
    );
    let cloud = cloud_router(h.service.clone());
    let body = serde_json::to_string(&pick("p", Some("work"), false, "b1")).unwrap();
    let request = Request::post("/v2/project-claude-account")
        .header(header::HOST, "deck-server.example.ts.net")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap();
    assert_eq!(
        cloud.oneshot(request).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let listed: ClaudeAccountsResponse = read(h.get("/v2/claude-accounts").await).await;
    assert_eq!(listed.selected[0].source, ClaudeAccountSource::File);
}

/// 再開と fork は、企画の今の対応ではなく、そのセッションに残った名前で起こす。名前が残っていない
/// セッションは今の対応で起こす。
#[tokio::test]
async fn resume_and_fork_use_the_recorded_account() {
    let h = work_harness();
    let login = FakeLogin::new(LoginState::Ready);
    two(&h, &login);
    let started: SessionResponse = read(h.post("/v2/sessions", &work_request("w1")).await).await;
    let id = started.session.id;
    assert_eq!(recorded(&h, &id).await.as_deref(), Some("lab"));
    // 企画を work に変えても、lab で始めたセッションの fork は lab で起こす。
    read::<ClaudeAccountsResponse>(
        h.post(
            "/v2/project-claude-account",
            &pick("p", Some("work"), false, "c1"),
        )
        .await,
    )
    .await;
    h.service.pump_runtime();
    let forked = h.fork(&id, "f1").await;
    assert_eq!(last_start(&h).claude_account, lab("~/.claude-lab"));
    assert_eq!(
        recorded(&h, &forked.session.id).await.as_deref(),
        Some("lab")
    );

    // 前の実行のセッションとして残ったものを起こし直すときも lab。
    let work = tempfile::tempdir().unwrap();
    h.service.shutdown();
    let mut kept = session(&id.0, SessionState::Unknown);
    kept.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    kept.role = Some(SessionRole::Work);
    kept.cwd = Some(work.path().display().to_string());
    h.emit(vec![DeckEvent::SessionUpdated(kept)]);
    let path = format!("/v2/sessions/{id}/messages");
    let _: SendOutcome = read(h.post(&path, &say("続きをお願い", "r1")).await).await;
    let spec = last_start(&h);
    assert_eq!(spec.start, StartFrom::Resume(id.clone()));
    assert_eq!(spec.claude_account, lab("~/.claude-lab"));

    // 新しく始めるセッションは今の対応（work）。
    read::<SessionResponse>(h.post("/v2/sessions", &work_request("w2")).await).await;
    assert_eq!(
        last_start(&h).claude_account,
        named("~/.claude-work", "work")
    );
}

/// 起動したセッションと同じ場所・紐づけで、起動の記録だけがない（前の版で起こした）セッションを置く。
async fn copy_without_records(h: &Harness, from: &SessionId, id: &str) -> SessionId {
    let shown: SessionResponse = read(h.get(&format!("/v2/sessions/{from}")).await).await;
    let mut copy = shown.session;
    copy.id = SessionId(id.into());
    // 応答には作業フォルダを出さないので、実在する場所を書く。
    std::fs::create_dir_all("/tmp/deck-test-x").unwrap();
    copy.cwd = Some("/tmp/deck-test-x".into());
    h.emit(vec![
        DeckEvent::SessionUpdated(copy),
        DeckEvent::BindingAdded(WorkBinding {
            target: BindingTarget::Work(work_ref(1)),
            session: SessionId(id.into()),
        }),
    ]);
    SessionId(id.into())
}

fn fork_request(k: &str) -> ForkSessionRequest {
    ForkSessionRequest {
        prompt: None,
        idempotency_key: key(k),
    }
}

/// 名前を残す前の版で起こしたセッションは、今の企画の対応で起こし直す。
#[tokio::test]
async fn sessions_from_older_versions_follow_the_project() {
    let h = work_harness();
    let login = FakeLogin::new(LoginState::Ready);
    two(&h, &login);
    let started: SessionResponse = read(h.post("/v2/sessions", &work_request("w1")).await).await;
    let old = copy_without_records(&h, &started.session.id, "old").await;
    h.service.pump_runtime();
    h.fork(&old, "f1").await;
    assert_eq!(
        last_start(&h).claude_account,
        lab("~/.claude-lab"),
        "今の対応"
    );
}

/// 既定のログインで起こしたセッションは、あとで企画にアカウントを選んでも既定のログインで起こす
/// （会話の記録は既定のフォルダにある）。
#[tokio::test]
async fn default_login_sessions_stay_on_the_default_login() {
    let h = work_harness();
    let login = FakeLogin::new(LoginState::Ready);
    two(&h, &login);
    read::<ClaudeAccountsResponse>(
        h.post("/v2/project-claude-account", &pick("p", None, true, "c1"))
            .await,
    )
    .await;
    let started: SessionResponse = read(h.post("/v2/sessions", &work_request("w1")).await).await;
    let id = started.session.id;
    let shown: SessionResponse = read(h.get(&format!("/v2/sessions/{id}")).await).await;
    let last = shown.launches.last().unwrap();
    assert!(last.claude_default_login);
    assert_eq!(last.claude_account, None);
    // 企画を lab に選び直しても、このセッションの fork は既定のログイン。
    read::<ClaudeAccountsResponse>(
        h.post(
            "/v2/project-claude-account",
            &pick("p", Some("lab"), false, "c2"),
        )
        .await,
    )
    .await;
    h.service.pump_runtime();
    let forked = h.fork(&id, "f1").await;
    assert_eq!(last_start(&h).claude_account, None);
    let shown: SessionResponse =
        read(h.get(&format!("/v2/sessions/{}", forked.session.id)).await).await;
    assert!(shown.launches.last().unwrap().claude_default_login);
}

/// アカウントごとにログインの状態を分ける偽の確かめ。名前を入れたアカウントはフォルダがない。
#[derive(Clone, Default)]
struct PerAccount(Arc<Mutex<Vec<String>>>);

impl LoginCheck for PerAccount {
    fn check(&self, _remote: Option<&RemoteHost>, account: &ClaudeAccount) -> LoginState {
        if self.0.lock().unwrap().contains(&account.name) {
            LoginState::NoFolder
        } else {
            LoginState::Ready
        }
    }
}

/// 残った名前のアカウントを今は使えなければ、既定のアカウントにも今の対応（work）にも回さずに断る。
/// 断る文にはフォルダの道のりを入れない。残った名前がファイルから消えていても同じく断る。
#[tokio::test]
async fn lost_accounts_are_refused_without_folder_paths() {
    // ファイルにないアカウント gone で起こした記録を、前の起動の分として置いておく。
    let mut store = MemoryStore::default();
    store
        .add_launch_stamp(
            &SessionId("on-gone".into()),
            &LaunchStamp {
                executor: "claude_code".into(),
                model: None,
                effort: None,
                permission_mode: None,
                settings_hash: "h".into(),
                at: at(T0),
                model_source: None,
                role_model_saved: false,
                budget_downgraded_from: None,
                cli_version: None,
                claude_account: Some("gone".into()),
                claude_default_login: false,
            },
        )
        .unwrap();
    let h = harness_built(store, None, true, None);
    h.service.poll_works().unwrap();
    let check = PerAccount::default();
    let accounts = ClaudeAccounts::read(TWO, &["server", "macbook", "iphone"], &["p"]).unwrap();
    h.service
        .enable_claude_accounts(accounts, Arc::new(check.clone()))
        .unwrap();
    let started: SessionResponse = read(h.post("/v2/sessions", &work_request("w1")).await).await;
    let id = started.session.id;
    assert_eq!(last_start(&h).claude_account, lab("~/.claude-lab"));
    read::<ClaudeAccountsResponse>(
        h.post(
            "/v2/project-claude-account",
            &pick("p", Some("work"), false, "c1"),
        )
        .await,
    )
    .await;
    check.0.lock().unwrap().push("lab".into());
    h.advance(601);
    h.service.pump_runtime();
    let before = starts(&h).len();
    let refused = error(
        h.post(&format!("/v2/sessions/{id}/fork"), &fork_request("f2"))
            .await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert!(
        refused.message.contains("アカウント lab"),
        "{}",
        refused.message
    );
    assert!(!refused.message.contains(".claude"), "{}", refused.message);
    assert_eq!(refused.hint, Some(ApiErrorHint::NewSession));
    assert_eq!(starts(&h).len(), before, "work にも既定にも回さない");
    assert!(
        account_asks(&h).await.is_empty(),
        "企画のアカウントの判断待ちは出さない"
    );
    // 新しく始めるセッションは今の対応（work）で動く。
    read::<SessionResponse>(h.post("/v2/sessions", &work_request("w2")).await).await;
    assert_eq!(
        last_start(&h).claude_account,
        named("~/.claude-work", "work")
    );

    let before = starts(&h).len();
    let gone = copy_without_records(&h, &id, "on-gone").await;
    let refused = error(
        h.post(&format!("/v2/sessions/{gone}/fork"), &fork_request("f3"))
            .await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert!(
        refused.message.contains("アカウント gone"),
        "{}",
        refused.message
    );
    assert_eq!(starts(&h).len(), before);
}

/// 選んだ対応のファイルが壊れていても Deck は動き（ファイルの対応で）、上書きで消さないよう選び直しは
/// 断る。名前でない項目と、名前に使えない文字の項目は読み飛ばす。
#[tokio::test]
async fn a_broken_choices_file_does_not_stop_the_deck() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("claude-account-choices.json");
    let login = FakeLogin::new(LoginState::Ready);
    let accounts = || ClaudeAccounts::read(TWO, &["server", "macbook", "iphone"], &["p"]).unwrap();
    std::fs::write(&file, "{not json").unwrap();
    let h = work_harness();
    h.service
        .enable_claude_accounts_saved(accounts(), Arc::new(login.clone()), file.clone())
        .unwrap();
    let listed: ClaudeAccountsResponse = read(h.get("/v2/claude-accounts").await).await;
    assert_eq!(listed.selected[0].source, ClaudeAccountSource::File);
    error(
        h.post(
            "/v2/project-claude-account",
            &pick("p", Some("work"), false, "c1"),
        )
        .await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "{not json");

    std::fs::write(
        &file,
        r#"{"projects": {"p": {"later": 1}, "q": "a:b", "r": "work"}}"#,
    )
    .unwrap();
    let h = work_harness();
    h.service
        .enable_claude_accounts_saved(accounts(), Arc::new(login.clone()), file.clone())
        .unwrap();
    let listed: ClaudeAccountsResponse = read(h.get("/v2/claude-accounts").await).await;
    assert_eq!(
        listed
            .selected
            .iter()
            .map(|s| (s.project.0.as_str(), s.account.as_deref(), s.source))
            .collect::<Vec<_>>(),
        [
            ("p", Some("lab"), ClaudeAccountSource::File),
            ("r", Some("work"), ClaudeAccountSource::Screen),
        ]
    );
}

/// 同じ鍵で送り直すと、同じ答えを返し、ファイルを書き直さない。
#[tokio::test]
async fn resending_the_same_key_does_not_write_again() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("claude-account-choices.json");
    let login = FakeLogin::new(LoginState::Ready);
    let accounts = ClaudeAccounts::read(TWO, &["server", "macbook", "iphone"], &["p"]).unwrap();
    let h = work_harness();
    h.service
        .enable_claude_accounts_saved(accounts, Arc::new(login.clone()), file.clone())
        .unwrap();
    let first: ClaudeAccountsResponse = read(
        h.post(
            "/v2/project-claude-account",
            &pick("p", Some("work"), false, "c1"),
        )
        .await,
    )
    .await;
    std::fs::remove_file(&file).unwrap();
    let again: ClaudeAccountsResponse = read(
        h.post(
            "/v2/project-claude-account",
            &pick("p", Some("work"), false, "c1"),
        )
        .await,
    )
    .await;
    assert_eq!(first, again);
    assert!(!file.exists(), "送り直しでは書かない");
}

/// 画面で選んだ対応はファイルに残り、作り直した Deck でも使う。知らない欄は読み飛ばす。
#[tokio::test]
async fn the_choice_is_saved_and_read_back() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("claude-account-choices.json");
    let login = FakeLogin::new(LoginState::Ready);
    let accounts = || ClaudeAccounts::read(TWO, &["server", "macbook", "iphone"], &["p"]).unwrap();
    {
        let h = work_harness();
        h.service
            .enable_claude_accounts_saved(accounts(), Arc::new(login.clone()), file.clone())
            .unwrap();
        read::<ClaudeAccountsResponse>(
            h.post("/v2/project-claude-account", &pick("p", None, true, "c1"))
                .await,
        )
        .await;
    }
    let text = std::fs::read_to_string(&file).unwrap();
    let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["projects"]["p"], serde_json::Value::Null);
    value["later"] = serde_json::json!(1);
    std::fs::write(&file, value.to_string()).unwrap();

    let h = work_harness();
    h.service
        .enable_claude_accounts_saved(accounts(), Arc::new(login.clone()), file.clone())
        .unwrap();
    let listed: ClaudeAccountsResponse = read(h.get("/v2/claude-accounts").await).await;
    assert_eq!(
        listed.selected,
        [ProjectClaudeAccount {
            project: ProjectId("p".into()),
            account: None,
            source: ClaudeAccountSource::Screen,
        }]
    );
    read::<SessionResponse>(h.post("/v2/sessions", &work_request("w1")).await).await;
    assert_eq!(last_start(&h).claude_account, None);
}

/// 企画のアカウントを変えると、開いている「使えない」判断待ちは次の見回りで閉じる。
#[tokio::test]
async fn changing_the_account_settles_the_open_ask() {
    let h = work_harness();
    let login = FakeLogin::new(LoginState::NoFolder);
    two(&h, &login);
    waiting_track(&h).await;
    h.service.start_ready_tracks().unwrap();
    let ask = account_asks(&h).await.pop().expect("判断待ち");
    read::<ClaudeAccountsResponse>(
        h.post("/v2/project-claude-account", &pick("p", None, true, "c1"))
            .await,
    )
    .await;
    let before = starts(&h).len();
    h.service.start_ready_tracks().unwrap();
    assert!(account_asks(&h).await.is_empty());
    assert_eq!(
        closed(&h, &ask.id).resolution,
        Some(AttentionResolution::Superseded)
    );
    assert_eq!(starts(&h).len(), before + 1, "既定のログインで始める");
    assert_eq!(last_start(&h).claude_account, None);
}

/// 順番だけを書き、どの企画のアカウントも決めない（#683）。
const ORDER: &str = r#"{"accounts": {"team": {"config_dir": "~/.claude-team"},
                                     "personal": {"config_dir": "~/.claude-personal"}},
                        "order": ["team", "default"]}"#;

fn team() -> Option<ClaudeAccount> {
    named("~/.claude-team", "team")
}

fn personal() -> Option<ClaudeAccount> {
    named("~/.claude-personal", "personal")
}

/// `secs` 秒後に戻る枠切れを残す。`None` は既定のログイン。
fn limit_for(h: &Harness, account: Option<&str>, kind: RateLimitKind, secs: i64) {
    let until = Timestamp::from_unix_secs(h.clock.now().unix_secs() + secs).unwrap();
    h.service.note_claude_account_limit(
        account,
        &HostId("server".into()),
        RateLimit {
            kind,
            until: Some(until),
            source: RateLimitSource::Event,
            overage: false,
        },
    );
}

/// 作業セッションを始め、渡したアカウントを返す。
async fn started_on(h: &Harness, k: &str) -> (SessionId, Option<ClaudeAccount>) {
    let started: SessionResponse = read(h.post("/v2/sessions", &work_request(k)).await).await;
    (started.session.id, last_start(h).claude_account)
}

/// セッションを終わらせる（同時に動かせる作業の数を空ける）。
async fn finish(h: &Harness, id: &SessionId) {
    let sessions = h.state().await.sessions;
    let mut session = sessions.into_iter().find(|s| &s.id == id).unwrap();
    session.state = SessionState::Done;
    h.emit(vec![DeckEvent::SessionUpdated(session)]);
}

/// 作業セッションを始めてすぐ終わらせ、渡したアカウントを返す。
async fn ran_on(h: &Harness, k: &str) -> Option<ClaudeAccount> {
    let (id, account) = started_on(h, k).await;
    finish(h, &id).await;
    account
}

/// 順番を書くと、アカウントを決めていない企画の作業を先頭から始める。枠が切れたら次で始め、戻る時刻を
/// 過ぎたら先頭に戻る。
#[tokio::test]
async fn the_order_starts_on_the_first_account_with_room() {
    let h = work_harness();
    let login = FakeLogin::new(LoginState::Ready);
    enable(&h, ORDER, &login);
    let (on_team, account) = started_on(&h, "w1").await;
    assert_eq!(account, team());
    assert_eq!(recorded(&h, &on_team).await.as_deref(), Some("team"));

    limit_for(&h, Some("team"), RateLimitKind::Session, 3_600);
    let (on_default, account) = started_on(&h, "w2").await;
    assert_eq!(account, None, "既定のログイン");
    let shown: SessionResponse = read(h.get(&format!("/v2/sessions/{on_default}")).await).await;
    assert!(shown.launches.last().unwrap().claude_default_login);
    assert!(account_asks(&h).await.is_empty(), "枠切れでは聞かない");

    // fork は順番ではなく、残った記録のアカウントで起こす（枠が切れていても、戻っていても）。
    h.service.pump_runtime();
    let forked = h.fork(&on_team, "f1").await;
    assert_eq!(last_start(&h).claude_account, team());
    finish(&h, &forked.session.id).await;
    h.advance(3_599);
    assert_eq!(ran_on(&h, "w3").await, None);
    h.advance(1);
    assert_eq!(ran_on(&h, "w4").await, team(), "先頭に戻る");
    h.service.pump_runtime();
    let forked = h.fork(&on_default, "f2").await;
    assert_eq!(last_start(&h).claude_account, None);
    finish(&h, &forked.session.id).await;

    // モデルごとの枠は、そのモデルで始める作業だけに効く。
    limit_for(&h, Some("team"), RateLimitKind::Opus, 3_600);
    let on = async |model: &str, k: &str| {
        let mut request = work_request(k);
        request.model = Some(model.into());
        let started: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
        finish(&h, &started.session.id).await;
        last_start(&h).claude_account
    };
    assert_eq!(on("opus", "w5").await, None);
    assert_eq!(on("sonnet", "w6").await, team());
}

/// 前の実行のセッションを起こし直すときも、順番ではなく、残った記録のアカウントで起こす。
#[tokio::test]
async fn the_order_does_not_move_resumed_sessions() {
    for (limited, account) in [(None, team()), (Some("team"), None)] {
        let h = work_harness();
        let login = FakeLogin::new(LoginState::Ready);
        enable(&h, ORDER, &login);
        limit_for(&h, limited, RateLimitKind::Session, 3_600);
        let (id, first) = started_on(&h, "w1").await;
        assert_eq!(first, account);
        // 起こし直すときは、新しく始めれば別のアカウントになる状態にする。
        h.advance(3_600);
        let other = if limited.is_none() {
            Some("team")
        } else {
            None
        };
        limit_for(&h, other, RateLimitKind::Session, 3_600);
        let work = tempfile::tempdir().unwrap();
        h.service.shutdown();
        let mut kept = session(&id.0, SessionState::Unknown);
        kept.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
        kept.role = Some(SessionRole::Work);
        kept.cwd = Some(work.path().display().to_string());
        h.emit(vec![DeckEvent::SessionUpdated(kept)]);
        let path = format!("/v2/sessions/{id}/messages");
        let _: SendOutcome = read(h.post(&path, &say("続きをお願い", "r1")).await).await;
        let spec = last_start(&h);
        assert_eq!(spec.start, StartFrom::Resume(id));
        assert_eq!(spec.claude_account, account);
    }
}

/// 別の端末で動く作業にも順番を使い、その端末に書いたフォルダを渡す。
#[tokio::test]
async fn the_order_uses_the_folder_of_the_device() {
    let h = harness_full(MemoryStore::default(), None, true, None, devices());
    h.service.poll_works().unwrap();
    let login = FakeLogin::new(LoginState::Ready);
    let text = ORDER.replace(
        r#""~/.claude-team""#,
        r#""~/.claude-team", "devices": {"macbook": "/Users/user/.claude-team"}"#,
    );
    enable(&h, &text, &login);
    let on = SetDeviceAvailableRequest { available: true };
    read::<Device>(h.post("/v2/devices/macbook/available", &on).await).await;
    let mac = Some(HostId("macbook".into()));
    let expected = named("/Users/user/.claude-team", "team");
    assert_eq!(ran_on(&h, "w1").await, expected);
    assert_eq!(last_start(&h).remote.map(|r| r.host), mac);
    limit_for(&h, Some("team"), RateLimitKind::Session, 3_600);
    assert_eq!(ran_on(&h, "w2").await, None);
    assert_eq!(last_start(&h).remote.map(|r| r.host), mac);
}

/// 画面で選んだものを読めなかった企画は、固定していたかもしれないので、選び直すまで順番を使わない。
#[tokio::test]
async fn projects_with_unreadable_choices_do_not_join_the_order() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("claude-account-choices.json");
    let deck = |text: &str| {
        std::fs::write(&file, text).unwrap();
        let h = work_harness();
        let accounts = ClaudeAccounts::read(ORDER, &["server", "macbook", "iphone"], &["p"]);
        let login = FakeLogin::new(LoginState::Ready);
        h.service
            .enable_claude_accounts_saved(accounts.unwrap(), Arc::new(login), file.clone())
            .unwrap();
        h
    };
    assert_eq!(ran_on(&deck("{not json"), "w1").await, None);
    let h = deck(r#"{"projects": {"p": {"later": 1}}}"#);
    assert_eq!(ran_on(&h, "w1").await, None);
    let file_choice = pick("p", None, false, "c1");
    read::<ClaudeAccountsResponse>(h.post("/v2/project-claude-account", &file_choice).await).await;
    assert_eq!(ran_on(&h, "w2").await, team());
    assert_eq!(ran_on(&deck("{}"), "w1").await, team());
}

/// 読めない項目は、ほかの企画を選び直しても消さない（起こし直したあと、固定していたかもしれない企画が順番に
/// 入らないように）。その企画を選び直したときだけ消える。
#[tokio::test]
async fn unreadable_choices_are_written_back_until_chosen_again() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("claude-account-choices.json");
    std::fs::write(
        &file,
        r#"{"projects": {"p": {"later": 1}, "gone": {"x": [2]}}}"#,
    )
    .unwrap();
    let saved = || -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap()
    };
    let deck = || {
        let h = work_harness();
        let accounts = ClaudeAccounts::read(ORDER, &["server", "macbook", "iphone"], &["p"]);
        let login = FakeLogin::new(LoginState::Ready);
        h.service
            .enable_claude_accounts_saved(accounts.unwrap(), Arc::new(login), file.clone())
            .unwrap();
        h
    };
    let h = deck();
    let choice = pick("p", Some("team"), false, "c1");
    read::<ClaudeAccountsResponse>(h.post("/v2/project-claude-account", &choice).await).await;
    assert_eq!(
        saved()["projects"],
        serde_json::json!({"p": "team", "gone": {"x": [2]}})
    );
    read::<ClaudeAccountsResponse>(
        deck()
            .post("/v2/project-claude-account", &pick("p", None, false, "c2"))
            .await,
    )
    .await;
    assert_eq!(saved()["projects"], serde_json::json!({"gone": {"x": [2]}}));
}

/// 順番のアカウントを使えない理由が、利用者が閉じた理由に戻ったら、途中の理由の判断待ちは残さない。
#[tokio::test]
async fn an_ask_for_a_past_reason_closes_even_if_the_reason_was_dismissed() {
    let h = work_harness();
    let login = FakeLogin::new(LoginState::NoFolder);
    enable(&h, ORDER, &login);
    assert_eq!(ran_on(&h, "w1").await, None);
    let first = account_asks(&h).await.pop().expect("判断待ち");
    assert!(
        first.ask.contains("またこのアカウントも順番に入ります"),
        "{}",
        first.ask
    );
    let dismiss = AttentionAnswer::Dismiss(DismissAnswer { reason: None });
    let _: AttentionItem = read(answer(&h, &first.id, dismiss, "d1").await).await;

    login.set(LoginState::NotLoggedIn);
    h.advance(61);
    assert_eq!(ran_on(&h, "w2").await, None);
    assert_eq!(account_asks(&h).await.len(), 1);

    login.set(LoginState::NoFolder);
    h.advance(61);
    h.service.start_ready_tracks().unwrap();
    assert!(account_asks(&h).await.is_empty(), "前の理由のまま残さない");
    assert_eq!(ran_on(&h, "w3").await, None);
    assert!(
        account_asks(&h).await.is_empty(),
        "閉じたものは出し直さない"
    );
}

/// 2台の端末で同じアカウントを使えないとき、始めるたびに判断待ちが入れ替わらない。
#[tokio::test]
async fn asks_do_not_alternate_between_devices() {
    let h = harness_full(MemoryStore::default(), None, true, None, devices());
    h.service.poll_works().unwrap();
    let login = FakeLogin::new(LoginState::NoFolder);
    let text = ORDER.replace(
        r#""~/.claude-team""#,
        r#""~/.claude-team", "devices": {"macbook": "/Users/user/.claude-team"}"#,
    );
    enable(&h, &text, &login);
    let mac = async |available: bool| {
        let on = SetDeviceAvailableRequest { available };
        read::<Device>(h.post("/v2/devices/macbook/available", &on).await).await;
    };
    mac(true).await;
    assert_eq!(ran_on(&h, "w1").await, None);
    assert!(last_start(&h).remote.is_some());
    let first = account_asks(&h).await.pop().expect("判断待ち");
    mac(false).await;
    h.advance(61);
    assert_eq!(ran_on(&h, "w2").await, None);
    assert!(last_start(&h).remote.is_none());
    let asks = account_asks(&h).await;
    assert_eq!(asks.len(), 1, "{asks:?}");
    assert_eq!(asks[0].id, first.id);
}

/// 順番で既定でないアカウントになったセッションの会話は、企画にアカウントを決めていなくても、窓口には
/// 出さない。既定のログインで動いた会話は今までどおり読める。
#[tokio::test]
async fn sessions_moved_by_the_order_are_withheld_from_the_gateway() {
    let h = work_harness();
    let dir = tempfile::tempdir().unwrap();
    let access = CloudAccess::open(dir.path().join("cloud.json"), dir.path().join("docs")).unwrap();
    h.service.enable_cloud(access).unwrap();
    let made: serde_json::Value = read(
        h.post("/v2/cloud/agents/muse/token", &serde_json::json!({}))
            .await,
    )
    .await;
    let token = made["token"].as_str().unwrap().to_owned();
    let login = FakeLogin::new(LoginState::Ready);
    enable(&h, ORDER, &login);
    let (on_team, account) = started_on(&h, "w1").await;
    assert_eq!(account, team());
    limit_for(&h, Some("team"), RateLimitKind::Session, 3_600);
    let (on_default, account) = started_on(&h, "w2").await;
    assert_eq!(account, None);

    let app = cloud_router(h.service.clone());
    let read_session = async |id: &SessionId| {
        let call = serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "read_session", "arguments": { "session": id.0 } },
        });
        let request = Request::post(CLOUD_MCP_PATH)
            .header(header::HOST, "deck-server.example.ts.net")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::from(call.to_string()))
            .unwrap();
        let reply: serde_json::Value = read(app.clone().oneshot(request).await.unwrap()).await;
        let result = reply["result"].clone();
        (result["isError"].as_bool().unwrap(), result.to_string())
    };
    let (refused, text) = read_session(&on_team).await;
    assert!(refused && text.contains("アカウント team"), "{text}");
    let (refused, text) = read_session(&on_default).await;
    assert!(!refused, "{text}");
}

/// 名前を残す前の版で起こしたセッションの会話は既定のフォルダにあるので、順番では起こさない。
#[tokio::test]
async fn the_order_does_not_move_sessions_without_a_record() {
    let h = work_harness();
    let login = FakeLogin::new(LoginState::Ready);
    enable(&h, ORDER, &login);
    let (id, account) = started_on(&h, "w1").await;
    assert_eq!(account, team());
    let old = copy_without_records(&h, &id, "old").await;
    h.service.pump_runtime();
    h.fork(&old, "f1").await;
    assert_eq!(last_start(&h).claude_account, None);
}

/// ファイルか画面でアカウントを決めた企画は、枠が切れていても固定のまま。会話用と統括の bot は、今まで
/// どおり既定のログインで動く。
#[tokio::test]
async fn fixed_projects_chats_and_bots_ignore_the_order() {
    let h = work_harness();
    let login = FakeLogin::new(LoginState::Ready);
    let fixed = ORDER.replace("\"order\"", "\"projects\": {\"p\": \"team\"}, \"order\"");
    enable(&h, &fixed, &login);
    limit_for(&h, Some("team"), RateLimitKind::Weekly, 86_400);
    assert_eq!(started_on(&h, "w1").await.1, team(), "ファイルで固定");
    let choose = async |account: Option<&str>, default_login: bool, k: &str| {
        let body = pick("p", account, default_login, k);
        read::<ClaudeAccountsResponse>(h.post("/v2/project-claude-account", &body).await).await
    };
    choose(Some("personal"), false, "c1").await;
    assert_eq!(started_on(&h, "w2").await.1, personal(), "画面で固定");
    choose(None, true, "c2").await;
    limit_for(&h, None, RateLimitKind::Weekly, 86_400);
    assert_eq!(started_on(&h, "w3").await.1, None, "既定のログインに固定");

    let h = work_harness();
    enable(&h, ORDER, &login);
    h.start(SessionRole::Chat, "chat").await;
    let spec = last_start(&h);
    assert_eq!((spec.role, spec.claude_account), (SessionRole::Chat, None));
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    h.say("/v2/coordinators/project-p/messages", "相談", "b1")
        .await;
    let spec = last_start(&h);
    assert_eq!(
        (spec.role, spec.claude_account),
        (SessionRole::Coordinator, None)
    );
}

/// 順番の途中のアカウントを使えなければ次で始め、判断待ちを1つ出す。直れば閉じて、先頭に戻る。企画の
/// アカウントを決めたときも閉じる。
#[tokio::test]
async fn an_unusable_account_in_the_order_is_skipped_with_one_ask() {
    let h = work_harness();
    let check = PerAccount::default();
    check.0.lock().unwrap().push("team".into());
    let accounts = ClaudeAccounts::read(ORDER, &["server", "macbook", "iphone"], &["p"]).unwrap();
    h.service
        .enable_claude_accounts(accounts, Arc::new(check.clone()))
        .unwrap();
    for k in ["w1", "w2"] {
        assert_eq!(ran_on(&h, k).await, None);
        h.advance(61);
        h.service.start_ready_tracks().unwrap();
    }
    let asks = account_asks(&h).await;
    let [ask] = asks.as_slice() else {
        panic!("1件だけ: {asks:?}");
    };
    assert!(ask.id.0.starts_with("claude-account:p:team:"));
    assert!(
        ask.ask.contains("順番の次のアカウントで始め"),
        "{}",
        ask.ask
    );
    assert!(
        ask.ask
            .contains("CLAUDE_CONFIG_DIR=~/.claude-team claude auth login"),
        "{}",
        ask.ask
    );
    assert!(!ask.ask.contains("回しません"), "{}", ask.ask);

    check.0.lock().unwrap().clear();
    h.advance(61);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(
        closed(&h, &ask.id).resolution,
        Some(AttentionResolution::Superseded)
    );
    assert!(account_asks(&h).await.is_empty());
    assert_eq!(ran_on(&h, "w3").await, team());

    // 同じアカウントに固定すると、固定のときの文に差し替わる（次へは進まない）。
    check.0.lock().unwrap().push("team".into());
    h.advance(601);
    assert_eq!(ran_on(&h, "w4").await, None);
    let in_order = account_asks(&h).await.pop().expect("判断待ち");
    let fixed = pick("p", Some("team"), false, "c1");
    read::<ClaudeAccountsResponse>(h.post("/v2/project-claude-account", &fixed).await).await;
    error(
        h.post("/v2/sessions", &work_request("w5")).await,
        ApiErrorKind::Conflict,
    )
    .await;
    let asks = account_asks(&h).await;
    assert_eq!(asks.len(), 1, "{asks:?}");
    assert_eq!(asks[0].replaces.as_ref(), Some(&in_order.id));
    assert!(asks[0].ask.contains("回しません"), "{}", asks[0].ask);

    // 固定を外せば、「始めずに止めている」という文は事実と違うので、次の見回りで閉じる。
    let back = pick("p", None, false, "c2");
    read::<ClaudeAccountsResponse>(h.post("/v2/project-claude-account", &back).await).await;
    h.service.start_ready_tracks().unwrap();
    assert!(account_asks(&h).await.is_empty());
    // 判断待ちの ID は開いた時刻まで含むので、w4 のときと時刻を変える。
    h.advance(1);
    assert_eq!(ran_on(&h, "w6").await, None);
    let asks = account_asks(&h).await;
    assert_eq!(asks.len(), 1, "{asks:?}");
    assert!(!asks[0].ask.contains("回しません"), "{}", asks[0].ask);

    // 別のアカウントに決めれば、当てはまらないので閉じる。
    let other = pick("p", Some("personal"), false, "c3");
    read::<ClaudeAccountsResponse>(h.post("/v2/project-claude-account", &other).await).await;
    h.service.start_ready_tracks().unwrap();
    assert!(account_asks(&h).await.is_empty());
}

/// 利用者が閉じた判断待ちは、順番のほかのアカウントのものが開いていても、直るまで出し直さない。
#[tokio::test]
async fn a_dismissed_ask_in_the_order_stays_closed() {
    let h = work_harness();
    let check = PerAccount::default();
    *check.0.lock().unwrap() = vec!["team".into(), "personal".into()];
    let text = ORDER.replace("[\"team\"", "[\"team\", \"personal\"");
    let accounts = ClaudeAccounts::read(&text, &["server", "macbook", "iphone"], &["p"]).unwrap();
    h.service
        .enable_claude_accounts(accounts, Arc::new(check.clone()))
        .unwrap();
    assert_eq!(ran_on(&h, "w1").await, None);
    let first = account_asks(&h).await.pop().expect("判断待ち");
    assert!(first.id.0.starts_with("claude-account:p:team:"));
    let dismiss = AttentionAnswer::Dismiss(DismissAnswer { reason: None });
    let _: AttentionItem = read(answer(&h, &first.id, dismiss, "d1").await).await;

    // 先頭の枠が切れている間は、次のアカウントのことを聞く。
    h.advance(61);
    limit_for(&h, Some("team"), RateLimitKind::Session, 3_600);
    assert_eq!(ran_on(&h, "w2").await, None);
    let second = account_asks(&h).await.pop().expect("判断待ち");
    assert!(second.id.0.starts_with("claude-account:p:personal:"));

    // 枠が戻っても、閉じたものと入れ替わらない。
    h.advance(3_600);
    assert_eq!(ran_on(&h, "w3").await, None);
    let asks = account_asks(&h).await;
    assert_eq!(asks.len(), 1, "{asks:?}");
    assert_eq!(asks[0].id, second.id);
}

/// 順番のどれも使えなければ始めず、Track は待つ。枠が戻った時刻のあとの見回りで始まる。
#[tokio::test]
async fn work_waits_when_no_account_in_the_order_is_usable() {
    let h = work_harness();
    let check = PerAccount::default();
    check.0.lock().unwrap().push("team".into());
    let accounts = ClaudeAccounts::read(ORDER, &["server", "macbook", "iphone"], &["p"]).unwrap();
    h.service
        .enable_claude_accounts(accounts, Arc::new(check.clone()))
        .unwrap();
    limit_for(&h, None, RateLimitKind::Session, 3_600);
    waiting_track(&h).await;
    let before = starts(&h).len();
    for _ in 0..3 {
        h.service.start_ready_tracks().unwrap();
        h.advance(30);
    }
    assert_eq!(starts(&h).len(), before, "始めない");
    assert_eq!(second_started(&h).await, None, "Track は待ったまま");
    assert_eq!(account_asks(&h).await.len(), 1);
    let refused = error(
        h.post("/v2/sessions", &work_request("w1")).await,
        ApiErrorKind::Conflict,
    )
    .await;
    for part in [
        "team：この端末にフォルダがない",
        "default：利用枠が切れている",
    ] {
        assert!(refused.message.contains(part), "{}", refused.message);
    }
    assert!(!refused.message.contains(".claude"), "{}", refused.message);

    h.advance(3_600);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h).len(), before + 1);
    assert_eq!(last_start(&h).claude_account, None);
    assert!(second_started(&h).await.unwrap().session.is_some());
}

/// 枠切れは選んだ対応のファイルの横に残り、作り直した Deck でも使う。順番にないアカウントの分も残す。
#[tokio::test]
async fn limits_are_kept_beside_the_choices() {
    let dir = tempfile::tempdir().unwrap();
    let choices = dir.path().join("claude-account-choices.json");
    let limits = dir.path().join("claude-account-limits.json");
    let login = FakeLogin::new(LoginState::Ready);
    let deck = |text: &str| {
        let h = work_harness();
        let accounts = ClaudeAccounts::read(text, &["server", "macbook", "iphone"], &["p"]);
        h.service
            .enable_claude_accounts_saved(
                accounts.unwrap(),
                Arc::new(login.clone()),
                choices.clone(),
            )
            .unwrap();
        h
    };
    // アカウントを1つも書いていない Deck でも、既定のログインの分を残す。
    limit_for(&deck("{}"), None, RateLimitKind::Weekly, 1_800);
    limit_for(&deck(TWO), Some("lab"), RateLimitKind::Session, 1_800);
    let h = deck(ORDER);
    limit_for(&h, Some("team"), RateLimitKind::Session, 3_600);
    let text = std::fs::read_to_string(&limits).unwrap();
    for name in ["default", "lab", "team"] {
        assert!(text.contains(&format!("\"{name}\"")), "{name}: {text}");
    }
    assert!(!text.contains(".claude"), "{text}");

    let h = deck(ORDER);
    h.advance(1_800);
    assert_eq!(ran_on(&h, "w1").await, None);
    h.advance(1_800);
    assert_eq!(ran_on(&h, "w2").await, team());
}

/// `session` から、`host` で届いた利用枠の知らせを Deck に渡す。
fn seen(h: &Harness, session: &SessionId, host: &HostId, model: &str, signal: LimitSignal) {
    let seen = LimitSeen {
        session: session.clone(),
        host: host.clone(),
        model: Some(model.into()),
        turn: None,
        signal,
    };
    h.runtime.0.lock().unwrap().fake.pending_limits.push(seen);
    h.service.pump_runtime();
}

/// 時刻の分からない枠切れ（`result` の文だけで届いたもの）。
fn text_only(kind: RateLimitKind) -> LimitSignal {
    LimitSignal::Hit(RateLimit {
        kind,
        until: None,
        source: RateLimitSource::ResultText,
        overage: false,
    })
}

/// 動いているセッションの枠切れは、そのセッションのアカウントの分として残り、次に始める作業から効く。枠が使えると
/// 分かれば、戻る時刻の前でも消える。
#[tokio::test]
async fn limits_seen_in_a_running_session_are_kept_for_its_account() {
    let h = work_harness();
    enable(&h, ORDER, &FakeLogin::new(LoginState::Ready));
    let here = HostId("server".into());
    let (on_team, account) = started_on(&h, "w1").await;
    assert_eq!(account, team());

    seen(
        &h,
        &on_team,
        &here,
        "opus",
        text_only(RateLimitKind::Session),
    );
    let (on_default, account) = started_on(&h, "w2").await;
    assert_eq!(account, None);
    // 戻る時刻が分からないので、30分後に試す。
    h.advance(1_799);
    assert_eq!(ran_on(&h, "w3").await, None);

    // 既定のログインで通っても、team の枠は戻らない。
    seen(&h, &on_default, &here, "opus", LimitSignal::Allowed);
    assert_eq!(ran_on(&h, "w4").await, None);
    seen(&h, &on_team, &here, "opus", LimitSignal::Allowed);
    assert_eq!(ran_on(&h, "w5").await, team());

    // 会話用と bot のセッションの枠切れは、既定のログインの分になる。
    limit_for(&h, Some("team"), RateLimitKind::Session, 3_600);
    let chat = h.start(SessionRole::Chat, "chat").await.session.id;
    // 別の端末の既定のログインは、別のアカウントかもしれない。
    let other = HostId("macbook".into());
    seen(&h, &chat, &other, "opus", text_only(RateLimitKind::Weekly));
    assert_eq!(ran_on(&h, "w6").await, None);
    seen(&h, &chat, &here, "opus", text_only(RateLimitKind::Weekly));
    let refused = error(
        h.post("/v2/sessions", &work_request("w7")).await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert!(
        refused.message.contains("default：利用枠が切れている"),
        "{}",
        refused.message
    );
}
