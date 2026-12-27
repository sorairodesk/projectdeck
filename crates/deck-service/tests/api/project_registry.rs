//! 画面から企画を足す・外す・手元の clone を用意する（#419）。

use std::fs;
use std::path::Path;

use axum::extract::ConnectInfo;
use deck_api::project_registry_paths::{CHECK, CLONE, PROJECT_REGISTRY, REMOVE};
use deck_service::{
    ApiToken, ClaudeAccounts, ClientAddr, CloneSettings, GhIdentities, ProjectRegistry as Registry,
    RepoRules, Shell, TailscaleIdentity, WorkHint, Workspaces,
};
use deck_sources::GitHubSource;
use serde_json::{Value, json};

use crate::common::*;

mod bases;
mod clones;
pub(crate) mod removal;

const HOST: &str = "deck-server";
const ALICE: &str = "alice@example.com";
const FILE: &str = "projects.json";

fn token() -> String {
    "0123456789abcdef".repeat(4)
}

fn id(text: &str) -> ProjectId {
    ProjectId(text.into())
}

fn repo(text: &str) -> RepoRef {
    let (owner, name) = text.split_once('/').unwrap();
    RepoRef {
        owner: owner.into(),
        name: name.into(),
    }
}

/// 足す前の確かめの問い合わせだけに入る欄。
const LOOKUP: &str = "viewerPermission";

type Change = Box<dyn Fn(&mut Value) + Send>;
type Hook = Box<dyn FnOnce() + Send>;

/// 偽の `gh`。どのリポジトリもあり、Issue が1つ（#1）開いている。
#[derive(Clone, Default)]
struct Gh(Arc<Mutex<GhState>>);

#[derive(Default)]
struct GhState {
    calls: Vec<String>,
    /// 見つからないリポジトリ。
    missing: bool,
    /// ログインが切れている。
    logged_out: bool,
    /// 確かめの応答の `repository` を変える。
    change: Option<Change>,
    /// 次の確かめに答える前に、1回だけ呼ぶ。
    before_answer: Option<Hook>,
    /// 次の Issue の一覧に答える前に、1回だけ呼ぶ。
    during_fetch: Option<Hook>,
}

impl Gh {
    fn change(&self, change: impl Fn(&mut Value) + Send + 'static) {
        self.0.lock().unwrap().change = Some(Box::new(change));
    }

    fn calls(&self) -> usize {
        self.0.lock().unwrap().calls.len()
    }

    fn looked_up(&self) -> bool {
        let state = self.0.lock().unwrap();
        state.calls.iter().any(|call| call.contains(LOOKUP))
    }
}

impl CommandRunner for Gh {
    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, SourceError> {
        assert_eq!(program, "gh");
        let line = args.join(" ");
        let field = |key: &str| args.iter().find_map(|arg| arg.strip_prefix(key));
        let lookup = line.contains(LOOKUP);
        let hook = {
            let mut state = self.0.lock().unwrap();
            match args[..2] {
                _ if lookup => state.before_answer.take(),
                ["api", "graphql"] if line.contains("list: issues(") => state.during_fetch.take(),
                _ => None,
            }
        };
        if let Some(hook) = hook {
            hook();
        }
        let mut state = self.0.lock().unwrap();
        state.calls.push(line.clone());
        let answer = |code: i32, value: Value| {
            Ok(CommandOutput {
                code: Some(code),
                stdout: value.to_string(),
                stderr: String::new(),
            })
        };
        if state.logged_out {
            return Ok(CommandOutput {
                code: Some(4),
                stdout: String::new(),
                stderr: "To get started with GitHub CLI, please run:  gh auth login".into(),
            });
        }
        let viewer = json!({"login": "Deck"});
        if lookup {
            if state.missing {
                let missing = json!({
                    "data": {"viewer": viewer, "repository": null},
                    "errors": [{"type": "NOT_FOUND", "message": "no"}],
                });
                return answer(1, missing);
            }
            let mut found = json!({
                "name": field("name=").unwrap(), "owner": {"login": field("owner=").unwrap()},
                "isPrivate": false, "isArchived": false, "isEmpty": false,
                "hasIssuesEnabled": true, "viewerPermission": "WRITE", "diskUsage": 2048,
                "defaultBranchRef": {"name": "main"},
                "refactors": {"nodes": []},
            });
            if let Some(base) = field("base=refs/heads/") {
                let known = ["main", "develop", "next"].contains(&base);
                found["base"] = if known {
                    json!({"name": base})
                } else {
                    Value::Null
                };
            }
            if let Some(change) = &state.change {
                change(&mut found);
            }
            return answer(0, json!({"data": {"viewer": viewer, "repository": found}}));
        }
        match args[..2] {
            ["api", "graphql"] if line.contains("rateLimit") => answer(
                0,
                json!({"data": {
                    "viewer": viewer,
                    "rateLimit": {"remaining": 5000, "resetAt": "2026-12-24T10:00:00Z"},
                }}),
            ),
            // 作業の取得の一覧。Issue は1件、PR はない。
            ["api", "graphql"] if line.contains("list: ") => {
                let issue = json!({
                    "number": 1, "title": "最初の Issue", "state": "OPEN",
                    "updatedAt": "2026-12-24T09:00:00Z", "labels": {"nodes": []},
                    "author": {"__typename": "User", "login": "Deck"},
                });
                let nodes = match line.contains("list: issues(") {
                    true => vec![issue],
                    false => vec![],
                };
                let list = json!({
                    "nodes": nodes,
                    "pageInfo": {"hasNextPage": false, "endCursor": null},
                });
                answer(0, json!({"data": {"repository": {"list": list}}}))
            }
            _ => answer(1, json!({})),
        }
    }
}

