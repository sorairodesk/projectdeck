//! main へ入れる前の材料（#252）：頼まれたときだけ集めて判断待ちを1つ開き、「作る」と答えたときだけ、集めた
//! コミットから Draft の PR を1つ作る。GitHub とスクリプトは偽物で、merge はどこにもない。

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::mpsc;

use crate::bot_control::pause_to_paused;
use crate::common::*;
use crate::external_prs::queue_repo;
use crate::gateway::{agent_token, enable_cloud, gateway_tool};
use deck_agent::fake::FakePrReviewer;
use deck_service::{MergeQueue, QueueRepo, ReleaseDesk, SystemDeployer};
use deck_sources::fake::{FakeMergeQueueGitHub, FakeRelease};
use deck_sources::{ReleaseDraft, ReleaseGitHub, ReleaseMaterial, ReleasePr, SourceError};
use deck_store::{SqliteStore, StoreLocation};

const SECRET_TITLE: &str = "PR の題";
const HEAD: &str = "head5678abcd";

fn material() -> ReleaseMaterial {
    ReleaseMaterial {
        base_sha: "base1234".into(),
        head_sha: HEAD.into(),
        commits: 4,
        prs: 3,
        to_check: 2,
        unsure: 1,
        unread: 0,
        checks: Some(BTreeMap::from([
            ("format".into(), "success".into()),
            ("test".into(), "failure".into()),
        ])),
        markdown: format!("# 材料\n\n- #1 {SECRET_TITLE}\u{202e}\n"),
        // 見えない文字も、受け取ったまま使う（あとで除くと、人を呼ぶ書き方に戻りうる）。
        pr_body: format!("- #1 {SECRET_TITLE} @\u{200b}someone\n"),
    }
}

/// 企画 `p` の `o/r` で、develop を main へ入れられる Deck。
fn deck() -> (Harness, FakeRelease) {
    let github = FakeRelease::default();
    {
        let mut state = github.state();
        state.material = Some(material());
        state.heads.insert("main".into(), "base1234".into());
    }
    let h = with_repos(vec![queue_repo("o", "develop")], Arc::new(github.clone()));
    (h, github)
}

fn with_repos(repos: Vec<QueueRepo>, github: Arc<dyn ReleaseGitHub>) -> Harness {
    let h = harness();
    enable(&h, repos, github, h.home.path());
    h
}

/// 材料を `data_dir` に残す Deck にする。
fn enable(h: &Harness, repos: Vec<QueueRepo>, github: Arc<dyn ReleaseGitHub>, data_dir: &Path) {
    let queue = MergeQueue::new(
        repos,
        Arc::new(FakeMergeQueueGitHub::default()),
        Arc::new(SystemDeployer),
        Arc::new(FakePrReviewer::default()),
    );
    h.service.enable_merge_queue(queue).unwrap();
    let desk = ReleaseDesk::open(github, data_dir);
    h.service.enable_releases(desk).unwrap();
}

async fn start(h: &Harness, repo: Option<RepoRef>) -> Response {
    let request = StartReleaseRequest {
        project: ProjectId("p".into()),
        repo,
    };
    h.post(release_paths::RELEASE_CANDIDATES, &request).await
}

async fn list(h: &Harness) -> ReleaseList {
    let path = format!("{}?project=p", release_paths::RELEASE_CANDIDATES);
    read(h.get(&path).await).await
}

async fn only(h: &Harness) -> ReleaseRepo {
    let [repo] = <[_; 1]>::try_from(list(h).await.repos).unwrap();
    repo
}

async fn wait(h: &Harness) -> ReleaseRepo {
    for _ in 0..500 {
        let repo = only(h).await;
        if repo.run.as_ref().is_some_and(|run| !run.running()) {
            return repo;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("集め終わらない");
}

/// 集めて、できた材料を返す。
async fn collect(h: &Harness) -> ReleaseCandidate {
    read::<ReleaseList>(start(h, None).await).await;
    let repo = wait(h).await;
    assert_eq!(repo.run.unwrap().error, None);
    repo.latest.unwrap()
}

async fn latest(h: &Harness) -> ReleaseCandidate {
    only(h).await.latest.unwrap()
}

async fn open_asks(h: &Harness) -> Vec<AttentionItem> {
    let mut items = h.state().await.attention;
    items.retain(|a| a.id.0.starts_with("release:"));
    items
}

fn pick(index: u32) -> AttentionAnswer {
    AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![index],
        edits: None,
        reason: None,
    })
}

