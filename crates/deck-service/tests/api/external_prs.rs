//! 外部 PR の一覧（`GET /v2/external-prs`、#319）：自動の流れに入れない開いている PR が理由と一緒に
//! 利用者に見え、エージェントには題も作者も見えないこと。取り込めるのは利用者の操作だけで、fork の PR は
//! キューに入らないこと。

use crate::common::*;
use crate::dot::dot_harness;
use crate::gateway::{agent_token, enable_cloud, gateway_tool};
use deck_agent::fake::FakePrReviewer;
use deck_service::{MergeQueue, QueueRepo, SystemDeployer};
use deck_sources::fake::{FakeMergeQueueGitHub, FakeQueuePr};

const FORK: u32 = 70;
const STRAY: u32 = 71;
const TITLE: &str = "外の人の題名";
const AUTHOR: &str = "stranger";

pub(crate) fn queue_repo(owner: &str, base: &str) -> QueueRepo {
    QueueRepo {
        project: ProjectId("p".into()),
        repo: RepoRef {
            owner: owner.into(),
            name: "r".into(),
        },
        base: base.into(),
        label: "queue".into(),
        dot_enqueue_auto: false,
        auto_enqueue: false,
        agent_review: false,
        review_drafts: false,
        review_parallel: 1,
        catch_up: false,
        dependency_labels: false,
    }
}

/// fork の Draft（main 向け）と、Track のないこのリポジトリの PR が開いているリポジトリをつなぐ。
pub(crate) fn with_queue(h: &Harness, repos: Vec<QueueRepo>) -> Arc<FakeMergeQueueGitHub> {
    let github = Arc::new(FakeMergeQueueGitHub::default());
    {
        let mut repo = github.repo.lock().unwrap();
        repo.prs.insert(
            FORK,
            FakeQueuePr {
                title: format!("{TITLE}\u{202e}"),
                author: AUTHOR.into(),
                state: PrState::Draft,
                base: "main".into(),
                head_sha: "h70".into(),
                head_branch: "patch-1".into(),
                from_fork: true,
                ..FakeQueuePr::default()
            },
        );
        repo.prs.insert(
            STRAY,
            FakeQueuePr {
                title: "手で出した PR".into(),
                head_sha: "h71".into(),
                auto_merge: true,
                ..FakeQueuePr::default()
            },
        );
        let closed = FakeQueuePr {
            state: PrState::Closed,
            from_fork: true,
            ..FakeQueuePr::default()
        };
        repo.prs.insert(72, closed);
    }
    let queue = MergeQueue::new(
        repos,
        github.clone(),
        Arc::new(SystemDeployer),
        Arc::new(FakePrReviewer::default()),
    );
    h.service.enable_merge_queue(queue).unwrap();
    github
}

fn reads(github: &FakeMergeQueueGitHub) -> u32 {
    github.repo.lock().unwrap().all_open_reads
}

async fn list(h: &Harness) -> ExternalPrRepo {
    let list: ExternalPrList = read(h.get(EXTERNAL_PRS_PATH).await).await;
    let [repo] = <[_; 1]>::try_from(list.repos).unwrap();
    repo
}

#[tokio::test]
async fn open_prs_outside_the_automatic_flow_are_listed_with_the_reason() {
    let h = harness();
    // マージキューの設定がなければ空。
    let none: ExternalPrList = read(h.get(EXTERNAL_PRS_PATH).await).await;
    assert!(none.repos.is_empty());

    let github = with_queue(&h, vec![queue_repo("o", "develop")]);
    assert_eq!(
        list(&h).await,
        ExternalPrRepo {
            project: ProjectId("p".into()),
            repo: work_ref(1).repo,
            queue_base: "develop".into(),
            fetched_at: Some(at(T0)),
            prs: vec![
                ExternalPr {
                    number: IssueNumber(FORK),
                    title: TITLE.into(),
                    author: AUTHOR.into(),
                    url: format!("https://github.com/example/project-deck/pull/{FORK}"),
                    state: PrState::Draft,
                    base: "main".into(),
                    head_branch: "patch-1".into(),
                    head_sha: "h70".into(),
                    from_fork: true,
                    auto_merge: false,
                    reason: "fork から出た PR".into(),
                },
                ExternalPr {
                    number: IssueNumber(STRAY),
                    title: "手で出した PR".into(),
                    author: "sorairodesk".into(),
                    url: format!("https://github.com/example/project-deck/pull/{STRAY}"),
                    state: PrState::Open,
                    base: "develop".into(),
                    head_branch: format!("feature/pr-{STRAY}"),
                    head_sha: "h71".into(),
                    from_fork: false,
                    auto_merge: true,
                    reason: "Track につながっていない PR".into(),
                },
            ],
            more: false,
            error: None,
        }
    );
    // ほかの企画に絞れば出ず、GitHub も読まない。
    let before = reads(&github);
    let other: ExternalPrList = read(h.get(&format!("{EXTERNAL_PRS_PATH}?project=q")).await).await;
    assert!(other.repos.is_empty());
    assert_eq!(reads(&github), before);
}