/// 企画 `p`（`o/r`）が設定のファイルにある Deck。
struct Deck {
    h: Harness,
    gh: Gh,
    dir: PathBuf,
    /// 起動のときの一覧を、`gh` で読む取得元。
    source: GitHubSource<Gh>,
}

struct Setup {
    config: Vec<(&'static str, &'static str)>,
    cloned: Vec<&'static str>,
    identities: GhIdentities,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            config: vec![("p", "o/r")],
            cloned: vec!["o/r"],
            identities: GhIdentities::default(),
        }
    }
}

/// `cloned` の clone が設定のファイルにあるもの。`company` の名前のフォルダは、bot に読ませない。
fn clone_settings(dir: &Path, cloned: &[&str]) -> CloneSettings {
    let place = |name: &&str| (name.to_string(), dir.join("configured").join(name));
    CloneSettings {
        repos: cloned.iter().map(place).collect(),
        worktree_root: dir.join("worktrees"),
        exclusions: Exclusions::for_home(dir).with_names(["company".to_string()]),
    }
}

fn configured(name: &str, target: &str) -> ProjectConfig {
    ProjectConfig {
        id: id(name),
        name: name.into(),
        column: Column::Todo,
        priority: None,
        tags: vec![],
        repos: vec![repo(target)],
        board: None,
    }
}

fn deck(dir: &Path) -> Deck {
    deck_with(dir, Setup::default())
}

/// `dir` のデータで起動する。もう一度呼ぶと、起動し直した形になる。
fn deck_with(dir: &Path, setup: Setup) -> Deck {
    let h = harness_in_data_dir(dir);
    h.service
        .enable_api_token(ApiToken::new(&token()).unwrap())
        .unwrap();
    let gh = Gh::default();
    let config = setup.config.iter();
    let config = config.map(|(name, target)| configured(name, target));
    let registry = Registry::open(
        dir,
        config.collect(),
        clone_settings(dir, &setup.cloned),
        RepoRules {
            runner: Arc::new(gh.clone()),
            accounts: GhAccounts::default(),
            identities: setup.identities,
            exclude_names: vec!["company".into()],
            exclude_dirs: vec!["/home/u/Private".into()],
        },
    );
    let source = GitHubSource::with_runner(registry.catalog(), gh.clone());
    h.service.enable_project_registry(registry).unwrap();
    let deck = Deck {
        h,
        gh,
        dir: dir.into(),
        source,
    };
    deck.fetch();
    deck
}

impl Deck {
    /// 共有の一覧の企画と作業を、`gh` で取って取り込む（定期の全件の取得）。
    fn fetch(&self) {
        self.load_source();
        self.h.service.poll_works().unwrap();
    }

    /// 次の取得で返すものを、今の共有の一覧から作る。
    fn load_source(&self) {
        let projects = self.source.fetch_projects().unwrap().items;
        let items = self.source.fetch_works().unwrap().items;
        let mut works = self.h.works.lock().unwrap();
        works.projects = projects;
        works.works = items;
    }

    async fn post(&self, path: &str, body: &Value) -> Response {
        self.send(Who::Screen, path, body).await
    }

    async fn send(&self, who: Who, path: &str, body: &Value) -> Response {
        let body = Body::from(body.to_string());
        self.h.raw(request(who, "POST", path, body)).await
    }

    async fn add(&self, name: &str, target: &str) -> Response {
        self.post(PROJECT_REGISTRY, &wanted(name, target)).await
    }

    async fn added(&self, name: &str, target: &str) -> ProjectRegistry {
        read(self.add(name, target).await).await
    }