async fn choose(h: &Harness, id: &AttentionId, index: u32) {
    let k = format!("{}-{index}", id.0);
    assert_eq!(answer(h, id, pick(index), &k).await.status(), 200);
}

#[tokio::test]
async fn the_material_is_collected_on_request_and_asked_once_with_numbers_only() {
    let (h, github) = deck();
    // 見ただけでは集めない。
    let repo = only(&h).await;
    assert_eq!((repo.run, repo.latest), (None, None));
    assert_eq!(repo.head, "develop");
    h.service.release_tick();
    assert!(github.state().collected.is_empty());

    let made = collect(&h).await;
    assert_eq!(
        github.state().collected,
        [("main".to_string(), "develop".to_string())]
    );
    assert_eq!(made.state, ReleaseState::Waiting);
    assert_eq!(made.head_sha, HEAD);
    assert_eq!(made.counts.checks[1].result, "failure");

    let [ask] = <[_; 1]>::try_from(open_asks(&h).await).unwrap();
    assert_eq!(ask.id, made.id);
    assert_eq!(ask.options, ["main への PR を作る（Draft）", "作らない"]);
    // main へ入れるかは利用者が決める。推さず、期限でも勝手に決まらず、1回押しただけでは送らない。
    assert_eq!((ask.recommended, ask.deadline), (None, None));
    assert!(!ask.display.unwrap().one_tap);
    for part in [
        "o/r の develop（head567）を main に入れる",
        "PR 3 件・コミット 4 件",
        "format は成功、test は失敗",
        "2 件、要るかどうかを読み取れないものが 1 件",
        "main への merge はあなたが GitHub で行う",
    ] {
        assert!(ask.ask.contains(part), "{part}: {}", ask.ask);
    }
    assert!(!ask.ask.contains("読めなかったもの"));
    // エージェントも読む文に、PR の題は出さない。画面が別に読む材料には出る。
    assert!(!ask.ask.contains(SECRET_TITLE));
    let path = format!("{}?id={}", release_paths::RELEASE_MATERIAL, made.id.0);
    let text: ReleaseMaterialText = read(h.get(&path).await).await;
    assert_eq!(text.markdown, format!("# 材料\n\n- #1 {SECRET_TITLE}\n"));
    let missing = format!("{}?id=release:no", release_paths::RELEASE_MATERIAL);
    assert_eq!(h.get(&missing).await.status(), 404);
}

#[tokio::test]
async fn choosing_makes_one_draft_from_the_collected_commit() {
    let (h, github) = deck();
    let made = collect(&h).await;
    h.service.release_tick();
    assert_eq!(github.state().tries, 0);

    choose(&h, &made.id, 0).await;
    // 答えた所では作らず、見回りが作る。
    assert_eq!(latest(&h).await.state, ReleaseState::Creating);
    assert_eq!(github.state().tries, 0);
    // 作っている間は、次の材料を集めない。
    assert_eq!(start(&h, None).await.status(), 409);

    // あとから develop が進んでも、見て決めたコミットから作る。
    github
        .state()
        .heads
        .insert("develop".into(), "newer".into());
    h.service.release_tick();
    h.service.release_tick();
    let done = latest(&h).await;
    assert_eq!(done.state, ReleaseState::Created);
    assert_eq!(done.pr.unwrap().url, "https://github.com/o/r/pull/1");
    let state = github.state();
    assert_eq!(state.tries, 1);
    let [draft] = &state.drafts[..] else {
        panic!("{:?}", state.drafts)
    };
    assert_eq!((&*draft.base, &*draft.head_sha), ("main", HEAD));
    assert_eq!(
        draft.title,
        "develop の head567 を main に入れる（PR 3 件）"
    );
    assert!(draft.body.contains(HEAD));
    assert!(draft.body.ends_with(&material().pr_body));
}