/// 1分は読み直さず、失敗したら前に読めた一覧と理由を返す。
#[tokio::test]
async fn github_is_read_at_most_once_a_minute_and_a_failure_is_not_an_empty_list() {
    let h = harness();
    let github = with_queue(&h, vec![queue_repo("o", "develop")]);
    assert_eq!(reads(&github), 0, "だれも見ていなければ読まない");
    let fail = |error: Option<&str>| {
        github.repo.lock().unwrap().fail_with =
            error.map(|e| deck_sources::SourceError::Failed(e.into()));
    };

    // 一度も読めていないうちの失敗は、読めた時刻のない空の一覧と理由。失敗も覚える。
    fail(Some("落ちている"));
    for _ in 0..2 {
        let broken = list(&h).await;
        assert_eq!((broken.fetched_at, broken.prs.len()), (None, 0));
        assert!(broken.error.unwrap().contains("落ちている"));
    }
    assert_eq!(reads(&github), 1);

    fail(None);
    h.advance(60);
    assert_eq!(list(&h).await.prs.len(), 2);
    h.advance(59);
    assert_eq!(list(&h).await.fetched_at, Some(at(T0 + 60)));
    assert_eq!(reads(&github), 2);

    fail(Some("また落ちた"));
    h.advance(1);
    let stale = list(&h).await;
    assert_eq!(
        (stale.fetched_at, stale.prs.len()),
        (Some(at(T0 + 60)), 2),
        "前に読めた一覧を出す"
    );
    assert!(stale.error.unwrap().contains("また落ちた"));

    fail(None);
    h.advance(60);
    let back = list(&h).await;
    assert_eq!((back.fetched_at, back.error), (Some(at(T0 + 180)), None));
    assert_eq!(reads(&github), 4);
}

/// 2つの企画が同じリポジトリ（名前の大文字と小文字だけが違う）を使っていても、読むのは1回で、応答は企画
/// ごとに出す。同じ企画に merge 先だけが違う設定が並んでも、二重に出さない。
#[tokio::test]
async fn one_repo_is_read_once_for_every_project_that_uses_it() {
    let h = harness();
    let other = QueueRepo {
        project: ProjectId("q".into()),
        ..queue_repo("O", "develop")
    };
    let repos = vec![queue_repo("o", "develop"), queue_repo("O", "main"), other];
    let github = with_queue(&h, repos);
    let list: ExternalPrList = read(h.get(EXTERNAL_PRS_PATH).await).await;
    let seen: Vec<_> = list
        .repos
        .iter()
        .map(|repo| (repo.project.0.as_str(), repo.prs.len()))
        .collect();
    assert_eq!(seen, [("p", 2), ("q", 2)]);
    assert_eq!(reads(&github), 1);
}

/// 1回に読む数に届いたら、ほかにもあるかもしれないと知らせる。
#[tokio::test]
async fn a_full_page_says_there_may_be_more() {
    let h = harness();
    let github = with_queue(&h, vec![queue_repo("o", "develop")]);
    for number in 100..200 {
        let pr = FakeQueuePr {
            from_fork: true,
            ..FakeQueuePr::default()
        };
        github.repo.lock().unwrap().prs.insert(number, pr);
    }
    let full = list(&h).await;
    assert_eq!((full.prs.len(), full.more), (100, true));
    assert_eq!(full.prs[0].number, IssueNumber(199), "番号の大きいものから");
}