    /// 呼ぶと企画を足す。`gh` の答えを待つ間に、ほかの要求が割り込んだ形にする。
    fn adds(&self, name: &str, target: &str) -> Hook {
        let service = self.h.service.clone();
        let request = serde_json::from_value(wanted(name, target)).unwrap();
        Box::new(move || {
            service.add_project(request).unwrap();
        })
    }

    async fn check(&self, target: &str) -> ProjectCheck {
        read(self.post(CHECK, &json!({"repo": target})).await).await
    }

    async fn list(&self) -> ProjectRegistry {
        let request = request(Who::Screen, "GET", PROJECT_REGISTRY, Body::empty());
        read(self.h.raw(request).await).await
    }

    async fn state(&self) -> StateSnapshot {
        let request = request(Who::Screen, "GET", "/v2/state", Body::empty());
        read(self.h.raw(request).await).await
    }

    async fn project(&self, name: &str) -> Option<ProjectSummary> {
        let state = self.state().await;
        state.projects.into_iter().find(|p| p.id == id(name))
    }

    /// 承認が要る（手動の）bot の書き込み。
    async fn manual_writes(&self, name: &str) -> Vec<DotWriteKind> {
        let state = self.state().await;
        let mut approvals = state.dot_approvals.into_iter();
        let own = approvals.find(|approval| approval.project == id(name));
        own.unwrap().manual
    }

    /// Issue のある作業を持つリポジトリ。
    async fn repos_with_works(&self) -> Vec<String> {
        let state = self.state().await;
        let works = state.works.iter().map(|w| &w.work.repo);
        works.map(|r| format!("{}/{}", r.owner, r.name)).collect()
    }

    fn file(&self) -> Option<Value> {
        let text = fs::read_to_string(self.dir.join(FILE)).ok()?;
        Some(serde_json::from_str(&text).unwrap())
    }

    /// 断られて、ファイルも DB も変わらないことを見る。断る文を返す。
    async fn refused(&self, body: &Value, kind: ApiErrorKind) -> String {
        let before = (self.file(), self.state().await.projects);
        let refusal = error(self.post(PROJECT_REGISTRY, body).await, kind).await;
        assert_eq!((self.file(), self.state().await.projects), before, "{body}");
        refusal.message
    }
}

fn wanted(name: &str, target: &str) -> Value {
    json!({"id": name, "name": name, "repo": target, "expected_login": "Deck"})
}

/// 要求の相手。
#[derive(Clone, Copy)]
enum Who {
    /// Cookie で入った画面。
    Screen,
    /// Tailscale の利用者で入った画面。
    TailscaleScreen,
    Bearer,
    /// 別の PC の、画面の印のない要求。
    TailscaleCurl,
    /// 画面の印のない Cookie。
    Cookie,
}

fn request(who: Who, method: &str, path: &str, body: Body) -> Request<Body> {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, HOST);
    if method == "POST" {
        request = request
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ORIGIN, format!("http://{HOST}"));
    }
    if matches!(who, Who::Screen | Who::TailscaleScreen | Who::Bearer) {
        request = request.header(SCREEN_HEADER, PROJECT_REGISTRY_SCREEN);
    }
    request = match who {
        Who::Screen | Who::Cookie => {
            request.header(header::COOKIE, format!("{TOKEN_COOKIE}={}", token()))
        }
        Who::Bearer => request.header(header::AUTHORIZATION, format!("Bearer {}", token())),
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

/// 起動したまま足すと、次の取得で Issue が出る。設定のファイルの企画と、始まっていた取得には混ざらない。
#[tokio::test]
async fn an_added_project_shows_its_issues_without_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let deck = deck(dir.path());
    let before = deck.project("p").await.unwrap();

    let list = deck.added("app", "https://github.com/me/App").await;
    let [project] = &list.projects[..] else {
        panic!("{list:?}");
    };
    assert_eq!(
        (&project.id, &project.repos[..]),
        (&id("app"), &[repo("me/App")][..])
    );
    assert!(!project.startable);
    assert_eq!(list.config_projects, [id("p")]);
    assert_eq!(list.read_only, None);

    // 企画と承認の既定（開始と送信は手動）は、取得を待たずに出る。
    assert!(deck.project("app").await.unwrap().active);
    let manual = deck.manual_writes("app").await;
    assert!(manual.contains(&DotWriteKind::StartSession));
    assert!(manual.contains(&DotWriteKind::SendMessage));
    assert_eq!(deck.repos_with_works().await, ["o/r"]);

    // 前の取得から間を置いて、変化がなくても取り直す。
    let fetches = || deck.h.work_fetches.load(Ordering::SeqCst);
    let fetched = fetches();
    deck.load_source();
    deck.h.service.poll_github_changes().unwrap();
    assert_eq!(fetches(), fetched, "間を置く");
    deck.h.advance(60);
    deck.h.service.poll_github_changes().unwrap();
    assert_eq!(fetches(), fetched + 1);
    assert_eq!(deck.repos_with_works().await, ["o/r", "me/App"]);
    assert_eq!(deck.project("p").await.unwrap(), before);
    deck.h.advance(60);
    deck.h.service.poll_github_changes().unwrap();
    assert_eq!(fetches(), fetched + 1, "取り直しは1回だけ");
}