#[tokio::test]
async fn declining_or_dismissing_makes_nothing() {
    for dismiss in [false, true] {
        let (h, github) = deck();
        let made = collect(&h).await;
        if dismiss {
            let reply = AttentionAnswer::Dismiss(DismissAnswer { reason: None });
            assert_eq!(answer(&h, &made.id, reply, "k").await.status(), 200);
        } else {
            choose(&h, &made.id, 1).await;
        }
        h.service.release_tick();
        assert_eq!(latest(&h).await.state, ReleaseState::Declined);
        assert_eq!(github.state().tries, 0);
    }
}

#[tokio::test]
async fn a_text_answer_is_refused() {
    let (h, _) = deck();
    let made = collect(&h).await;
    let text = AttentionAnswer::Text(TextAnswer {
        text: "作って".into(),
    });
    assert_eq!(answer(&h, &made.id, text, "k").await.status(), 400);
    assert_eq!(latest(&h).await.state, ReleaseState::Waiting);
}

#[tokio::test]
async fn nothing_is_made_after_main_moved() {
    let (h, github) = deck();
    let made = collect(&h).await;
    choose(&h, &made.id, 0).await;
    github.state().heads.insert("main".into(), "moved".into());
    h.service.release_tick();
    let failed = latest(&h).await;
    assert_eq!(failed.state, ReleaseState::Failed);
    assert!(failed.error.unwrap().contains("main が動いた"));
    assert_eq!(github.state().tries, 0);
    // 集め直せる。
    github.state().material.as_mut().unwrap().base_sha = "moved".into();
    assert_eq!(collect(&h).await.state, ReleaseState::Waiting);
}

#[tokio::test]
async fn a_failed_call_is_tried_again_but_a_refusal_is_final() {
    let (h, github) = deck();
    let made = collect(&h).await;
    choose(&h, &made.id, 0).await;
    github.state().fail_open = Some(SourceError::Failed("502".into()));
    h.service.release_tick();
    let waiting = latest(&h).await;
    assert_eq!(waiting.state, ReleaseState::Creating);
    assert!(waiting.error.unwrap().contains("502"));
    // すぐには試し直さない。
    h.service.release_tick();
    assert_eq!(github.state().tries, 1);
    h.advance(31);
    github.state().fail_open = None;
    h.service.release_tick();
    let done = latest(&h).await;
    assert_eq!((done.state, done.error), (ReleaseState::Created, None));

    github.state().material.as_mut().unwrap().head_sha = "next5678".into();
    let second = collect(&h).await;
    choose(&h, &second.id, 0).await;
    github.state().fail_open = Some(SourceError::Refused("権限がない".into()));
    h.service.release_tick();
    assert_eq!(latest(&h).await.state, ReleaseState::Failed);
    let tries = github.state().tries;
    h.advance(3600);
    h.service.release_tick();
    assert_eq!(github.state().tries, tries);
}

#[tokio::test]
async fn it_gives_up_after_a_few_tries() {
    let (h, github) = deck();
    let made = collect(&h).await;
    choose(&h, &made.id, 0).await;
    github.state().fail_open = Some(SourceError::Unavailable("つながらない".into()));
    for _ in 0..10 {
        h.service.release_tick();
        h.advance(600);
    }
    assert_eq!(github.state().tries, 6);
    let failed = latest(&h).await;
    assert_eq!(failed.state, ReleaseState::Failed);
    assert!(failed.error.unwrap().contains("つながらない"));
}

/// 最後の試しで返事だけ受け取れなかったときも、できた PR を見つける。
#[tokio::test]
async fn a_pr_made_on_the_last_try_is_found() {
    let (h, github) = deck();
    let made = collect(&h).await;
    choose(&h, &made.id, 0).await;
    github.state().fail_open = Some(SourceError::Unavailable("つながらない".into()));
    for _ in 0..5 {
        h.service.release_tick();
        h.advance(600);
    }
    {
        let mut state = github.state();
        state.fail_open = None;
        state.lose_reply = true;
    }
    h.service.release_tick();
    assert_eq!(latest(&h).await.state, ReleaseState::Created);
}

