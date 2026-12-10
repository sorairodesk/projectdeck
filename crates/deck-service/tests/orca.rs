//! Orca の窓（`/v2/orca/*`）の HTTP 越しの確認。Orca の CLI は偽物にする。値はすべて架空。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use deck_agent::fake::FakeAgentRuntime;
use deck_api::*;
use deck_service::{
    DefaultModels, Deps, DotSettings, FixedClock, OrcaService, Service, router, router_with_orca,
};
use deck_sources::fake::{FakeAgentSource, FakeWorkSource};
use deck_sources::{
    CommandOutput, CommandRunner, GitHubIssueWriter, OrcaCli, OrcaPolicy, SourceError,
    TranscriptReader,
};
use deck_store::IdeaStore;
use deck_store::fake::MemoryStore;
use http_body_util::BodyExt;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tower::ServiceExt;

const CHAT: &str = "00000000-0000-4000-8000-000000000001";
const BUSINESS: &str = "00000000-0000-4000-8000-000000000002";
const T0: i64 = 1_796_117_400;

#[derive(Default)]
struct Orca {
    /// 受けたコマンド（引数をつないだもの）。
    calls: Mutex<Vec<String>>,
    broken: Mutex<bool>,
}

fn long(label: &str) -> String {
    format!("{label}{}", "あ".repeat(3_000))
}

impl Orca {
    fn result(command: &str) -> Value {
        let worktree = |id: &str, path: &str, bot: Option<&str>| {
            json!({ "worktreeId": id, "workspaceKind": "folder-workspace", "repoId": id,
                    "hostId": "local", "path": path, "bot": bot, "botHome": bot.is_some(),
                    "agents": [] })
        };
        match command {
            "agent list" => json!({ "agents": [
                { "orcaSessionId": CHAT, "kind": "chat", "state": "waiting", "worktreeId": "folder:dot",
                  "hostId": "local", "title": "架空", "lastAssistantMessage": long("直近"),
                  "updatedAt": T0 * 1000 },
                { "orcaSessionId": BUSINESS, "kind": "chat", "state": "working",
                  "worktreeId": "folder:business", "hostId": "local", "title": "業務の題" },
            ]}),
            "worktree ps --limit 1000" => json!({ "worktrees": [
                worktree("folder:dot", "/home/u/.orca/bots/dot", Some("dot")),
                worktree("folder:business", "/home/u/company/robot", None),
            ]}),
            "bot list" => json!({ "bots": [{ "name": "dot", "paused": false }] }),
            "bot chats --bot dot --all" => {
                json!({ "chats": [{ "id": CHAT, "title": "架空", "home": true }] })
            }
            "agent read 00000000-0000-4000-8000-000000000001 --limit 100" => json!({
                "limited": false,
                "entries": [
                    { "kind": "message", "role": "assistant", "text": long("返事") },
                    { "kind": "tool", "name": "Bash", "state": "completed", "input": "秘密の入力" },
                ],
            }),
            "bot item list --bot dot --status needs_you --limit 100" => json!({ "items": [{
                "number": 3, "title": "架空の項目", "status": "needs_you",
                "chat": { "id": CHAT },
                "question": { "text": "背景の全文", "gist": "要点", "decisions": [] },
            }]}),
            other => panic!("呼んではいけないコマンド: {other}"),
        }
    }
}

impl CommandRunner for Orca {
    fn run(&self, _: &str, args: &[&str]) -> Result<CommandOutput, SourceError> {
        let line = args.join(" ");
        let command = line.strip_suffix(" --environment local --json").unwrap();
        self.calls.lock().unwrap().push(command.to_string());
        if *self.broken.lock().unwrap() {
            return Err(SourceError::Unavailable("orca を起動できない".into()));
        }
        Ok(CommandOutput {
            code: Some(0),
            stdout: json!({ "ok": true, "result": Self::result(command) }).to_string(),
            stderr: String::new(),
        })
    }
}