/// 作業の取得が始まったあとに足した企画は、その回に混ざらず、次の回に出る。
#[tokio::test]
async fn a_project_added_during_a_fetch_waits_for_the_next_one() {
    let dir = tempfile::tempdir().unwrap();
    let deck = deck(dir.path());
    deck.gh.0.lock().unwrap().during_fetch = Some(deck.adds("app", "me/app"));
    deck.fetch();
    assert!(deck.project("app").await.is_some());
    assert_eq!(deck.repos_with_works().await, ["o/r"]);
    deck.fetch();
    assert_eq!(deck.repos_with_works().await, ["o/r", "me/app"]);
}

#[tokio::test]
async fn added_projects_survive_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let first = deck(dir.path());
    first.added("app", "me/app").await;
    let added = first.project("app").await;
    drop(first);
    let again = deck(dir.path());
    assert_eq!(again.list().await.projects.len(), 1);
    assert_eq!(again.project("app").await, added);
    assert_eq!(again.repos_with_works().await, ["o/r", "me/app"]);
}

/// ファイルを書いた直後に落ちた形から、企画と承認の既定がそろう。
#[tokio::test]
async fn a_project_only_in_the_file_is_completed_at_start() {
    let dir = tempfile::tempdir().unwrap();
    let from = tempfile::tempdir().unwrap();
    deck(from.path()).added("app", "me/app").await;
    fs::copy(from.path().join(FILE), dir.path().join(FILE)).unwrap();
    let deck = deck(dir.path());
    assert!(deck.project("app").await.is_some());
    let manual = deck.manual_writes("app").await;
    assert!(manual.contains(&DotWriteKind::StartSession));
    assert_eq!(deck.repos_with_works().await, ["o/r", "me/app"]);
}

/// 動いている間に、ファイルにだけ入った企画（DB への書き込みに失敗した形）は、同じ要求で続きが進む。
#[tokio::test]
async fn a_repeated_request_finishes_what_is_left() {
    let from = tempfile::tempdir().unwrap();
    deck(from.path()).added("app", "me/app").await;
    let dir = tempfile::tempdir().unwrap();
    let deck = deck(dir.path());
    fs::copy(from.path().join(FILE), dir.path().join(FILE)).unwrap();
    assert!(deck.project("app").await.is_none());
    let asked = deck.gh.calls();
    let list = deck.added("app", "me/app").await;
    assert_eq!(list.projects.len(), 1);
    assert_eq!(deck.gh.calls(), asked, "確かめ直さない");
    assert!(deck.project("app").await.is_some());
    deck.fetch();
    assert_eq!(deck.repos_with_works().await, ["o/r", "me/app"]);
}

#[tokio::test]
async fn the_same_request_adds_one_project_and_a_different_one_conflicts() {
    let dir = tempfile::tempdir().unwrap();
    let deck = deck(dir.path());
    let first = deck.added("app", "me/app").await;
    let check = deck.check("me/app").await;
    assert!(check.refusals[0].contains("企画「app」にある"), "{check:?}");
    assert_eq!(check.suggested, None);
    assert_eq!(
        deck.added("app", " https://github.com/ME/app.git ").await,
        first
    );

    let conflict = ApiErrorKind::Conflict;
    let other = deck.refused(&wanted("app", "me/other"), conflict).await;
    assert!(other.contains("違う企画が使っている"), "{other}");
    let mut renamed = wanted("app", "me/app");
    renamed["name"] = "別の名前".into();
    deck.refused(&renamed, conflict).await;
    let taken = deck.refused(&wanted("app2", "me/app"), conflict).await;
    assert!(taken.contains("企画「app」にある"), "{taken}");
}