#[tokio::test]
async fn a_new_material_replaces_the_open_ask() {
    let (h, github) = deck();
    let first = collect(&h).await;
    let second = collect(&h).await;
    let [ask] = <[_; 1]>::try_from(open_asks(&h).await).unwrap();
    assert_eq!(ask.id, second.id);
    assert_eq!(ask.replaces, Some(first.id.clone()));
    // 前の材料には、もう答えられない。
    assert_eq!(answer(&h, &first.id, pick(0), "old").await.status(), 409);
    h.service.release_tick();
    assert_eq!(github.state().tries, 0);
    assert_eq!(latest(&h).await.state, ReleaseState::Waiting);
}

#[tokio::test]
async fn nothing_is_asked_without_something_to_release() {
    let (h, github) = deck();
    github.state().material.as_mut().unwrap().commits = 0;
    read::<ReleaseList>(start(&h, None).await).await;
    let error = wait(&h).await.run.unwrap().error.unwrap();
    assert!(error.contains("main にまだない変更はない"), "{error}");

    github.state().material = None;
    read::<ReleaseList>(start(&h, None).await).await;
    let repo = wait(&h).await;
    assert!(repo.run.unwrap().error.is_some());
    assert_eq!(repo.latest, None);
    assert!(open_asks(&h).await.is_empty());

    // キューの merge 先が main なら、入れるものがない。
    let github = FakeRelease::default();
    let h = with_repos(vec![queue_repo("o", "main")], Arc::new(github.clone()));
    read::<ReleaseList>(start(&h, None).await).await;
    let error = wait(&h).await.run.unwrap().error.unwrap();
    assert!(error.contains("既定のブランチ"), "{error}");
    assert!(github.state().collected.is_empty());
}

#[tokio::test]
async fn the_repo_is_chosen_only_among_the_queue_repos() {
    let github = FakeRelease::default();
    github.state().material = Some(material());
    let repos = vec![queue_repo("o", "develop"), queue_repo("other", "develop")];
    let h = with_repos(repos, Arc::new(github.clone()));
    assert_eq!(list(&h).await.repos.len(), 2);
    let repo = |owner: &str| RepoRef {
        owner: owner.into(),
        name: "R".into(),
    };
    assert_eq!(start(&h, None).await.status(), 400);
    assert_eq!(start(&h, Some(repo("stranger"))).await.status(), 400);
    assert!(github.state().collected.is_empty());
    let started: ReleaseList = read(start(&h, Some(repo("Other"))).await).await;
    let running: Vec<bool> = started.repos.iter().map(|r| r.run.is_some()).collect();
    assert_eq!(running, [false, true]);

    // 使えるようにしていない Deck では、何も出さない。
    let plain = harness();
    assert!(list(&plain).await.repos.is_empty());
    assert_eq!(start(&plain, None).await.status(), 409);
    let missing = format!("{}?project=no", release_paths::RELEASE_CANDIDATES);
    assert_eq!(plain.get(&missing).await.status(), 404);
}

#[tokio::test]
async fn nothing_is_written_while_draining() {
    let (h, github) = deck();
    let made = collect(&h).await;
    choose(&h, &made.id, 0).await;
    let drain = serde_json::json!({ "secs": 600 });
    assert_eq!(h.post(deck_service::DRAIN_PATH, &drain).await.status(), 200);
    h.service.release_tick();
    assert_eq!(github.state().tries, 0);
    assert_eq!(start(&h, None).await.status(), 409);
    // 答えは残るので、解けたら（次の版でも）続きをする。
    assert_eq!(h.delete(deck_service::DRAIN_PATH).await.status(), 200);
    h.service.release_tick();
    assert_eq!(latest(&h).await.state, ReleaseState::Created);
}