/// PR `number` のブランチで作業した、終わったセッションを、Issue `issue` の（Idea の）Track につなぐ。Track と、消すと作業フォルダが
/// なくなる印を返す。
async fn with_worker(h: &Harness, issue: u32, number: u32) -> (TrackId, tempfile::TempDir) {
    let branch = format!("feature/pr-{number}");
    let folder = tempfile::tempdir().unwrap();
    let status = std::process::Command::new("git")
        .args(["init", "--quiet", "-b", &branch])
        .arg(folder.path())
        .status()
        .unwrap();
    assert!(status.success());
    std::fs::write(
        folder.path().join(".git/deck-push-branch"),
        format!("{branch}\n"),
    )
    .unwrap();
    let mut worker = session(&format!("worker-{issue}"), SessionState::Done);
    worker.ownership = Ownership::Owned(OwnedProcess { pid: 0 });
    worker.role = Some(SessionRole::Work);
    worker.cwd = Some(folder.path().display().to_string());
    let track = card_of(&h.state().await, issue).track.id;
    h.emit(vec![
        DeckEvent::SessionUpdated(worker),
        DeckEvent::BindingAdded(WorkBinding {
            target: BindingTarget::Track(track.clone()),
            session: SessionId(format!("worker-{issue}")),
        }),
    ]);
    (track, folder)
}