/// 確かめている間にほかの要求が足しても、重なりを見落とさない。
#[tokio::test]
async fn only_one_of_two_requests_at_once_is_accepted() {
    let dir = tempfile::tempdir().unwrap();
    let deck = deck(dir.path());
    deck.gh.0.lock().unwrap().before_answer = Some(deck.adds("first", "me/app"));
    let refusal = error(deck.add("second", "me/app").await, ApiErrorKind::Conflict).await;
    assert!(
        refusal.message.contains("企画「first」にある"),
        "{refusal:?}"
    );
    assert_eq!(deck.list().await.projects.len(), 1);

    // 中身も同じなら、どちらも同じ企画を返す。
    deck.gh.0.lock().unwrap().before_answer = Some(deck.adds("tool", "me/tool"));
    assert_eq!(deck.added("tool", "me/tool").await.projects.len(), 2);
}

/// 断るものは、どれもファイルと DB を変えない。
#[tokio::test]
async fn refusals_leave_everything_as_it_was() {
    use ApiErrorKind::{Conflict, Invalid, Upstream};
    let dir = tempfile::tempdir().unwrap();
    let identities = GhIdentities::read(r#"{"org": "bot"}"#, &["org"]).unwrap();
    let deck = deck_with(
        dir.path(),
        Setup {
            identities,
            ..Setup::default()
        },
    );
    let app = || wanted("app", "me/app");
    let with = |key: &str, value: Value| {
        let mut body = app();
        body[key] = value;
        body
    };

    // 設定のファイルの企画と、形。
    let own_id = deck.refused(&wanted("P", "me/app"), Conflict).await;
    assert!(
        own_id.contains("設定のファイルの企画が使っている"),
        "{own_id}"
    );
    let own_repo = deck.refused(&wanted("app", "O/R"), Conflict).await;
    assert!(
        own_repo.contains("設定のファイルの企画「p」にある"),
        "{own_repo}"
    );
    for body in [
        wanted("App", "me/app"),
        wanted("a/b", "me/app"),
        with("name", " ".into()),
        with("repo", "app".into()),
        with("repo", "me/--app".into()),
        with("repo", "https://example.com/me/app".into()),
        with("base", "a b".into()),
        with("base", "no-such-branch".into()),
        // 知らない欄は、受け取って効かない間をつくらないように断る。
        with("branch", "develop".into()),
    ] {
        deck.refused(&body, Invalid).await;
    }
    let org = deck.refused(&wanted("app", "org/app"), Invalid).await;
    assert!(org.contains("bot と決めてある"), "{org}");
    let hidden = deck.refused(&wanted("app", "me/x-company"), Invalid).await;
    assert!(hidden.contains("exclude_names"), "{hidden}");
    deck.refused(&wanted("app", "private/app"), Invalid).await;
    let login = deck
        .refused(&with("expected_login", "Me".into()), Conflict)
        .await;
    assert!(login.contains("Me") && login.contains("Deck"), "{login}");

    // GitHub の様子。
    deck.gh
        .change(|found| found["hasIssuesEnabled"] = json!(false));
    deck.refused(&app(), Invalid).await;
    deck.gh.0.lock().unwrap().change = None;
    deck.gh.0.lock().unwrap().missing = true;
    let missing = deck.refused(&app(), Invalid).await;
    assert!(missing.contains("名義 Deck で読めない"), "{missing}");
    deck.gh.0.lock().unwrap().logged_out = true;
    deck.refused(&app(), Upstream).await;

    assert_eq!(deck.file(), None);
    let state = deck.state().await;
    assert_eq!(state.projects.len(), 1);
}

/// 設定のファイルから消した企画の Track は前の ID に残るので、その ID でだけ続けられる。
#[tokio::test]
async fn a_project_left_in_the_store_continues_under_its_own_id() {
    let dir = tempfile::tempdir().unwrap();
    let former = Setup {
        config: vec![("p", "o/r"), ("My_App", "Me/App")],
        ..Setup::default()
    };
    let before = deck_with(dir.path(), former);
    let body = json!({"active": false});
    let retire = request(
        Who::Screen,
        "POST",
        "/v2/projects/My_App/active",
        Body::from(body.to_string()),
    );
    let retired: ProjectSummary = read(before.h.raw(retire).await).await;
    assert!(!retired.active);
    let track = card_in(&before.state().await, "My_App");
    drop(before);

    let deck = deck(dir.path());
    let other_id = wanted("app", "me/app");
    let refusal = deck.refused(&other_id, ApiErrorKind::Conflict).await;
    assert!(refusal.contains("ID を「My_App」にすると続き"), "{refusal}");
    let check = deck.check("me/app").await;
    let suggested = check.suggested.unwrap();
    assert_eq!((suggested.id, suggested.resumes), (id("My_App"), true));
    assert_eq!(suggested.name, "My_App");
    assert_eq!(check.refusals, [""; 0]);

    // 前の書き方のリポジトリで足し、「使う」に戻す。
    let list = deck.added("My_App", "me/app").await;
    assert_eq!(list.projects[0].repos, [repo("Me/App")]);
    assert!(deck.project("My_App").await.unwrap().active);
    deck.fetch();
    assert_eq!(card_in(&deck.state().await, "My_App"), track);
}

fn card_in(state: &StateSnapshot, project: &str) -> TrackId {
    let mut cards = state.tracks.iter().map(|card| &card.track);
    let track = cards.find(|track| track.project == id(project)).unwrap();
    track.id.clone()
}

/// GitHub で名前が変わったリポジトリを、設定に書いてある前の名前で入れても、二重には足せない。
#[tokio::test]
async fn a_renamed_repository_is_not_added_twice() {
    let dir = tempfile::tempdir().unwrap();
    let former = Setup {
        config: vec![("p", "o/r"), ("former", "me/left")],
        ..Setup::default()
    };
    drop(deck_with(dir.path(), former));
    let deck = deck(dir.path());
    deck.added("app", "me/app").await;
    deck.gh.change(|found| {
        let old = found["name"].as_str().unwrap().to_string();
        found["name"] = format!("new-{old}").into();
    });
    for (old, holder) in [
        ("o/r", "「p」"),
        ("me/app", "「app」"),
        ("me/left", "「former」"),
    ] {
        let other = wanted("other", old);
        let refusal = deck.refused(&other, ApiErrorKind::Conflict).await;
        assert!(refusal.contains(holder), "{refusal}");
    }
    assert_eq!(deck.check("o/r").await.suggested, None);
    let check = deck.check("me/left").await;
    assert_eq!(check.suggested.unwrap().id, id("former"));
    // 続きは前の名前のまま。
    let list = deck.added("former", "me/left").await;
    assert_eq!(list.projects[1].repos, [repo("me/left")]);
}

/// 手でつないだだけの、ほかの企画の Track があっても足せる。
#[tokio::test]
async fn a_track_linked_by_hand_does_not_hold_the_repository() {
    let dir = tempfile::tempdir().unwrap();
    let deck = deck(dir.path());
    let track = card_in(&deck.state().await, "p");
    let issue = TrackItem::Issue(GitHubItem::new(repo("me/app"), IssueNumber(9)));
    let link = serde_json::to_value(link_request(issue, "link")).unwrap();
    let path = format!("/v2/tracks/{track}/links");
    let _: Value = read(deck.post(&path, &link).await).await;
    assert_eq!(deck.added("app", "me/app").await.projects.len(), 1);
}

/// 別々の企画を本当に並べて足しても、1つも消えない。
#[tokio::test]
async fn projects_added_in_parallel_are_all_kept() {
    let dir = tempfile::tempdir().unwrap();
    let deck = deck(dir.path());
    std::thread::scope(|scope| {
        for i in 0..24 {
            let add = deck.adds(&format!("app-{}", i % 12), &format!("me/app-{}", i % 12));
            scope.spawn(add);
        }
    });
    assert_eq!(deck.list().await.projects.len(), 12);
    deck.fetch();
    assert_eq!(deck.repos_with_works().await.len(), 13);
}

/// 確かめるだけでは、何も書かない。
#[tokio::test]
async fn a_check_shows_what_would_be_added_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let deck = deck(dir.path());
    deck.gh.change(|found| {
        found["name"] = "New.App".into();
        found["isPrivate"] = true.into();
        found["viewerPermission"] = "READ".into();
    });
    let check = deck.check("me/old-app").await;
    assert_eq!(check.login, "Deck");
    let found = check.found.unwrap();
    assert_eq!(found.repo, repo("me/New.App"));
    assert!(found.private);
    assert_eq!(found.default_branch.as_deref(), Some("main"));
    assert_eq!(found.size_kib, Some(2048));
    let suggested = check.suggested.unwrap();
    assert_eq!((suggested.id, suggested.resumes), (id("new-app"), false));
    assert_eq!(suggested.name, "New.App");
    assert_eq!(check.refusals, [""; 0]);
    assert!(check.warnings.iter().any(|w| w.contains("書き込めない")));
    assert!(
        check
            .warnings
            .iter()
            .any(|w| w.contains("既定のアカウント"))
    );

    let own = deck.check("o/r");
    deck.gh.0.lock().unwrap().change = None;
    let own = own.await;
    assert_eq!(own.suggested, None);
    assert!(own.refusals[0].contains("設定のファイルの企画「p」にある"));

    deck.gh.0.lock().unwrap().missing = true;
    let missing = deck.check("me/none").await;
    assert_eq!((missing.found, missing.suggested), (None, None));
    assert_eq!(missing.refusals.len(), 1);

    assert_eq!(deck.file(), None);
    assert_eq!(deck.state().await.projects.len(), 1);
}