/// 窓口（Duet・Muse）からは答えられない。main へ進める判断は Deck の画面で答える。
#[tokio::test]
async fn the_gateway_cannot_answer() {
    let (h, _) = deck();
    let _dir = enable_cloud(&h);
    let app = cloud_router(h.service.clone());
    let duet = agent_token(&h, "duet").await;
    let made = collect(&h).await;
    let arguments = serde_json::json!({ "attention": made.id.0 });
    let (is_error, item) = gateway_tool(&app, &duet, "read_attention", arguments).await;
    assert!(!is_error, "{item}");
    assert_eq!(item["can_answer"], false, "{item}");
    assert!(!item.to_string().contains(SECRET_TITLE));
}

/// 合図があるまで材料を返さない相手。
struct Slow(FakeRelease, Mutex<mpsc::Receiver<()>>);

impl ReleaseGitHub for Slow {
    fn default_branch(&self, repo: &RepoRef) -> Result<String, SourceError> {
        self.0.default_branch(repo)
    }
    fn branch_sha(&self, repo: &RepoRef, branch: &str) -> Result<String, SourceError> {
        self.0.branch_sha(repo, branch)
    }
    fn material(&self, r: &RepoRef, b: &str, h: &str) -> Result<ReleaseMaterial, SourceError> {
        self.1.lock().unwrap().recv().unwrap();
        self.0.material(r, b, h)
    }
    fn find_draft(&self, r: &RepoRef, b: &str, s: &str) -> Result<Option<ReleasePr>, SourceError> {
        self.0.find_draft(r, b, s)
    }
    fn open_draft(&self, repo: &RepoRef, draft: &ReleaseDraft) -> Result<ReleasePr, SourceError> {
        self.0.open_draft(repo, draft)
    }
}

#[tokio::test]
async fn only_one_runs_at_a_time() {
    let github = FakeRelease::default();
    github.state().material = Some(material());
    let (go, wait_for) = mpsc::channel();
    let slow = Slow(github.clone(), Mutex::new(wait_for));
    let h = with_repos(vec![queue_repo("o", "develop")], Arc::new(slow));
    let started: ReleaseList = read(start(&h, None).await).await;
    assert!(started.repos[0].run.as_ref().unwrap().running());
    assert_eq!(start(&h, None).await.status(), 409);
    go.send(()).unwrap();
    wait(&h).await;
    assert_eq!(github.state().collected.len(), 1);
}

/// 集めている間に前の材料で「作る」と答えたら、新しい方は聞かない（PR を2つ作らせない）。見回りが集め終わる
/// 前に PR を作り終えていても同じ。作れなかったのなら、新しい方を聞く。
#[tokio::test]
async fn an_answer_given_while_collecting_wins() {
    for (tick_first, fails) in [(false, false), (true, false), (true, true)] {
        let github = FakeRelease::default();
        {
            let mut state = github.state();
            state.material = Some(material());
            state.heads.insert("main".into(), "base1234".into());
            state.fail_open = fails.then(|| SourceError::Refused("権限がない".into()));
        }
        let (go, wait_for) = mpsc::channel();
        let slow = Slow(github.clone(), Mutex::new(wait_for));
        let h = with_repos(vec![queue_repo("o", "develop")], Arc::new(slow));
        go.send(()).unwrap();
        let first = collect(&h).await;
        read::<ReleaseList>(start(&h, None).await).await;
        choose(&h, &first.id, 0).await;
        if tick_first {
            h.service.release_tick();
        }
        go.send(()).unwrap();
        let repo = wait(&h).await;
        if fails {
            assert_eq!(repo.run.unwrap().error, None);
            assert_eq!(open_asks(&h).await.len(), 1);
            continue;
        }
        assert!(repo.run.unwrap().error.unwrap().contains("前の材料"));
        assert_eq!(repo.latest.unwrap().id, first.id);
        assert!(open_asks(&h).await.is_empty());
        h.service.release_tick();
        assert_eq!(latest(&h).await.state, ReleaseState::Created);
        assert_eq!(github.state().drafts.len(), 1);
    }
}