/// 採用していない Track で始めた作業の PR は、読まれないわけと次の一手を1回だけ知らせる。Todo に上げると、知らせが閉じて
/// 独立レビューが始まる。始める承認の文も、許可では採用にならないことを言う（#2209）。
#[tokio::test]
async fn a_pr_of_an_idea_track_says_why_it_is_not_read_until_it_is_adopted() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    h.works.lock().unwrap().projects[0].repos = vec![work_ref(1).repo];
    for issue in [1, 2] {
        let track = card_of(&h.state().await, issue).track.id;
        let back = UpdateTrackRequest {
            column: Some(Column::Idea),
            ..track_change(&format!("back-{issue}"))
        };
        let _: Track = read(h.post(&format!("/v2/tracks/{track}"), &back).await).await;
    }
    let ask = async |queued: bool| {
        let track = card_of(&h.state().await, 2).track.id;
        let start = serde_json::json!({ "track": track, "prompt": "実装して" });
        let waiting = crate::dot::written(&app, "start_track_session", start).await;
        assert_eq!(waiting["status"], "awaiting_approval", "{waiting}");
        let open = h.state().await.attention;
        let asked = open.iter().find(|a| waiting["attention"] == a.id.0);
        let ask = &asked.unwrap().ask;
        assert_eq!(ask.contains("Track を Todo に上げてから"), queued, "{ask}");
        let id = asked.unwrap().id.clone();
        let _: AttentionItem =
            read(answer(&h, &id, crate::dot::deny(), &format!("{queued}")).await).await;
    };
    ask(false).await;
    let auto = QueueRepo {
        auto_enqueue: true,
        agent_review: true,
        ..queue_repo("o", "develop")
    };
    let github = with_queue(&h, vec![auto]);
    ask(true).await;

    let (track, folder) = with_worker(&h, 1, STRAY).await;
    let set = |issue: u32, number: u32, state: PrState, ci: Option<CiState>| {
        let mut work = work_summary(issue, Column::Idea);
        work.pr = Some(PrRef {
            number,
            url: "u".into(),
            state,
            head_sha: Some(format!("h{number}")),
            ci,
            ci_note: None,
            origin: None,
        });
        h.emit(vec![DeckEvent::WorkUpdated(work)]);
    };
    let watch = async |secs: i64| {
        h.clock.0.fetch_add(secs, Ordering::SeqCst);
        h.service.advance_merge_queue().unwrap();
        h.service.watch_stalls().unwrap();
        let state = h.state().await;
        let open = state.attention.into_iter();
        let told: Vec<_> = open.filter(|a| a.id.0.starts_with("stall:")).collect();
        let of = |kind: &str| {
            let of_kind = told.iter().filter(|a| a.id.0.starts_with(kind));
            of_kind.map(|a| a.ask.clone()).collect::<Vec<_>>()
        };
        (
            of("stall:pr:p:"),
            of("stall:idea:p:"),
            state.pr_reviews.len(),
        )
    };
    // 手で出した別の PR が、CI が通ったまま先に止まっている。上げても読まれないので、次の一手は書かない。
    set(2, 11, PrState::Open, Some(CiState::Passed));
    watch(0).await;
    let (green, idea, _) = watch(3600).await;
    assert!(green.len() == 1 && !green[0].contains("Todo に上げる"));
    assert!(idea.is_empty());

    set(1, STRAY, PrState::Open, None);
    let reason = |repo: ExternalPrRepo| repo.prs.into_iter().find(|p| p.number.0 == STRAY);
    let listed = reason(list(&h).await).unwrap().reason;
    assert!(listed.ends_with("Todo に上げると始まる"), "{listed}");
    for secs in [300, 3300] {
        assert_eq!(watch(secs).await, (green.clone(), vec![], 0));
    }
    let (_, first, _) = watch(300).await;
    assert!(first.len() == 1 && first[0].contains("Todo に上げると始まる"));
    assert_eq!(watch(300).await, (green.clone(), first.clone(), 0));

    // 続きの作業が動いている間に、別の PR も止まった。前の知らせは残し、増えた分だけを知らせる。
    let (other, _other_folder) = with_worker(&h, 2, 73).await;
    let pr = FakeQueuePr {
        head_sha: "h73".into(),
        ..FakeQueuePr::default()
    };
    github.repo.lock().unwrap().prs.insert(73, pr);
    set(2, 73, PrState::Open, Some(CiState::Failed));
    let work = |state: SessionState| {
        let mut worker = session("worker-1", state);
        worker.role = Some(SessionRole::Work);
        worker.ownership = Ownership::Owned(OwnedProcess { pid: 0 });
        worker.cwd = Some(folder.path().display().to_string());
        h.emit(vec![DeckEvent::SessionUpdated(worker)]);
    };
    work(SessionState::Working);
    assert_eq!(watch(300).await, (vec![], first.clone(), 0));
    let (_, both, _) = watch(3600).await;
    assert_eq!(both.len(), 2, "{both:?}");
    assert!(both.contains(&first[0]));
    work(SessionState::Done);
    watch(300).await;
    assert_eq!(watch(3600).await, (vec![], both.clone(), 0));

    // 上げた方だけが閉じて、レビューが始まる。
    adopt(&h, &track.0, "adopt").await;
    let (_, left, reviews) = watch(300).await;
    assert!(left.len() == 1 && left[0].contains("#73"), "{left:?}");
    assert_eq!(reviews, 1);
    adopt(&h, &other.0, "adopt-other").await;
    assert_eq!(watch(300).await.1, Vec::<String>::new());
}

/// Deck の作業セッションのブランチから出た PR は、Track につなぐまで外部 PR。つなげば一覧から消える
/// （読み直しを待たない）。
#[tokio::test]
async fn a_pr_leaves_the_list_as_soon_as_the_gate_lets_it_through() {
    let h = harness();
    let github = with_queue(&h, vec![queue_repo("o", "develop")]);
    let (track, _folder) = with_worker(&h, 1, STRAY).await;
    let numbers =
        |repo: ExternalPrRepo| -> Vec<u32> { repo.prs.iter().map(|pr| pr.number.0).collect() };
    assert_eq!(numbers(list(&h).await), [FORK, STRAY]);

    let link = link_request(TrackItem::Pr(item(STRAY)), "link");
    let _: Track = read(h.post(&format!("/v2/tracks/{track}/links"), &link).await).await;
    let waiting = list(&h).await;
    assert_eq!(numbers(waiting.clone()), [FORK, STRAY]);
    assert!(
        waiting.prs[1].reason.contains("採用の列"),
        "{}",
        waiting.prs[1].reason
    );

    adopt(&h, &track.0, "adopt").await;
    assert_eq!(numbers(list(&h).await), [FORK]);
    assert_eq!(reads(&github), 1);
}