/// 企画の Claude が別のアカウントで動くなら、既定のアカウントの注意は出さない。
#[tokio::test]
async fn the_default_account_warning_follows_the_choice_of_the_project() {
    let dir = tempfile::tempdir().unwrap();
    let deck = deck(dir.path());
    let text =
        r#"{"accounts": {"lab": {"config_dir": "~/.claude-lab"}}, "projects": {"app": "lab"}}"#;
    let accounts = ClaudeAccounts::read(text, &["server"], &["app"]).unwrap();
    let login = Arc::new(deck_agent::ProcessLoginCheck::default());
    let service = &deck.h.service;
    service.enable_claude_accounts(accounts, login).unwrap();
    deck.gh.change(|found| found["isPrivate"] = true.into());
    for (target, warned) in [("me/app", false), ("me/other", true)] {
        let warnings = deck.check(target).await.warnings;
        let has = warnings.iter().any(|w| w.contains("既定のアカウント"));
        assert_eq!(has, warned, "{target}");
    }
}

#[tokio::test]
async fn only_a_person_at_the_screen_can_change_the_list() {
    let dir = tempfile::tempdir().unwrap();
    let deck = deck(dir.path());
    let identity = TailscaleIdentity::new(&[ALICE.into()], false);
    deck.h.service.enable_tailscale_identity(identity).unwrap();
    let asked = deck.gh.calls();
    let body = wanted("app", "me/app");
    for who in [Who::Bearer, Who::TailscaleCurl, Who::Cookie] {
        for path in [PROJECT_REGISTRY, CHECK, CLONE, REMOVE] {
            error(deck.send(who, path, &body).await, ApiErrorKind::Forbidden).await;
        }
        let list: ProjectRegistry = read(
            deck.h
                .raw(request(who, "GET", PROJECT_REGISTRY, Body::empty()))
                .await,
        )
        .await;
        assert!(list.read_only.is_some());
    }
    // `Origin` のない要求と、別のオリジンのページからの要求。
    for origin in [None, Some("http://evil.example"), Some("null")] {
        let body = Body::from(body.to_string());
        let mut request = request(Who::Screen, "POST", PROJECT_REGISTRY, body);
        request.headers_mut().remove(header::ORIGIN);
        if let Some(origin) = origin {
            let origin = origin.parse().unwrap();
            request.headers_mut().insert(header::ORIGIN, origin);
        }
        error(deck.h.raw(request).await, ApiErrorKind::Forbidden).await;
    }
    assert_eq!(deck.gh.calls(), asked);
    assert_eq!(deck.file(), None);
    let added = deck.send(Who::TailscaleScreen, PROJECT_REGISTRY, &body);
    assert_eq!(read::<ProjectRegistry>(added.await).await.projects.len(), 1);
}

