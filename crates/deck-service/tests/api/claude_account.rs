//! 企画ごとの Claude のアカウント（#646、docs/claude-accounts.md）。偽の claude（ログインの確かめ）で
//! 起動の設定と判断待ちを確かめる。

use std::sync::{Arc, Mutex};

use crate::common::*;
use deck_agent::{ClaudeAccount, LoginCheck, LoginState};
use deck_service::ClaudeAccounts;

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
    let h = harness_built(MemoryStore::default(), None, true, None);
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