/// 題も作者も、bot・Duet・窓口には出ない。取り込めるのは利用者だけで、fork の PR は利用者でもキューに
/// 入れられない。
#[tokio::test]
async fn agents_never_see_a_fork_pr_and_only_the_user_takes_it_in() {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    // 開いている PR を自動で入れる設定でも、fork の PR は入らない。
    let auto = QueueRepo {
        auto_enqueue: true,
        ..queue_repo("o", "develop")
    };
    let github = with_queue(&h, vec![auto]);
    let _cloud = enable_cloud(&h);
    let token = agent_token(&h, "duet").await;
    let gateway = cloud_router(h.service.clone());
    let shown = String::from_utf8(bytes(h.get(EXTERNAL_PRS_PATH).await).await).unwrap();
    assert!(shown.contains(TITLE) && shown.contains(AUTHOR), "{shown}");
    h.service.advance_merge_queue().unwrap();

    let unseen = |text: &str| {
        for secret in [TITLE, AUTHOR, "patch-1"] {
            assert!(!text.contains(secret), "{secret}: {text}");
        }
    };
    let all = serde_json::json!({});
    unseen(&tool(&app, "project-p", "deck_state", all.clone()).await.1);
    unseen(&tool(&app, "global", "deck_state", all.clone()).await.1);
    let (failed, state) = gateway_tool(&gateway, &token, "deck_state", all).await;
    assert!(!failed, "{state}");
    unseen(&state.to_string());
    // 画面の今の状態にも入れない（bot の道具はここから作る）。
    unseen(&String::from_utf8(bytes(h.get("/v2/state").await).await).unwrap());

    // bot は Track に付けられない（この取得元には PR がないので、確かめられずに断る。fork と分かって
    // 断る試験は `dot.rs`）。
    let links = serde_json::json!({
        "title": "T",
        "links": [{ "kind": "pr", "repo": "o/r", "number": FORK }],
    });
    let (refused, text) = tool(&app, "project-p", "create_track", links).await;
    assert!(refused, "{text}");
    unseen(&text);

    // 利用者は Track につなげる。列は動かず、自動の流れにも入らず、bot には番号しか見えない。
    // 列を進める処理は、最初の1回は今ある節目を覚えるだけなので、つなぐ前に済ませておく。
    h.service.advance_track_progress().unwrap();
    let before = card_of(&h.state().await, 1).track;
    let link = link_request(TrackItem::Pr(item(FORK)), "take-in");
    let linked: Track = read(
        h.post(&format!("/v2/tracks/{}/links", before.id), &link)
            .await,
    )
    .await;
    assert_eq!(linked.links.len(), before.links.len() + 1);
    h.service.advance_track_progress().unwrap();
    assert_eq!(card_of(&h.state().await, 1).track.column, before.column);
    let fork = &list(&h).await.prs[0];
    assert_eq!(
        (fork.number, fork.reason.as_str()),
        (IssueNumber(FORK), "fork から出た PR")
    );
    unseen(
        &tool(&app, "project-p", "deck_state", serde_json::json!({}))
            .await
            .1,
    );

    // キューには入らない。Ready で merge 先が合っていても断る。
    {
        let mut repo = github.repo.lock().unwrap();
        let pr = repo.prs.get_mut(&FORK).unwrap();
        pr.state = PrState::Open;
        pr.base = "develop".into();
    }
    h.service.advance_merge_queue().unwrap();
    assert!(h.state().await.merge_queue.is_empty());
    let enqueue = |number: u32| EnqueuePrRequest {
        project: ProjectId("p".into()),
        pr: item(number),
        idempotency_key: key(&format!("enqueue-{number}")),
    };
    let refused = error(
        h.post("/v2/merge-queue", &enqueue(FORK)).await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert!(refused.message.contains("fork"), "{}", refused.message);
    assert!(github.repo.lock().unwrap().writes.is_empty());
    // fork でない外部 PR は、利用者なら入れられる。
    let entry: MergeQueueEntry = read(h.post("/v2/merge-queue", &enqueue(STRAY)).await).await;
    assert_eq!(entry.state, MergeQueueState::Waiting);
}
