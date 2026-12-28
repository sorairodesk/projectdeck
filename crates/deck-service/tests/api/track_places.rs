//! Track の場所（`GET /v2/track-places`、#488）：作業の worktree・ブランチ・PR をまとめて引く。

use std::path::Path;

use crate::common::*;

fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

/// サービスの PC（`server`）に、`o/r` の clone と worktree の置き場所を持つ Deck。
struct Places {
    h: Harness,
    _dir: tempfile::TempDir,
    clone: PathBuf,
    work: PathBuf,
}

fn places() -> Places {
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let (clone, work) = (base.join("clone"), base.join("work"));
    std::fs::create_dir(&clone).unwrap();
    std::fs::create_dir(&work).unwrap();
    git(&clone, &["init", "-q", "-b", "develop"]);
    std::fs::write(clone.join("a.rs"), "fn a() {}\n").unwrap();
    git(&clone, &["add", "."]);
    git(&clone, &["commit", "-q", "-m", "base"]);
    // 設定の書き方（大文字・小文字）が作業のリポジトリと違っても、同じリポジトリと分かる。
    git(
        &clone,
        &["remote", "add", "origin", "https://github.com/O/R.git"],
    );
    let h = harness_full(MemoryStore::default(), None, true, None, devices());
    h.service.poll_works().unwrap();
    h.service
        .enable_session_diff(deck_service::DiffPlaces {
            roots: vec![work.clone(), clone.clone()],
            bases: Default::default(),
        })
        .unwrap();
    Places {
        h,
        _dir: dir,
        clone,
        work,
    }
}

impl Places {
    fn worktree(&self, name: &str, branch: &str) -> PathBuf {
        let path = self.work.join(name);
        git(
            &self.clone,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                branch,
                path.to_str().unwrap(),
            ],
        );
        path
    }

    /// origin に `branch` がある（push した）ことにする。
    fn pushed(&self, branch: &str) {
        git(
            &self.clone,
            &[
                "update-ref",
                &format!("refs/remotes/origin/{branch}"),
                "HEAD",
            ],
        );
    }

    /// `track` に紐づいた、`host` の `cwd` で動いた Deck のセッション。前のものより1分あとに始める。
    async fn session(
        &self,
        track: &TrackId,
        role: SessionRole,
        host: &str,
        cwd: &str,
        k: &str,
    ) -> SessionId {
        self.h.advance(60);
        let id = self.h.start(role, k).await.session.id;
        let mut seen = session(&id.0, SessionState::Done);
        seen.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
        seen.role = Some(role);
        seen.host = HostId(host.into());
        seen.cwd = Some(cwd.into());
        self.h.emit(vec![
            DeckEvent::SessionUpdated(seen),
            DeckEvent::BindingAdded(WorkBinding {
                target: BindingTarget::Track(track.clone()),
                session: id.clone(),
            }),
        ]);
        id
    }

    async fn work_session(&self, track: &TrackId, cwd: &Path, k: &str) -> SessionId {
        let cwd = cwd.to_str().unwrap();
        self.session(track, SessionRole::Work, "server", cwd, k)
            .await
    }

    /// `issue` の作業の PR `number` を取得し、`track` につなぐ。
    async fn pull_request(
        &self,
        track: &TrackId,
        (issue, number): (u32, u32),
        state: PrState,
        branch: &str,
        from_fork: bool,
    ) {
        let mut work = work_summary(issue, Column::Todo);
        work.pr = Some(PrRef {
            number,
            url: format!("https://github.com/o/r/pull/{number}"),
            origin: Some(PrOrigin {
                author: "o".into(),
                head_branch: branch.into(),
                cross_repository: from_fork,
            }),
            ..pr(state)
        });
        self.h.emit(vec![DeckEvent::WorkUpdated(work)]);
        let link = link_request(TrackItem::Pr(item(number)), &format!("pr{number}"));
        let _: Track = read(
            self.h
                .post(&format!("/v2/tracks/{track}/links"), &link)
                .await,
        )
        .await;
    }

    async fn list(&self, query: &str) -> TrackPlacesList {
        read(self.h.get(&format!("{TRACK_PLACES_PATH}{query}")).await).await
    }

    async fn track(&self, issue: u32) -> TrackId {
        card_of(&self.h.state().await, issue).track.id
    }
}

fn repo() -> Option<RepoRef> {
    Some(work_ref(1).repo)
}