fn service() -> Arc<Service> {
    let at = Timestamp::from_unix_secs(T0).unwrap();
    Arc::new(
        Service::new(Deps {
            store: Box::new(MemoryStore::default()),
            runtime: Box::new(FakeAgentRuntime::default()),
            work_source: Arc::new(FakeWorkSource::default()),
            agent_source: Arc::new(FakeAgentSource::default()),
            // 本物の会話の記録は読まない（記録のないフォルダを指す）。
            transcripts: Arc::new(TranscriptReader::for_home("/nonexistent")),
            clock: Arc::new(FixedClock(at)),
            workspaces: Arc::new(|_, _, _| Ok(PathBuf::from("/tmp/ws"))),
            models: DefaultModels::default(),
            host_names: Vec::new(),
            dots: DotSettings {
                dir: std::env::temp_dir().join(format!("deck-orca-dots-{}", std::process::id())),
                ..Default::default()
            },
            // Idea は使わない。
            ideas: IdeaStore::new("/nonexistent"),
            issues: GitHubIssueWriter::new(Vec::new()),
            drafter: Arc::new(deck_agent::fake::FakeIdeaDrafter::default()),
            // 投稿しないので、置き場所は使わない。
            reports_dir: "/nonexistent/reports".into(),
            reports_limit_bytes: 1 << 30,
            media_runner: Arc::new(deck_sources::SystemRunner::default()),
            // Orca の窓は企画のアイコンを使わない。
            icons: deck_store::IconStore::new(PathBuf::from("/nonexistent/icons")),
            boards: Default::default(),
            board_writer: Arc::new(deck_sources::fake::FakeBoard::default()),
            board_reader: Arc::new(deck_sources::fake::FakeBoard::default()),
            github_projects_write: false,
            vault_exclude_names: Vec::new(),
            devices: deck_service::Devices::none(),
            gh_accounts: Default::default(),
        })
        .unwrap(),
    )
}

fn app(runner: Arc<Orca>, cache_for: Duration) -> Router {
    orca_app_with(&runner, |orca| orca.with_cache_for(cache_for))
}

fn orca_app_with(runner: &Arc<Orca>, configure: impl FnOnce(OrcaService) -> OrcaService) -> Router {
    let runner = runner.clone();
    // 除く名前（company）は設定から渡す。
    let policy = OrcaPolicy::new(Path::new("/home/u"), Vec::new(), Vec::new())
        .with_excluded_names(["company".to_string()]);
    let cli = OrcaCli::new("/opt/orca-ide", runner, policy);
    let clock = Arc::new(FixedClock(Timestamp::from_unix_secs(T0).unwrap()));
    let orca = configure(OrcaService::new(cli, clock));
    router_with_orca(service(), None, Some(Arc::new(orca)))
}

fn orca_app(runner: &Arc<Orca>) -> Router {
    app(runner.clone(), Duration::from_secs(60))
}

async fn send(app: &Router, request: Request<Body>) -> Response {
    app.clone().oneshot(request).await.unwrap()
}

async fn get(app: &Router, path: &str) -> Response {
    send(app, Request::get(path).body(Body::empty()).unwrap()).await
}

async fn body<T: DeserializeOwned>(response: Response) -> T {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn overview_and_conversation_do_not_show_business_workspaces() {
    let runner = Arc::new(Orca::default());
    let app = orca_app(&runner);

    let response = get(&app, "/v2/orca/overview").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let overview: OrcaOverview = body(response).await;
    assert_eq!(overview.agents.len(), 1);
    assert_eq!(overview.agents[0].state, OrcaAgentState::Waiting);
    assert_eq!(
        overview.agents[0]
            .last_message_preview
            .as_ref()
            .map(|text| text.chars().count()),
        Some(120)
    );
    let text = serde_json::to_string(&overview).unwrap();
    assert!(!text.contains("company") && !text.contains("業務"));
    // workspace の場所は、ホームフォルダの絶対パス（利用者の名前を含む）を出さない（#19）。
    assert_eq!(overview.agents[0].workspace.path, "~/.orca/bots/dot");
    assert!(!text.contains("/home/u"), "{text}");

    let hidden = get(&app, &format!("/v2/orca/agents/{BUSINESS}/conversation")).await;
    assert_eq!(hidden.status(), StatusCode::NOT_FOUND);
    for bad in ["-h", "--from", "x"] {
        let response = get(&app, &format!("/v2/orca/agents/{bad}/conversation")).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{bad}");
    }
    assert!(
        !runner
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call.starts_with("agent read"))
    );
}

#[tokio::test]
async fn detail_changes_length_and_tool_input_is_never_returned() {
    let runner = Arc::new(Orca::default());
    let app = orca_app(&runner);
    let path = format!("/v2/orca/agents/{CHAT}/conversation");

    let summary: OrcaConversation = body(get(&app, &path).await).await;
    let OrcaEntry::Message(message) = &summary.entries[0] else {
        panic!("発言");
    };
    assert_eq!(
        (message.text.chars().count(), message.shortened),
        (2_000, true)
    );

    let response = get(&app, &format!("{path}?detail=full")).await;
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert!(!String::from_utf8_lossy(&bytes).contains("秘密の入力"));
    let full: OrcaConversation = serde_json::from_slice(&bytes).unwrap();
    let OrcaEntry::Message(message) = &full.entries[0] else {
        panic!("発言");
    };
    assert!(message.text.chars().count() > 3_000 && !message.shortened);

    let questions: OrcaQuestionList = body(get(&app, "/v2/orca/questions").await).await;
    assert_eq!(questions.questions[0].context.as_deref(), Some("要点"));
    let questions: OrcaQuestionList = body(get(&app, "/v2/orca/questions?detail=full").await).await;
    assert_eq!(
        questions.questions[0].context.as_deref(),
        Some("背景の全文")
    );
}