/// トークンのない Deck では、だれでも届くので断る。
#[tokio::test]
async fn a_deck_without_a_token_refuses() {
    let h = harness();
    let body = Body::from(wanted("app", "me/app").to_string());
    let mut request = request(Who::Screen, "POST", PROJECT_REGISTRY, body);
    request.headers_mut().remove(header::COOKIE);
    let refusal = error(h.raw(request).await, ApiErrorKind::Forbidden).await;
    assert!(refusal.message.contains("api_token_file"), "{refusal:?}");
}

/// 看板だけの企画の Todo では、「承認なしで始める」にしていても bot は起きない。設定のファイルの企画は、
/// clone がなくても今までどおり起きる。
#[tokio::test]
async fn todo_of_a_board_only_project_does_not_wake_the_bot() {
    for (cloned, project, woken) in [
        (vec!["o/r"], "app", 0),
        (vec!["o/r", "ME/app"], "app", 1),
        (vec![], "p", 1),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let has_clone = cloned.contains(&"ME/app");
        let deck = deck_with(
            dir.path(),
            Setup {
                cloned,
                ..Setup::default()
            },
        );
        let list = deck.added("app", "me/app").await;
        assert_eq!(list.projects[0].startable, has_clone);
        deck.fetch();
        let auto = json!({
            "project": project, "kind": "start_session", "mode": "auto", "idempotency_key": "auto",
        });
        let bot = json!({"project": project});
        let track = card_in(&deck.state().await, project);
        let todo = json!({"column": "todo", "idempotency_key": "todo"});
        for (path, body) in [
            ("/v2/coordinators".to_string(), &bot),
            ("/v2/dot-approvals".into(), &auto),
            (format!("/v2/tracks/{track}"), &todo),
        ] {
            let _: Value = read(deck.post(&path, body).await).await;
        }
        deck.h.service.notify_todo_tracks().unwrap();
        deck.h.service.tick_coordinators();
        assert_eq!(deck.h.launched().len(), woken, "{project}");
    }
}