/// PR はできたのに返事を受け取れなかったときは、そのあと main が動いても、できた PR を見つける。
#[tokio::test]
async fn a_pr_whose_reply_was_lost_is_found() {
    let (h, github) = deck();
    let made = collect(&h).await;
    choose(&h, &made.id, 0).await;
    github.state().lose_reply = true;
    h.service.release_tick();
    assert_eq!(latest(&h).await.state, ReleaseState::Creating);
    github.state().heads.insert("main".into(), "moved".into());
    h.advance(31);
    h.service.release_tick();
    assert_eq!(latest(&h).await.state, ReleaseState::Created);
    assert_eq!(github.state().drafts.len(), 1);
}

/// 「作る」と答えたあとに Deck が起動し直しても、続きから PR を作る。
#[tokio::test]
async fn the_pr_is_made_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let (_, github) = deck();
    let started = || {
        let h = harness_with(SqliteStore::open(location.clone()).unwrap());
        h.service.poll_works().unwrap();
        let repos = vec![queue_repo("o", "develop")];
        enable(&h, repos, Arc::new(github.clone()), dir.path());
        h
    };
    let made = {
        let h = started();
        let made = collect(&h).await;
        choose(&h, &made.id, 0).await;
        made
    };
    let h = started();
    assert_eq!(latest(&h).await.id, made.id);
    assert_eq!(latest(&h).await.state, ReleaseState::Creating);
    h.service.release_tick();
    assert_eq!(latest(&h).await.state, ReleaseState::Created);
    assert_eq!(github.state().drafts[0].head_sha, HEAD);
}

const COLLECT: &str = "collect_release_material";

/// 企画 `p` の bot がいる MCP の口。
async fn with_bot(h: &Harness) -> Router {
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    mcp_router(h.service.clone())
}

async fn ask_bot(app: &Router, arguments: serde_json::Value) -> (bool, String) {
    tool(app, "project-p", COLLECT, arguments).await
}

async fn tool_names(app: &Router) -> Vec<String> {
    let listed = mcp(app, "project-p", "tools/list", serde_json::json!({})).await;
    let tools = listed["result"]["tools"].as_array().unwrap();
    tools
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect()
}

/// develop が `sha` まで進んだことにする。
fn advance(github: &FakeRelease, sha: &str) {
    let mut state = github.state();
    state.heads.insert("develop".into(), sha.into());
    state.material.as_mut().unwrap().head_sha = sha.into();
}

/// bot が頼むと、画面から頼んだときと同じ判断待ちが1つ開く。bot に返す文に、PR の題は入らない。
#[tokio::test]
async fn a_bot_can_ask_for_the_material() {
    let (h, github) = deck();
    let app = with_bot(&h).await;
    assert!(tool_names(&app).await.contains(&COLLECT.to_owned()));
    let (is_error, text) = ask_bot(&app, serde_json::json!({})).await;
    assert!(!is_error, "{text}");
    let said: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(said["status"], "collecting");
    assert_eq!(
        (&said["project"], &said["head"]),
        (&"p".into(), &"develop".into())
    );
    let made = wait(&h).await.latest.unwrap();
    assert_eq!(made.state, ReleaseState::Waiting);
    let asked = open_asks(&h).await;
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].id, made.id);
    assert_eq!(asked[0].recommended, None);
    // 頼んだだけでは、PR はできない。
    h.service.release_tick();
    assert!(github.state().drafts.is_empty());
    assert!(!text.contains(SECRET_TITLE));

    // 使えるリポジトリのない Deck では、道具を出さない。
    let plain = harness();
    let app = with_bot(&plain).await;
    assert!(!tool_names(&app).await.contains(&COLLECT.to_owned()));
    assert!(ask_bot(&app, serde_json::json!({})).await.0);
}