#[tokio::test]
async fn etag_returns_304_and_the_list_is_cached() {
    let runner = Arc::new(Orca::default());
    let app = orca_app(&runner);
    let first = get(&app, "/v2/orca/overview").await;
    let etag = first.headers()[header::ETAG].clone();
    let calls = runner.calls.lock().unwrap().len();

    let request = Request::get("/v2/orca/overview")
        .header(header::IF_NONE_MATCH, &etag)
        .body(Body::empty())
        .unwrap();
    let again = send(&app, request).await;
    assert_eq!(again.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(again.headers()[header::ETAG], etag);
    assert_eq!(
        runner.calls.lock().unwrap().len(),
        calls,
        "持っている間は呼ばない"
    );

    let full = get(&app, "/v2/orca/overview?detail=full").await;
    assert_ne!(full.headers()[header::ETAG], etag);
}

#[tokio::test]
async fn failure_is_upstream_and_the_old_list_is_not_served() {
    let runner = Arc::new(Orca::default());
    let app = app(runner.clone(), Duration::ZERO);
    assert_eq!(
        get(&app, "/v2/orca/overview").await.status(),
        StatusCode::OK
    );
    *runner.broken.lock().unwrap() = true;
    let response = get(&app, "/v2/orca/overview").await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let error: ApiError = body(response).await;
    assert_eq!(error.kind, ApiErrorKind::Upstream);
}

/// 持っている一覧が古くても、取り直しを待たずに返し、裏で取り直す。
///
/// 裏の取り直しは要求のたびに始まりうる（一覧が古いため）。そのため、CLI を壊す前と後に、裏の取り直しが
/// 終わるのを待って、結果が取り直しの時機に左右されないようにする。
#[tokio::test]
async fn a_held_list_is_served_while_it_is_fetched_again() {
    let runner = Arc::new(Orca::default());
    // 除く名前（company）は設定から渡す。
    let policy = OrcaPolicy::new(Path::new("/home/u"), Vec::new(), Vec::new())
        .with_excluded_names(["company".to_string()]);
    let cli = OrcaCli::new("/opt/orca-ide", runner.clone(), policy);
    let clock = Arc::new(FixedClock(Timestamp::from_unix_secs(T0).unwrap()));
    let orca = Arc::new(
        OrcaService::new(cli, clock)
            .with_cache_for(Duration::ZERO)
            .with_stale_for(Duration::from_secs(300)),
    );
    let app = router_with_orca(service(), None, Some(orca.clone()));
    for path in ["/v2/orca/overview", "/v2/orca/questions"] {
        assert_eq!(get(&app, path).await.status(), StatusCode::OK, "{path}");
    }
    // 2つ目の要求が、一覧が古いので裏の取り直しを始めている。壊す前に終わらせる。
    orca.wait_for_refreshes();
    let calls = runner.calls.lock().unwrap().len();
    *runner.broken.lock().unwrap() = true;
    // CLI が失敗していても、持っている値を返す。
    assert_eq!(
        get(&app, "/v2/orca/overview").await.status(),
        StatusCode::OK
    );
    // この要求が始めた裏の取り直しは CLI を呼んで失敗し、持っている値を捨てる。
    orca.wait_for_refreshes();
    assert!(runner.calls.lock().unwrap().len() > calls);
    // 次の要求は取り直して、失敗を返す。
    assert_eq!(
        get(&app, "/v2/orca/overview").await.status(),
        StatusCode::BAD_GATEWAY
    );
}

#[tokio::test]
async fn window_is_off_by_default_and_has_no_write_routes() {
    let off = router(service());
    for route in OrcaRoute::ALL {
        let path = route.path().replace("{agent}", CHAT);
        let response = get(&off, &path).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        let error: ApiError = body(response).await;
        assert_eq!(error.kind, ApiErrorKind::NotFound);
    }

    let runner = Arc::new(Orca::default());
    let on = orca_app(&runner);
    let capabilities: OrcaCapabilities = body(get(&on, "/v2/orca/capabilities").await).await;
    assert!(!capabilities.can_send && !capabilities.can_answer);
    for route in OrcaRoute::ALL {
        let path = route.path().replace("{agent}", CHAT);
        let request = Request::post(&path).body(Body::from("{}")).unwrap();
        assert!(!send(&on, request).await.status().is_success(), "{path}");
    }
    assert!(runner.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn rejects_other_hosts() {
    let runner = Arc::new(Orca::default());
    let app = orca_app(&runner);
    let request = Request::get("/v2/orca/overview")
        .header(header::HOST, "attacker.example")
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, request).await.status(), StatusCode::FORBIDDEN);
    assert!(runner.calls.lock().unwrap().is_empty());
}