fn branch(name: &str, push: BranchPush) -> TrackBranch {
    TrackBranch {
        repo: repo(),
        name: name.into(),
        push,
        url: (push == BranchPush::Pushed).then(|| format!("https://github.com/o/r/tree/{name}")),
    }
}

/// 1つの作業に worktree とブランチが2つずつある（崩れた）Track も、全部を1回の要求で返す。
#[tokio::test]
async fn every_worktree_branch_and_pr_of_a_project_comes_in_one_answer() {
    let p = places();
    let (first, second) = (p.track(1).await, p.track(2).await);
    let one = p.worktree("one", "feature/one");
    let two = p.worktree("two", "feature/two");
    let other = p.worktree("other", "feature/other");
    p.pushed("feature/one");
    let old = p.work_session(&first, &one, "k1").await;
    let retry = p.work_session(&first, &two, "k2").await;
    // 同じ worktree の別のセッションは、中のフォルダで動いていても1つにまとめる。
    std::fs::create_dir(one.join("src")).unwrap();
    let again = p.work_session(&first, &one.join("src"), "k3").await;
    let lone = p.work_session(&second, &other, "k4").await;
    p.pull_request(&first, (1, 7), PrState::Draft, "feature/pr", false)
        .await;

    let list = p.list("?project=p").await;
    let worktree = |path: &Path, branch: &str, sessions: &[&SessionId]| TrackWorktree {
        host: HostId("server".into()),
        host_name: None,
        path: path.to_str().unwrap().into(),
        state: WorktreeState::Present,
        repo: repo(),
        branch: Some(branch.into()),
        main: false,
        sessions: sessions.iter().map(|id| (*id).clone()).collect(),
    };
    let of = |id: &TrackId| {
        list.items
            .iter()
            .find(|places| &places.track == id)
            .unwrap()
            .clone()
    };
    let found = of(&first);
    assert_eq!(found.project, ProjectId("p".into()));
    assert_eq!(
        found.worktrees,
        [
            worktree(&one, "feature/one", &[&again, &old]),
            worktree(&two, "feature/two", &[&retry]),
        ]
    );
    assert_eq!(
        found.branches,
        [
            branch("feature/one", BranchPush::Pushed),
            branch("feature/two", BranchPush::NotPushed),
            branch("feature/pr", BranchPush::Pushed),
        ]
    );
    assert_eq!(
        found.prs,
        [TrackPullRequest {
            repo: repo().unwrap(),
            number: IssueNumber(7),
            url: "https://github.com/o/r/pull/7".into(),
            state: Some(PrState::Draft),
            branch: Some("feature/pr".into()),
            from_fork: false,
        }]
    );
    assert_eq!(
        of(&second).worktrees,
        [worktree(&other, "feature/other", &[&lone])]
    );

    assert_eq!(p.list("").await.items, list.items);
    // 作業フォルダにした中のフォルダだけが消えても、worktree は残っている。
    std::fs::remove_dir(one.join("src")).unwrap();
    assert_eq!(p.list("").await.items, list.items);
    assert_eq!(
        p.list(&format!("?track={second}")).await.items,
        [of(&second)]
    );
    assert!(p.list("?project=nope").await.items.is_empty());
    error(
        p.h.get(&format!("{TRACK_PLACES_PATH}?track=nope")).await,
        ApiErrorKind::NotFound,
    )
    .await;
}