/// 利用者がまだ答えていない材料は失効させない。前の材料のあとに新しく入ったものがなければ、集め直さない。
#[tokio::test]
async fn a_bot_asks_again_only_after_an_answer_and_new_commits() {
    let (h, github) = deck();
    advance(&github, HEAD);
    let app = with_bot(&h).await;
    let first = collect(&h).await;
    advance(&github, "newer999");
    let (is_error, text) = ask_bot(&app, serde_json::json!({})).await;
    assert!(is_error && text.contains("まだ答えていない"), "{text}");
    assert_eq!(open_asks(&h).await[0].id, first.id);

    choose(&h, &first.id, 1).await;
    advance(&github, HEAD);
    let (is_error, text) = ask_bot(&app, serde_json::json!({})).await;
    assert!(
        is_error && text.contains("新しく入ったものはない"),
        "{text}"
    );
    // 見回りが片付けたあとも同じ。
    h.service.release_tick();
    assert!(ask_bot(&app, serde_json::json!({})).await.0);
    assert_eq!(github.state().collected.len(), 1);

    advance(&github, "newer999");
    let (is_error, text) = ask_bot(&app, serde_json::json!({ "repo": "o/r" })).await;
    assert!(!is_error, "{text}");
    let made = wait(&h).await.latest.unwrap();
    assert_eq!(made.head_sha, "newer999");
    assert_eq!(open_asks(&h).await.len(), 1);
}

#[tokio::test]
async fn a_bot_collects_only_for_its_own_project() {
    let (h, github) = deck();
    let app = with_bot(&h).await;
    for arguments in [
        serde_json::json!({ "project": "q" }),
        serde_json::json!({ "repo": "o/other" }),
        serde_json::json!({ "repo": "r" }),
        serde_json::json!({ "answer": 0 }),
    ] {
        let (is_error, text) = ask_bot(&app, arguments.clone()).await;
        assert!(is_error, "{arguments}: {text}");
    }
    // 統括の bot は、企画を選ぶ。
    let (is_error, text) = tool(&app, "global", COLLECT, serde_json::json!({})).await;
    assert!(is_error && text.contains("project"), "{text}");
    assert!(github.state().collected.is_empty());
    let chosen = serde_json::json!({ "project": "p" });
    let (is_error, text) = tool(&app, "global", COLLECT, chosen).await;
    assert!(!is_error, "{text}");
    wait(&h).await;
    assert_eq!(open_asks(&h).await.len(), 1);
}

#[tokio::test]
async fn a_bot_is_refused_while_draining_or_collecting() {
    let github = FakeRelease::default();
    github.state().material = Some(material());
    let (go, wait_for) = mpsc::channel();
    let slow = Slow(github.clone(), Mutex::new(wait_for));
    let h = with_repos(vec![queue_repo("o", "develop")], Arc::new(slow));
    let app = with_bot(&h).await;
    let drain = serde_json::json!({ "secs": 600 });
    assert_eq!(h.post(deck_service::DRAIN_PATH, &drain).await.status(), 200);
    assert!(ask_bot(&app, serde_json::json!({})).await.0);
    assert_eq!(h.delete(deck_service::DRAIN_PATH).await.status(), 200);
    read::<ReleaseList>(start(&h, None).await).await;
    let (is_error, text) = ask_bot(&app, serde_json::json!({})).await;
    assert!(is_error && text.contains("もう集めている"), "{text}");
    go.send(()).unwrap();
    wait(&h).await;
}

/// bot の停止中は頼めず、集めている間に止めたら判断待ちを開かない。利用者が画面で頼んだものは開く。
#[tokio::test]
async fn a_paused_bot_opens_no_ask() {
    let github = FakeRelease::default();
    github.state().material = Some(material());
    let (go, wait_for) = mpsc::channel();
    let slow = Slow(github.clone(), Mutex::new(wait_for));
    let h = with_repos(vec![queue_repo("o", "develop")], Arc::new(slow));
    let app = with_bot(&h).await;
    let (is_error, text) = ask_bot(&app, serde_json::json!({})).await;
    assert!(!is_error, "{text}");
    pause_to_paused(&h);
    go.send(()).unwrap();
    let repo = wait(&h).await;
    assert!(repo.run.unwrap().error.unwrap().contains("停止中"));
    assert_eq!(repo.latest, None);
    assert!(open_asks(&h).await.is_empty());
    let (is_error, text) = ask_bot(&app, serde_json::json!({})).await;
    assert!(is_error && text.contains("停止中"), "{text}");

    go.send(()).unwrap();
    collect(&h).await;
    assert_eq!(open_asks(&h).await.len(), 1);
}