/// 手元の clone がない企画の作業は、わけの分かる文で断られる。
#[test]
fn work_without_a_clone_is_refused_with_the_reason() {
    let dir = tempfile::tempdir().unwrap();
    let workspaces = Workspaces {
        worktree_root: dir.path().join("work"),
        repos: [("o/r".to_string(), dir.path().join("r"))].into(),
        chat_root: dir.path().join("chat"),
        shell: Shell::Local,
        gh_accounts: GhAccounts::default(),
        bases: Default::default(),
    };
    let target = BindingTarget::Work(WorkRef {
        project: id("app"),
        repo: repo("me/app"),
        issue: IssueNumber(1),
    });
    let hint = WorkHint {
        title: None,
        pr: None,
        guarded: &[],
    };
    let refusal = workspaces.resolve(SessionRole::Work, &target, hint);
    assert_eq!(refusal.unwrap_err(), "me/app の手元の clone が設定にない");
}

/// 壊れたファイルでも設定のファイルの企画で動き、上書きしない。直せば、起動し直さずに足せる。
#[tokio::test]
async fn a_broken_file_is_kept_and_blocks_adding() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FILE);
    fs::write(&path, "{\"projects\": [").unwrap();
    let deck = deck(dir.path());
    assert_eq!(deck.repos_with_works().await, ["o/r"]);
    let list = deck.list().await;
    assert!(list.unreadable.is_some());
    assert_eq!((list.projects.len(), list.config_projects.len()), (0, 1));
    for (path, body) in [
        (PROJECT_REGISTRY, wanted("app", "me/app")),
        (CHECK, json!({"repo": "me/app"})),
    ] {
        let refusal = error(deck.post(path, &body).await, ApiErrorKind::Conflict).await;
        assert!(refusal.message.contains(FILE), "{refusal:?}");
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), "{\"projects\": [");

    fs::write(&path, "{\"projects\": []}").unwrap();
    assert_eq!(deck.added("app", "me/app").await.projects.len(), 1);
}

/// 知らない欄と読めない件は、足したあとも残る。使わない件は、わけを添えて一覧に出す。
#[tokio::test]
async fn unknown_parts_of_the_file_stay_after_adding() {
    let dir = tempfile::tempdir().unwrap();
    let saved = json!({
        "version": 2,
        "projects": [
            {"id": "strange", "shape": "new"},
            {"id": "old", "name": "Old", "added_at": "2026-12-22T07:00:00Z", "clone": true,
             "repos": [{"owner": "me", "name": "old", "note": 1}]},
            {"id": "mine", "name": "Mine", "added_at": "2026-12-22T07:00:00Z",
             "repos": [{"owner": "O", "name": "R"}]},
        ],
    });
    fs::write(dir.path().join(FILE), saved.to_string()).unwrap();
    let deck = deck(dir.path());
    let list = deck.added("app", "me/app").await;
    let ids: Vec<_> = list.projects.iter().map(|p| p.id.0.as_str()).collect();
    assert_eq!(ids, ["old", "app"]);
    // 設定のファイルの企画が、同じリポジトリを持つ件に勝つ。
    let unused: Vec<_> = list
        .unused
        .iter()
        .map(|item| (item.id.as_str(), item.config_wins))
        .collect();
    assert_eq!(unused, [("strange", false), ("mine", true)]);
    deck.fetch();
    assert_eq!(deck.repos_with_works().await, ["o/r", "me/old", "me/app"]);
    assert!(deck.project("mine").await.is_none());

    let after = deck.file().unwrap();
    assert_eq!(after["version"], 2);
    assert_eq!(after["projects"][0], saved["projects"][0]);
    assert_eq!(after["projects"][1]["clone"], true);
    assert_eq!(after["projects"][1]["repos"][0]["note"], 1);
    assert_eq!(after["projects"].as_array().unwrap().len(), 4);
}

/// 画面から足した企画がなければ、`gh` を余分に呼ばず、ファイルも作らない。
#[tokio::test]
async fn a_deck_with_only_config_projects_is_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let deck = deck(dir.path());
    deck.list().await;
    assert!(!deck.gh.looked_up());
    assert_eq!(deck.file(), None);
    assert_eq!(deck.repos_with_works().await, ["o/r"]);
}