/// 片付いた worktree、別の端末の worktree、Deck の clone のものでないフォルダ、detached HEAD を見分ける。
/// 会話用のセッションの作業フォルダは場所に数えない。
#[tokio::test]
async fn worktrees_that_cannot_be_opened_here_say_why() {
    let p = places();
    let track = p.track(1).await;
    let detached = p.worktree("detached", "feature/detached");
    git(&detached, &["switch", "-q", "--detach"]);
    let pruned = p.worktree("pruned", "feature/pruned");
    let left = p.worktree("left", "feature/left");
    let stray = p.work.join("stray");
    std::fs::create_dir(&stray).unwrap();
    p.work_session(&track, &detached, "k1").await;
    p.work_session(&track, &pruned, "k2").await;
    // 置き場所を symlink で指していても、git の記録（実体のパス）と突き合わせる。
    let link = p.work.with_file_name("link");
    std::os::unix::fs::symlink(&p.work, &link).unwrap();
    p.work_session(&track, &link.join("left"), "k3").await;
    p.work_session(&track, &stray, "k4").await;
    p.session(&track, SessionRole::Work, "macbook", "/Users/user/wt", "k5")
        .await;
    // 設定から消えた端末。同じパスがサービスの PC にあっても、そこにあるとは言わない。
    p.session(
        &track,
        SessionRole::Work,
        "old-mac",
        detached.to_str().unwrap(),
        "k6",
    )
    .await;
    p.session(&track, SessionRole::Chat, "server", "/tmp", "k7")
        .await;
    // worktree の中にある、別のリポジトリ。外側の worktree のブランチを付けない。
    let vendor = detached.join("vendor");
    std::fs::create_dir(&vendor).unwrap();
    git(&vendor, &["init", "-q", "-b", "main"]);
    p.work_session(&track, &vendor, "k8").await;
    // clone の本体。ほかの作業もブランチを切り替えるので、この Track のブランチには数えない。
    p.work_session(&track, &p.clone, "k9").await;
    let path = |path: &Path| path.to_str().unwrap().to_owned();
    git(&p.clone, &["worktree", "remove", "--force", &path(&pruned)]);
    // フォルダだけを消した worktree は、git がまだブランチを覚えている。
    std::fs::remove_dir_all(&left).unwrap();

    let places = p.list(&format!("?track={track}")).await.items.remove(0);
    let seen: Vec<_> = places
        .worktrees
        .iter()
        .map(|w| {
            (
                w.path.clone(),
                w.state,
                w.host_name.as_deref(),
                w.branch.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            (
                path(&p.clone),
                WorktreeState::Present,
                None,
                Some("develop")
            ),
            (path(&vendor), WorktreeState::Unread, None, None),
            (path(&detached), WorktreeState::Remote, None, None),
            (
                "/Users/user/wt".into(),
                WorktreeState::Remote,
                Some("MacBook"),
                None
            ),
            (path(&stray), WorktreeState::Unread, None, None),
            (
                path(&left),
                WorktreeState::Removed,
                None,
                Some("feature/left")
            ),
            (path(&pruned), WorktreeState::Removed, None, None),
            (path(&detached), WorktreeState::Present, None, None),
        ]
    );
    let main: Vec<_> = places.worktrees.iter().filter(|w| w.main).collect();
    assert_eq!(main.len(), 1);
    assert_eq!(main[0].path, path(&p.clone));
    assert_eq!(
        places.branches,
        [branch("feature/left", BranchPush::NotPushed)]
    );
}

/// clone の origin が作業の Issue のリポジトリと違えば、Issue の方を名乗り、push 済みとは言わない（リンクも
/// 出さない）。
#[tokio::test]
async fn a_clone_pointing_elsewhere_does_not_choose_the_link() {
    let p = places();
    let track = p.track(1).await;
    let one = p.worktree("one", "feature/one");
    p.pushed("feature/one");
    let id = p.work_session(&track, &one, "k1").await;
    p.h.emit(vec![DeckEvent::BindingAdded(WorkBinding {
        target: BindingTarget::Work(work_ref(1)),
        session: id,
    })]);
    let query = format!("?track={track}");
    let places = p.list(&query).await.items.remove(0);
    assert_eq!(places.branches, [branch("feature/one", BranchPush::Pushed)]);
    git(
        &p.clone,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/else/where.git",
        ],
    );
    let places = p.list(&query).await.items.remove(0);
    assert_eq!(places.worktrees[0].repo, repo());
    assert_eq!(
        places.branches,
        [branch("feature/one", BranchPush::Unknown)]
    );
}

/// merge した PR のブランチは、手元の clone が見ていなければ「分からない」。fork の PR のブランチは、
/// このリポジトリのブランチとして出さない。
#[tokio::test]
async fn pull_request_branches_link_only_where_they_are() {
    let p = places();
    let track = p.track(2).await;
    p.pull_request(&track, (2, 8), PrState::Merged, "feature/done", false)
        .await;
    p.pull_request(&track, (3, 6), PrState::Open, "patch-1", true)
        .await;
    let query = format!("?track={track}");
    let places = p.list(&query).await.items.remove(0);
    let prs: Vec<_> = places
        .prs
        .iter()
        .map(|pr| (pr.number.0, pr.state, pr.from_fork))
        .collect();
    assert_eq!(
        prs,
        [
            (6, Some(PrState::Open), true),
            (8, Some(PrState::Merged), false)
        ],
        "開いている PR を先に"
    );
    assert_eq!(
        places.branches,
        [branch("feature/done", BranchPush::Unknown)]
    );

    p.pushed("feature/done");
    let places = p.list(&query).await.items.remove(0);
    assert_eq!(
        places.branches,
        [branch("feature/done", BranchPush::Pushed)]
    );
}