/// develop の今のコミットを聞かれたら、合図を出して、続ける合図まで待つ相手。
struct Held {
    github: FakeRelease,
    asked: mpsc::Sender<()>,
    go: Mutex<mpsc::Receiver<()>>,
}

impl ReleaseGitHub for Held {
    fn default_branch(&self, repo: &RepoRef) -> Result<String, SourceError> {
        self.github.default_branch(repo)
    }
    fn branch_sha(&self, repo: &RepoRef, branch: &str) -> Result<String, SourceError> {
        if branch == "develop" {
            self.asked.send(()).unwrap();
            self.go.lock().unwrap().recv().unwrap();
        }
        self.github.branch_sha(repo, branch)
    }
    fn material(&self, r: &RepoRef, b: &str, h: &str) -> Result<ReleaseMaterial, SourceError> {
        self.github.material(r, b, h)
    }
    fn find_draft(&self, r: &RepoRef, b: &str, s: &str) -> Result<Option<ReleasePr>, SourceError> {
        self.github.find_draft(r, b, s)
    }
    fn open_draft(&self, repo: &RepoRef, draft: &ReleaseDraft) -> Result<ReleasePr, SourceError> {
        self.github.open_draft(repo, draft)
    }
}

/// bot の頼みが GitHub を待つ間に、利用者が画面で集めたか、版の切り替えが始まったときも断る。利用者の
/// 答え待ちは失効させない。
#[tokio::test]
async fn a_bot_is_refused_when_things_change_while_it_waits() {
    for draining in [false, true] {
        let github = FakeRelease::default();
        github.state().material = Some(material());
        advance(&github, HEAD);
        let (asked, was_asked) = mpsc::channel();
        let (go, wait_for) = mpsc::channel();
        let held = Held {
            github: github.clone(),
            asked,
            go: Mutex::new(wait_for),
        };
        let h = with_repos(vec![queue_repo("o", "develop")], Arc::new(held));
        let app = with_bot(&h).await;
        let first = collect(&h).await;
        choose(&h, &first.id, 1).await;
        advance(&github, "newer999");

        let waiting = tokio::spawn(async move { ask_bot(&app, serde_json::json!({})).await });
        tokio::task::spawn_blocking(move || {
            was_asked.recv_timeout(Duration::from_secs(60)).unwrap()
        })
        .await
        .unwrap();
        let expected = if draining {
            let drain = serde_json::json!({ "secs": 600 });
            assert_eq!(h.post(deck_service::DRAIN_PATH, &drain).await.status(), 200);
            Vec::new()
        } else {
            vec![collect(&h).await.id]
        };
        go.send(()).unwrap();
        let (is_error, text) = waiting.await.unwrap();
        assert!(is_error, "{draining}: {text}");
        assert_eq!(text.contains("まだ答えていない"), !draining, "{text}");
        let open: Vec<AttentionId> = open_asks(&h).await.into_iter().map(|a| a.id).collect();
        assert_eq!(open, expected);
    }
}

/// 「作る」と答えて PR を作るまでの間は、その理由で断る。
#[tokio::test]
async fn a_bot_is_told_that_the_pr_is_being_made() {
    let (h, github) = deck();
    advance(&github, HEAD);
    let app = with_bot(&h).await;
    let first = collect(&h).await;
    choose(&h, &first.id, 0).await;
    let (is_error, text) = ask_bot(&app, serde_json::json!({})).await;
    assert!(is_error && text.contains("PR を作っている"), "{text}");
    h.service.release_tick();
    let (is_error, text) = ask_bot(&app, serde_json::json!({})).await;
    assert!(
        is_error && text.contains("新しく入ったものはない"),
        "{text}"
    );
}
