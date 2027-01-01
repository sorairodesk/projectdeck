//! 足した企画の手元の clone（#419）。clone を作る git の動きは `src/clones/tests.rs` で見るので、ここでは
//! フォルダを手で置いて、できたことにする。

use super::removal::{register, register_p_with, register_with_config};
use super::*;
use crate::limit_move::finished;
use crate::start_queue::{
    ROOMY, badge, monitor, one_slot, open_queue, put_on_mac, put_state, start, started_session,
    starts, track_id,
};

/// `target` の clone が、できたことにする。
fn put_clone(dir: &Path, target: &str) -> PathBuf {
    let path = dir.join("worktrees/.clones").join(target);
    fs::create_dir_all(&path).unwrap();
    path
}

fn with_clone(name: &str, target: &str) -> Value {
    let mut body = wanted(name, target);
    body["clone"] = json!(true);
    body
}

fn state_of(list: &ProjectRegistry, name: &str) -> Option<ProjectCloneState> {
    let own = list.projects.iter().find(|project| project.id == id(name));
    own.unwrap().clone.as_ref().map(|clone| clone.state)
}

impl Deck {
    async fn add_with_clone(&self, name: &str, target: &str) -> ProjectRegistry {
        let body = with_clone(name, target);
        read(self.post(PROJECT_REGISTRY, &body).await).await
    }

    async fn prepare(&self, name: &str) -> Response {
        self.post(CLONE, &json!({"id": name})).await
    }

    /// 企画 `name` の #1 の作業を、画面から始める。
    async fn start_first(&self, name: &str, key: &str) -> Response {
        let works = self.state().await.works.into_iter().map(|w| w.work);
        let work = works.into_iter().find(|work| work.project == id(name));
        let target = BindingTarget::Work(work.unwrap());
        let body = json!({"role": "work", "target": target, "idempotency_key": key});
        self.post("/v2/sessions", &body).await
    }
}

/// clone ができるまでは「途中」と断り、できたら起動し直さずに始められる。
#[tokio::test]
async fn work_starts_once_the_clone_is_there() {
    let dir = tempfile::tempdir().unwrap();
    let deck = deck(dir.path());
    let list = deck.add_with_clone("app", "Me/app").await;
    assert_eq!(state_of(&list, "app"), Some(ProjectCloneState::Queued));
    assert!(!list.projects[0].startable);
    assert_eq!(deck.file().unwrap()["projects"][0]["clone"], true);
    deck.fetch();
    let refusal = error(deck.start_first("app", "1").await, ApiErrorKind::Conflict).await;
    assert!(refusal.message.contains("用意している途中"), "{refusal:?}");
    assert_eq!(deck.h.launched().len(), 0);

    let place = put_clone(dir.path(), "me/app");
    let list = deck.list().await;
    let clone = list.projects[0].clone.clone().unwrap();
    assert_eq!(clone.state, ProjectCloneState::Ready);
    assert_eq!(clone.path.as_deref(), place.to_str());
    assert!(list.projects[0].startable);
    let _: SessionResponse = read(deck.start_first("app", "2").await).await;
    assert_eq!(deck.h.launched().len(), 1);
}

/// 看板だけの企画も、あとから用意できる。何度頼んでもよい。
#[tokio::test]
async fn a_board_only_project_can_get_a_clone_later() {
    let dir = tempfile::tempdir().unwrap();
    let deck = deck(dir.path());
    let list = deck.added("app", "me/app").await;
    assert_eq!(state_of(&list, "app"), None);
    deck.fetch();
    let refusal = error(deck.start_first("app", "1").await, ApiErrorKind::Conflict).await;
    assert!(
        refusal.message.contains("clone を用意していない"),
        "{refusal:?}"
    );

    for _ in 0..2 {
        let list: ProjectRegistry = read(deck.prepare("app").await).await;
        assert_eq!(state_of(&list, "app"), Some(ProjectCloneState::Queued));
    }
    put_clone(dir.path(), "me/app");
    let list: ProjectRegistry = read(deck.prepare("app").await).await;
    assert_eq!(state_of(&list, "app"), Some(ProjectCloneState::Ready));
    // 設定のファイルの企画と、知らない企画には用意しない。
    for name in ["p", "nope"] {
        error(deck.prepare(name).await, ApiErrorKind::Invalid).await;
    }
    // 起動し直しても、印は残る。設定のファイルの企画は、clone の場所がなくても、この確かめでは断らない。
    drop(deck);
    let setup = Setup {
        cloned: vec![],
        ..Setup::default()
    };
    let again = deck_with(dir.path(), setup);
    let _: SessionResponse = read(again.start_first("p", "p").await).await;
    let state = state_of(&again.list().await, "app");
    assert_eq!(state, Some(ProjectCloneState::Ready));
}

/// 同じ中身なら何度送ってもよく、clone の印だけが違えば断る。
#[tokio::test]
async fn the_clone_choice_is_part_of_the_request() {
    let dir = tempfile::tempdir().unwrap();
    let deck = deck(dir.path());
    for _ in 0..2 {
        let list = deck.add_with_clone("app", "me/app").await;
        assert_eq!(state_of(&list, "app"), Some(ProjectCloneState::Queued));
    }
    let without = wanted("app", "me/app");
    let refusal = deck.refused(&without, ApiErrorKind::Conflict).await;
    assert!(refusal.contains("用意する口"));
    deck.added("board", "me/board").await;
    let with = with_clone("board", "me/board");
    let refusal = deck.refused(&with, ApiErrorKind::Conflict).await;
    assert!(refusal.contains("用意する口"));
}

/// フォルダの名前にできないリポジトリは、看板だけなら足せる。
#[tokio::test]
async fn a_repository_that_cannot_be_a_folder_is_board_only() {
    let dir = tempfile::tempdir().unwrap();
    let deck = deck(dir.path());
    let check = deck.check("me/.github").await;
    assert_eq!(check.refusals, Vec::<String>::new());
    assert!(check.warnings.iter().any(|w| w.contains("看板だけ")));
    let body = with_clone("dots", "me/.github");
    deck.refused(&body, ApiErrorKind::Invalid).await;
    assert_eq!(
        state_of(&deck.added("dots", "me/.github").await, "dots"),
        None
    );
    error(deck.prepare("dots").await, ApiErrorKind::Invalid).await;
    assert_eq!(deck.file().unwrap()["projects"][0].get("clone"), None);
}

/// 設定のファイルに clone の場所があれば、それを使う。同じ企画を設定のファイルに書くと、Deck の clone の場所を示す。
#[tokio::test]
async fn a_configured_clone_is_used_instead() {
    let dir = tempfile::tempdir().unwrap();
    let setup = Setup {
        cloned: vec!["o/r", "Me/App"],
        ..Setup::default()
    };
    let deck = deck_with(dir.path(), setup);
    let list = deck.add_with_clone("app", "me/app").await;
    assert_eq!(state_of(&list, "app"), None);
    assert!(list.projects[0].startable);
    drop(deck);

    let place = put_clone(dir.path(), "me/app");
    for (cloned, shown) in [(vec![], place.to_str()), (vec!["me/app"], None)] {
        let setup = Setup {
            config: vec![("app", "me/app")],
            cloned,
            ..Setup::default()
        };
        let list = deck_with(dir.path(), setup).list().await;
        assert!(list.unused[0].config_wins);
        assert_eq!(list.unused[0].clone_path.as_deref(), shown);
    }
}

/// 外すと、まだ始めていない用意をやめる。できた clone は残り、足し直すと使う。
#[tokio::test]
async fn removing_keeps_a_finished_clone() {
    let dir = tempfile::tempdir().unwrap();
    let deck = deck(dir.path());
    deck.add_with_clone("app", "me/app").await;
    let remove = json!({"id": "app"});
    let list: ProjectRegistry = read(deck.post(REMOVE, &remove).await).await;
    assert_eq!(state_of(&list, "app"), Some(ProjectCloneState::Missing));
    let place = put_clone(dir.path(), "me/app");
    let removed = &deck.list().await.projects[0];
    assert_eq!(
        removed.clone.as_ref().unwrap().path.as_deref(),
        place.to_str()
    );
    assert!(!removed.startable);
    let list = deck.add_with_clone("app", "me/app").await;
    assert_eq!(state_of(&list, "app"), Some(ProjectCloneState::Ready));
    // 足し直すときに用意しないことにすれば、残っていても使わない。
    let _: ProjectRegistry = read(deck.post(REMOVE, &remove).await).await;
    assert!(!deck.added("app", "me/app").await.projects[0].startable);
}

/// 作業フォルダの部品には、ある clone だけを足す。外した企画の分も入れ、設定のファイルの場所は変えない。
#[tokio::test]
async fn work_folders_are_made_from_the_current_clones() {
    let dir = tempfile::tempdir().unwrap();
    let saved = json!({"projects": [
        {"id": "used", "name": "u", "clone": true, "repos": [{"owner": "Me", "name": "used"}],
         "added_at": "2026-12-22T07:00:00Z"},
        {"id": "board", "name": "b", "repos": [{"owner": "me", "name": "board"}],
         "added_at": "2026-12-22T07:00:00Z"},
        {"id": "gone", "name": "g", "clone": true, "repos": [{"owner": "me", "name": "gone"}],
         "added_at": "2026-12-22T07:00:00Z", "removed_at": "2026-12-23T07:00:00Z"},
    ]});
    fs::write(dir.path().join(FILE), saved.to_string()).unwrap();
    let project = |name: &str, target: &str| ProjectConfig {
        id: id(name),
        name: name.into(),
        column: Column::Todo,
        priority: None,
        tags: vec![],
        repos: vec![repo(target)],
        board: None,
    };
    let config = vec![project("p", "o/r"), project("q", "o/forgot")];
    let rules = RepoRules {
        runner: Arc::new(Gh::default()),
        accounts: GhAccounts::default(),
        identities: GhIdentities::default(),
        exclude_names: Vec::new(),
        exclude_dirs: Vec::new(),
    };
    let registry = Registry::open(
        dir.path(),
        config,
        clone_settings(dir.path(), &["o/r"]),
        rules,
    );
    let clones = registry.clones();
    let root = dir.path().join("worktrees");
    let configured = dir.path().join("configured/o/r");
    let base = Workspaces {
        worktree_root: root.clone(),
        repos: [("o/r".to_string(), configured.clone())].into(),
        chat_root: dir.path().join("chat"),
        shell: Shell::Local,
        gh_accounts: GhAccounts::default(),
        bases: Default::default(),
    };
    let repos = || clones.workspaces(&base).repos;
    assert_eq!(repos(), base.repos);
    for target in ["me/board", "me/gone", "o/forgot", "o/r"] {
        put_clone(dir.path(), target);
    }
    // 本物の git で、`origin` の既定の枝から作業の枝ができるまでを見る。
    let origin = dir.path().join("origin");
    let place = root.join(".clones/me/used");
    let script = "set -e; git init -q -b main \"$1\"; cd \"$1\"; \
        git -c user.name=t -c user.email=t@example.com commit -q --allow-empty -m first; \
        git clone -q \"$1\" \"$2\"";
    let made = std::process::Command::new("sh")
        .args(["-c", script, "sh"])
        .args([&origin, &place])
        .status();
    assert!(made.unwrap().success());
    let expected = [
        ("Me/used", place),
        ("me/gone", root.join(".clones/me/gone")),
        ("o/forgot", root.join(".clones/o/forgot")),
        ("o/r", configured),
    ];
    let expected = expected.map(|(name, path)| (name.to_string(), path));
    assert_eq!(repos(), expected.into());
    let target = BindingTarget::Work(WorkRef {
        project: id("used"),
        repo: repo("Me/used"),
        issue: IssueNumber(1),
    });
    let hint = WorkHint {
        title: Some("First task"),
        pr: None,
        guarded: &[],
    };
    let workspaces = clones.workspaces(&base);
    let folder = workspaces
        .resolve(SessionRole::Work, &target, hint)
        .unwrap();
    assert_eq!(folder, root.join("me/used/issue-1"));
    let head = fs::read_to_string(root.join(".clones/me/used/.git/worktrees/issue-1/HEAD"));
    assert_eq!(head.unwrap().trim(), "ref: refs/heads/feature/first-task");
}

/// 端末 `macbook` を、開発に使えるようにした Deck。
async fn with_free_device() -> Harness {
    let h = harness_full(MemoryStore::default(), None, true, None, devices());
    h.service.poll_works().unwrap();
    let on = SetDeviceAvailableRequest { available: true };
    let _: Device = read(h.post("/v2/devices/macbook/available", &on).await).await;
    h
}

/// 端末に「開発に使える」の印が立っていても、作業はサービスの PC に置く。別の端末を選んでいれば断る。
#[tokio::test]
async fn work_stays_on_the_pc_that_has_the_clone() {
    for cloned in [vec!["o/r"], vec![]] {
        let deck_clone = cloned.is_empty();
        let h = harness_full(MemoryStore::default(), None, true, None, devices());
        h.service.poll_works().unwrap();
        let dir = tempfile::tempdir().unwrap();
        register_p_with(&h, dir.path(), &cloned, &json!({"clone": true}));
        put_clone(dir.path(), "o/r");
        let on = SetDeviceAvailableRequest { available: true };
        let _: Device = read(h.post("/v2/devices/macbook/available", &on).await).await;
        let mut work = start_request(SessionRole::Work, "w1");
        work.target = BindingTarget::Work(work_ref(1));
        let _: SessionResponse = read(h.post("/v2/sessions", &work).await).await;
        assert_eq!(h.launched()[0].remote.is_none(), deck_clone);
        if !deck_clone {
            continue;
        }
        let mac = HostId("macbook".into());
        for (n, hosts) in [
            json!({"work": {"kind": "device", "data": mac}}),
            json!({"work": {"kind": "auto"}, "data": {"kind": "device", "data": mac}}),
        ]
        .into_iter()
        .enumerate()
        {
            let hosts: SetProjectHostsRequest = serde_json::from_value(hosts).unwrap();
            h.service.set_project_hosts(&id("p"), hosts).unwrap();
            work.idempotency_key = key(&format!("chosen-{n}"));
            work.target = BindingTarget::Work(work_ref(2));
            let refusal = error(h.post("/v2/sessions", &work).await, ApiErrorKind::Conflict).await;
            assert!(
                refusal.message.contains("サービスの PC を選ぶ"),
                "{refusal:?}"
            );
        }
        assert_eq!(h.launched().len(), 1);
    }
}

/// clone が別の端末にだけある企画は、clone がないものとして扱い、その端末でも始めない。一覧の `startable` と合う（#2168）。
#[tokio::test]
async fn a_clone_only_on_a_device_does_not_count() {
    let h = with_free_device().await;
    let dir = tempfile::tempdir().unwrap();
    register_p_with(&h, dir.path(), &[], &json!({}));
    let mut work = start_request(SessionRole::Work, "w1");
    work.target = BindingTarget::Work(work_ref(1));
    let refusal = error(h.post("/v2/sessions", &work).await, ApiErrorKind::Conflict).await;
    assert!(
        refusal.message.contains("手元の clone を用意していない"),
        "{refusal:?}"
    );
    let startable = h.service.project_registry(None).unwrap().projects[0].startable;
    assert_eq!((startable, h.launched().len()), (false, 0));
}

/// 設定のファイルに移して `repos` を書き忘れた企画の作業は、端末が空いていても、サービスの PC の Deck の clone から
/// 始める。端末を選んであれば、そちらで始める（#2168）。
#[tokio::test]
async fn a_moved_project_without_repos_uses_the_clone_on_the_pc() {
    for (cloned, chosen, on_device) in [
        (true, false, false),
        (true, true, true),
        // Deck の clone がなければ、今までどおり空きで決める。
        (false, false, true),
    ] {
        let h = with_free_device().await;
        let dir = tempfile::tempdir().unwrap();
        let entry = json!({"projects": [{
            "id": "p", "name": "P", "added_at": "2026-12-22T07:00:00Z", "clone": true,
            "repos": [{"owner": "o", "name": "r"}],
        }]});
        fs::write(dir.path().join(FILE), entry.to_string()).unwrap();
        if cloned {
            put_clone(dir.path(), "o/r");
        }
        register_with_config(&h, dir.path(), &[], vec![configured("p", "o/r")]);
        if chosen {
            let hosts = json!({"work": {"kind": "device", "data": "macbook"}});
            let hosts: SetProjectHostsRequest = serde_json::from_value(hosts).unwrap();
            h.service.set_project_hosts(&id("p"), hosts).unwrap();
        }
        let mut work = start_request(SessionRole::Work, "w1");
        work.target = BindingTarget::Work(work_ref(1));
        let _: SessionResponse = read(h.post("/v2/sessions", &work).await).await;
        assert_eq!(h.launched()[0].remote.is_some(), on_device);
    }
}

/// 設定のファイルに移した企画でも、最後に端末で動かした作業は、作業フォルダのあるその端末で続ける（#2168）。
#[tokio::test]
async fn work_done_on_a_device_goes_back_there() {
    let h = with_free_device().await;
    let mut work = start_request(SessionRole::Work, "before");
    work.target = BindingTarget::Work(work_ref(1));
    let _: SessionResponse = read(h.post("/v2/sessions", &work).await).await;
    let dir = tempfile::tempdir().unwrap();
    let entry = json!({"projects": []});
    fs::write(dir.path().join(FILE), entry.to_string()).unwrap();
    put_clone(dir.path(), "o/r");
    register_with_config(&h, dir.path(), &[], vec![configured("p", "o/r")]);
    for (issue, on_device) in [(1, true), (2, false)] {
        work.idempotency_key = key(&format!("after-{issue}"));
        work.target = BindingTarget::Work(work_ref(issue));
        let _: SessionResponse = read(h.post("/v2/sessions", &work).await).await;
        let last = h.launched().pop().unwrap();
        assert_eq!(last.remote.is_some(), on_device, "#{issue}");
    }
}

/// サービスの PC が埋まっていれば、空いている端末があっても待つ。
#[tokio::test]
async fn work_waits_for_the_pc_that_has_the_clone() {
    let list = devices().limiting([(HostId("server".into()), 1)].into());
    let (h, bot) = open_queue(list).await;
    monitor(&h, ROOMY);
    let dir = tempfile::tempdir().unwrap();
    register_p_with(&h, dir.path(), &[], &json!({"clone": true}));
    put_clone(dir.path(), "o/r");
    let first = started_session(&start(&h, &bot, 1).await);
    put_state(&h, &first, SessionState::Working);
    let on = SetDeviceAvailableRequest { available: true };
    let _: Device = read(h.post("/v2/devices/macbook/available", &on).await).await;
    assert_eq!(start(&h, &bot, 2).await["status"], "waiting");
    h.service.start_ready_tracks().unwrap();
    assert!(starts(&h, "#2 を実装する").is_empty());
}

/// 順番待ちは、clone を用意している間は続き、できたら始まる。用意しない企画では待ちをやめる。
#[tokio::test]
async fn a_waiting_start_outlives_the_preparation() {
    for clone in [true, false] {
        let (h, bot) = one_slot(None).await;
        let dir = tempfile::tempdir().unwrap();
        let first = started_session(&start(&h, &bot, 1).await);
        put_state(&h, &first, SessionState::Working);
        assert_eq!(start(&h, &bot, 2).await["status"], "waiting");
        register_p_with(&h, dir.path(), &[], &json!({"clone": clone}));
        put_state(&h, &first, SessionState::Idle);
        // 端末のフォルダと違い、何度断られてもやめない。
        for _ in 0..8 {
            h.service.start_ready_tracks().unwrap();
            h.advance(130);
        }
        let label = badge(&h, 2).await;
        assert_eq!(
            label.is_some_and(|label| label.contains("作業フォルダ")),
            clone
        );
        put_clone(dir.path(), "o/r");
        h.service.start_ready_tracks().unwrap();
        assert_eq!(starts(&h, "#2 を実装する").len(), usize::from(clone));
    }
}

/// clone がないまま順番を待つ頼みも、許しがなくなれば利用者に聞く。
#[tokio::test]
async fn a_waiting_start_without_a_clone_is_still_asked_about() {
    let (h, bot) = one_slot(None).await;
    let first = started_session(&start(&h, &bot, 1).await);
    put_state(&h, &first, SessionState::Working);
    assert_eq!(start(&h, &bot, 2).await["status"], "waiting");
    let dir = tempfile::tempdir().unwrap();
    register_p_with(&h, dir.path(), &[], &json!({}));
    let manual = ApprovalMode::Manual;
    set_mode(&h, DotWriteKind::StartSession, manual, "manual").await;
    h.service.start_ready_tracks().unwrap();
    let open = h.state().await.attention.into_iter();
    let asks = open.filter(|item| item.id.0.starts_with("start-wait:"));
    assert_eq!(asks.count(), 1);
}

/// 自動の開始は、clone ができるまで失敗を残さずに待ち、できた次の回に始まる。
#[tokio::test]
async fn an_automatic_start_waits_for_the_clone() {
    let dir = tempfile::tempdir().unwrap();
    let deck = deck(dir.path());
    deck.add_with_clone("app", "me/app").await;
    deck.bot("app").await;
    deck.refactor_in_todo().await;
    for ready in [false, true] {
        if ready {
            put_clone(dir.path(), "me/app");
        }
        deck.h.service.start_ready_tracks().unwrap();
        let auto = deck.track("app", 1).await.auto_start.unwrap();
        assert_eq!(auto.started.is_some(), ready);
        assert_eq!(deck.h.launched().len(), usize::from(ready));
    }
}

/// 用意に失敗したら、わけを添えて断り、順番待ちもやめて頼んだ bot に知らせる。
#[tokio::test]
async fn a_failed_preparation_ends_the_wait() {
    let (h, bot) = one_slot(None).await;
    let first = started_session(&start(&h, &bot, 1).await);
    put_state(&h, &first, SessionState::Working);
    assert_eq!(start(&h, &bot, 2).await["status"], "waiting");
    let dir = tempfile::tempdir().unwrap();
    // 置き場所にファイルがあるので、`git` も `gh` も呼ばずに失敗する。
    fs::create_dir_all(dir.path().join("worktrees")).unwrap();
    fs::write(dir.path().join("worktrees/.clones"), "").unwrap();
    register_p_with(&h, dir.path(), &[], &json!({"clone": true}));
    h.service.begin_clones();
    let clone = settled(&h).await;
    assert_eq!(clone.state, ProjectCloneState::Failed);
    assert!(clone.reason.is_some());
    put_state(&h, &first, SessionState::Idle);
    h.service.start_ready_tracks().unwrap();
    assert_eq!(badge(&h, 2).await, None);
    fs::remove_file(dir.path().join("worktrees/.clones")).unwrap();
    put_clone(dir.path(), "o/r");
    h.service.start_ready_tracks().unwrap();
    assert!(starts(&h, "#2 を実装する").is_empty());
}

/// Track の失敗の回数の記録。1回も数えていなければ、ファイルがない。
fn counted(h: &Harness) -> bool {
    h.home.path().join("track-attempts.json").exists()
}

/// bot が #1 の作業を始めようとして返った断り。
async fn refused_first(h: &Harness, bot: &Router) -> String {
    let args = json!({"track": track_id(h, 1).await, "prompt": "#1 を実装する"});
    let (failed, text) = tool(bot, "project-p", "start_track_session", args).await;
    assert!(failed, "{text}");
    text
}

/// clone が未作成・順番待ちの間は、bot の開始を断り、Track の失敗に数えない。
#[tokio::test]
async fn a_start_before_the_clone_is_made_is_not_a_failure() {
    let (h, bot) = one_slot(None).await;
    let dir = tempfile::tempdir().unwrap();
    register_p_with(&h, dir.path(), &[], &json!({"clone": true}));
    for expected in [ProjectCloneState::Missing, ProjectCloneState::Queued] {
        if expected == ProjectCloneState::Queued {
            // `begin_clones` を呼んでいないので、順番待ちのまま進まない。
            let request = CloneProjectRequest {
                id: id("p"),
                base: None,
            };
            h.service.prepare_project_clone(request).unwrap();
        }
        let list = h.service.project_registry(None).unwrap();
        let clone = list.projects[0].clone.clone().unwrap();
        assert_eq!(clone.state, expected);
        let text = refused_first(&h, &bot).await;
        assert!(text.contains("用意している途中"), "{text}");
        assert!(!counted(&h), "{expected:?}");
    }
    assert!(starts(&h, "#1 を実装する").is_empty());
}

/// 種類のない失敗の clone で断られても数えず、そのあと clone ができれば bot が始められる。
#[tokio::test]
async fn a_bot_starts_once_a_failed_clone_is_ready() {
    let (h, bot) = one_slot(None).await;
    let dir = tempfile::tempdir().unwrap();
    // 置き場所にファイルがあるので、`git` も `gh` も呼ばずに失敗する。
    let root = dir.path().join("worktrees/.clones");
    fs::create_dir_all(dir.path().join("worktrees")).unwrap();
    fs::write(&root, "").unwrap();
    register_p_with(&h, dir.path(), &[], &json!({"clone": true}));
    h.service.begin_clones();
    assert_eq!(settled(&h).await.state, ProjectCloneState::Failed);

    let text = refused_first(&h, &bot).await;
    assert!(text.contains("用意できなかった"), "{text}");
    assert!(!counted(&h));

    // フォルダを置いてから用意を頼むので、`git` も `gh` も呼ばない。
    fs::remove_file(&root).unwrap();
    put_clone(dir.path(), "o/r");
    let request = CloneProjectRequest {
        id: id("p"),
        base: None,
    };
    let list = h.service.prepare_project_clone(request).unwrap();
    let clone = list.projects[0].clone.clone().unwrap();
    assert_eq!(
        (clone.state, clone.reason),
        (ProjectCloneState::Ready, None)
    );
    started_session(&start(&h, &bot, 1).await);
    assert_eq!(starts(&h, "#1 を実装する").len(), 1);
    assert!(!counted(&h));
}

/// 企画 `p` の clone の用意が終わるまで待つ。
async fn settled(h: &Harness) -> ProjectClone {
    for _ in 0..500 {
        let list = h.service.project_registry(None).unwrap();
        let clone = list.projects[0].clone.clone().unwrap();
        use ProjectCloneState::{Cloning, Queued};
        if !matches!(clone.state, Queued | Cloning) {
            return clone;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("用意が終わらない");
}

/// 動いている間になくなった clone は、次の更新で用意し直す。
#[tokio::test]
async fn a_lost_clone_is_prepared_again() {
    let h = harness();
    let dir = tempfile::tempdir().unwrap();
    register_p_with(&h, dir.path(), &[], &json!({"clone": true}));
    put_clone(dir.path(), "o/r");
    h.service.begin_clones();
    assert_eq!(settled(&h).await.state, ProjectCloneState::Ready);
    fs::remove_dir_all(dir.path().join("worktrees/.clones")).unwrap();
    assert_eq!(settled(&h).await.state, ProjectCloneState::Missing);
    // `git` と `gh` を呼ぶ前に失敗させて、始めたことを見る。
    fs::write(dir.path().join("worktrees/.clones"), "").unwrap();
    h.service.refresh_clones();
    assert_eq!(settled(&h).await.state, ProjectCloneState::Failed);
}

/// 用意が抜けていれば（ファイルを書いたあとで落ちたなど）、同じ要求で始まる。外した企画をもう一度外しても、同じ
/// リポジトリを使う別の企画の用意はやめない。
#[tokio::test]
async fn repeated_requests_leave_the_right_clone_waiting() {
    let dir = tempfile::tempdir().unwrap();
    let entry = |name: &str, removed_at: Value| {
        json!({"id": name, "name": name, "clone": true, "removed_at": removed_at,
            "added_at": "2026-12-22T07:00:00Z", "repos": [{"owner": "me", "name": "app"}]})
    };
    let saved = [
        entry("old", json!("2026-12-23T07:00:00Z")),
        entry("app", Value::Null),
    ];
    fs::write(
        dir.path().join(FILE),
        json!({"projects": saved}).to_string(),
    )
    .unwrap();
    let deck = deck(dir.path());
    let missing = Some(ProjectCloneState::Missing);
    assert_eq!(state_of(&deck.list().await, "app"), missing);
    let list = deck.add_with_clone("app", "me/app").await;
    assert_eq!(state_of(&list, "app"), Some(ProjectCloneState::Queued));
    let list: ProjectRegistry = read(deck.post(REMOVE, &json!({"id": "old"})).await).await;
    assert_eq!(state_of(&list, "app"), Some(ProjectCloneState::Queued));
}

const MESSAGES: &str = "/v2/coordinators/project-p/messages";

/// 企画 `p`（`o/<name>`）の bot が起きていて、返事を終えた Deck。
async fn with_bot(name: &str) -> (Harness, SessionId) {
    let (h, _) = one_slot(Some(100_000)).await;
    h.works.lock().unwrap().projects[0].repos = vec![repo(&format!("o/{name}"))];
    h.service.poll_works().unwrap();
    let sent = h.say(MESSAGES, "はじめ", "1").await;
    h.emit(vec![finished(&sent.session, "1", false)]);
    h.owned_state(&sent.session, SessionState::Idle, SessionRole::Coordinator);
    assert_eq!(read_dirs(&h), [Vec::<PathBuf>::new()]);
    (h, sent.session)
}

/// bot を起こすたびに渡した、読むフォルダ。
fn read_dirs(h: &Harness) -> Vec<Vec<PathBuf>> {
    let specs = h.launched().into_iter();
    let bots = specs.filter(|spec| spec.role == SessionRole::Coordinator);
    bots.map(|spec| spec.add_dirs).collect()
}

/// bot のプロセスを止めた回数。
fn closed(h: &Harness, bot: &SessionId) -> usize {
    let calls = h.runtime.calls().into_iter();
    let own = |call: &RuntimeCall| matches!(call, RuntimeCall::Close(id) if id == bot);
    calls.filter(own).count()
}

/// 企画の bot は、できた clone を読める。前から起きていれば、プロセスを1回だけ止め、次に送るときに渡し直す。
#[tokio::test]
async fn the_bot_reads_the_clone_from_its_next_turn() {
    // 出さないと決めた名前のものは渡さない。
    for name in ["R", "company"] {
        let (h, bot) = with_bot(name).await;
        let dir = tempfile::tempdir().unwrap();
        let fields = json!({"clone": true, "repos": [{"owner": "O", "name": name}]});
        register_p_with(&h, dir.path(), &[], &fields);
        let prepare = || {
            let request = CloneProjectRequest {
                id: id("p"),
                base: None,
            };
            h.service.prepare_project_clone(request).unwrap()
        };
        prepare();
        let place = put_clone(dir.path(), &format!("o/{name}"));
        h.service.begin_clones();
        assert_eq!(settled(&h).await.state, ProjectCloneState::Ready);
        // 返事の直後は止めず、次の回にする。用意の口をもう一度呼んでも、止めるのは1回だけ。
        let mut seen = Vec::new();
        for _ in 0..200 {
            h.service.tick_coordinators();
            seen.push(closed(&h, &bot));
            prepare();
            h.advance(60);
            if seen.len() > 3 && seen[seen.len() - 3] == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!((seen[0], seen.last()), (0, Some(&1)), "{seen:?}");
        h.say(MESSAGES, "つぎ", "2").await;
        let shown = (name != "company").then_some(place).into_iter().collect();
        assert_eq!(read_dirs(&h), [vec![], shown], "{name}");
    }
}

/// `projects.json` を読めない間に起きた企画の bot も、ファイルを直すと、前からある clone を読める（#2164）。
#[tokio::test]
async fn the_bot_reads_the_clone_after_the_file_is_fixed() {
    let (h, bot) = with_bot("r").await;
    let dir = tempfile::tempdir().unwrap();
    let place = put_clone(dir.path(), "o/r");
    fs::write(dir.path().join(FILE), "{").unwrap();
    register(&h, dir.path(), &[]);
    let saved = json!({"projects": [{
        "id": "p", "name": "P", "added_at": "2026-12-22T07:00:00Z", "clone": true,
        "repos": [{"owner": "o", "name": "r"}],
    }]});
    fs::write(dir.path().join(FILE), saved.to_string()).unwrap();
    h.service.poll_works().unwrap();
    for _ in 0..5 {
        h.service.tick_coordinators();
        h.advance(60);
    }
    assert_eq!(closed(&h, &bot), 1);
    h.say(MESSAGES, "つぎ", "2").await;
    assert_eq!(read_dirs(&h), [vec![], vec![place]]);
}

/// 看板だけの企画で、前に用意した clone を使い始めたときも読ませる。ほかの企画の clone は、企画の bot には渡さず、
/// 企画をまたぐ bot にだけ渡す。
#[tokio::test]
async fn a_project_bot_reads_only_its_own_clone() {
    let (h, bot) = with_bot("r").await;
    let dir = tempfile::tempdir().unwrap();
    let entry = |name: &str, target: &str, clone: bool| {
        let target = repo(target);
        json!({"id": name, "name": name, "clone": clone, "added_at": "2026-12-22T07:00:00Z",
            "repos": [{"owner": target.owner, "name": target.name}]})
    };
    let saved = [entry("p", "o/r", false), entry("other", "me/secret", true)];
    fs::write(
        dir.path().join(FILE),
        json!({"projects": saved}).to_string(),
    )
    .unwrap();
    let rules = RepoRules {
        runner: Arc::new(Gh::default()),
        accounts: GhAccounts::default(),
        identities: GhIdentities::default(),
        exclude_names: Vec::new(),
        exclude_dirs: Vec::new(),
    };
    let clones = clone_settings(dir.path(), &[]);
    let registry = Registry::open(dir.path(), Vec::new(), clones, rules);
    h.service.enable_project_registry(registry).unwrap();
    let (own, other) = (
        put_clone(dir.path(), "o/r"),
        put_clone(dir.path(), "me/secret"),
    );
    let request = CloneProjectRequest {
        id: id("p"),
        base: None,
    };
    h.service.prepare_project_clone(request).unwrap();
    h.advance(60);
    h.service.tick_coordinators();
    assert_eq!(closed(&h, &bot), 1);
    h.say(MESSAGES, "つぎ", "2").await;
    assert_eq!(read_dirs(&h), [vec![], vec![own.clone()]]);
    h.say("/v2/coordinators/global/messages", "全体", "3").await;
    assert_eq!(read_dirs(&h).pop(), Some(vec![own, other]));
}

/// 用意できている企画に用意の口を何度呼んでも、起きている bot は止めない。
#[tokio::test]
async fn asking_again_does_not_stop_the_bot() {
    let (h, bot) = with_bot("r").await;
    let dir = tempfile::tempdir().unwrap();
    register_p_with(&h, dir.path(), &[], &json!({"clone": true}));
    put_clone(dir.path(), "o/r");
    for _ in 0..3 {
        let request = CloneProjectRequest {
            id: id("p"),
            base: None,
        };
        h.service.prepare_project_clone(request).unwrap();
        h.advance(60);
        h.service.tick_coordinators();
    }
    assert_eq!(closed(&h, &bot), 0);
}

/// 手で2つのリポジトリを書いた企画で、片方の clone だけができていても、もう片方の自動の開始は失敗にせずに待つ。
#[tokio::test]
async fn an_automatic_start_waits_for_its_own_repository() {
    let dir = tempfile::tempdir().unwrap();
    let deck = deck(dir.path());
    deck.add_with_clone("app", "me/app").await;
    let mut file = deck.file().unwrap();
    let repos = file["projects"][0]["repos"].as_array_mut().unwrap();
    repos.push(json!({"owner": "me", "name": "lib"}));
    fs::write(dir.path().join(FILE), file.to_string()).unwrap();
    let _: ProjectRegistry = read(deck.prepare("app").await).await;
    put_clone(dir.path(), "me/lib");
    deck.bot("app").await;
    deck.refactor_in_todo().await;
    for _ in 0..6 {
        deck.h.service.start_ready_tracks().unwrap();
        deck.h.advance(130);
    }
    let auto = deck.track("app", 1).await.auto_start.unwrap();
    assert!(auto.started.is_none(), "{auto:?}");
    put_clone(dir.path(), "me/app");
    deck.h.service.start_ready_tracks().unwrap();
    assert_eq!(deck.h.launched().len(), 1);
}

/// 開発に使える端末 `ids` と、作業を始める bot。
async fn free_devices(ids: &[&str]) -> (Harness, Router) {
    let device = |id: &&str| DeviceSettings {
        id: HostId((*id).into()),
        name: (*id).into(),
        kind: DeviceKind::Mac,
        remote: Some(RemoteDevice {
            ssh: format!("user@{id}"),
            keys: SshKeys::default(),
            program: "/Users/user/.local/bin/claude".into(),
            workspaces: Arc::new(|_, _, _| Ok(PathBuf::from("/Users/user/wt"))),
        }),
        mounts: Vec::new(),
    };
    let list = Devices::in_memory(ids.iter().map(device).collect());
    let (h, bot) = open_queue(list.serving(HostId("server".into()), Vec::new())).await;
    for id in ids {
        let on = SetDeviceAvailableRequest { available: true };
        let path = format!("/v2/devices/{id}/available");
        let _: Device = read(h.post(&path, &on).await).await;
    }
    (h, bot)
}

/// 企画 `p` を、サービスの PC の Deck の clone で始めるものにする。`moved` なら設定のファイルに移したもの、でなければ
/// 画面から足したもの。
fn use_clone(h: &Harness, dir: &Path, moved: bool) {
    put_clone(dir, "o/r");
    if moved {
        fs::write(dir.join(FILE), json!({"projects": []}).to_string()).unwrap();
        register_with_config(h, dir, &[], vec![configured("p", "o/r")]);
    } else {
        register_p_with(h, dir, &[], &json!({"clone": true}));
    }
}

/// `host` の既定のログインの枠が切れ、`secs` 秒後に戻る。
fn login_is_out(h: &Harness, host: &str, secs: i64) {
    let limit = crate::limit_move::limit(h, deck_agent::RateLimitKind::Session, secs);
    let host = HostId(host.into());
    h.service.note_claude_account_limit(None, &host, limit);
}

/// Deck の clone で始める作業は、サービスの PC の枠が切れていて端末に枠があっても、端末に替えずに枠の戻りを待つ
/// （#1823・#2168）。
#[tokio::test]
async fn work_from_the_clone_waits_for_the_limit_on_the_pc() {
    for moved in [true, false] {
        for by_auto in [false, true] {
            let case = format!("設定に移した: {moved}、自動: {by_auto}");
            let (h, bot) = free_devices(&["macbook"]).await;
            let dir = tempfile::tempdir().unwrap();
            use_clone(&h, dir.path(), moved);
            login_is_out(&h, "server", 3_600);
            if by_auto {
                crate::start_cap::auto(&h, 1, "#1 を実装する").await;
            } else {
                let held = start(&h, &bot, 1).await;
                assert_eq!(held["status"], "waiting", "{case}: {held}");
                assert_eq!(held["reason"], "usage", "{case}: {held}");
            }
            for _ in 0..20 {
                h.service.start_ready_tracks().unwrap();
                let label = badge(&h, 1).await.unwrap();
                assert!(label.contains("利用枠の戻り待ち"), "{case}: {label}");
                h.advance(60);
            }
            assert_eq!(h.launched().len(), 0, "{case}");
            h.advance(3_660 - 20 * 60);
            h.service.start_ready_tracks().unwrap();
            let ran = starts(&h, "#1 を実装する");
            assert_eq!((ran.len(), ran[0].remote.is_none()), (1, true), "{case}");
        }
    }
}

/// 前に動かした端末の枠が切れていれば、Deck の clone のあるサービスの PC で始める。clone のないほかの端末は、空いて
/// いても先に試さない（#1823）。
#[tokio::test]
async fn work_leaves_a_limited_device_for_the_pc_that_has_the_clone() {
    for ids in [&["macbook"][..], &["macbook", "spare"]] {
        let (h, bot) = free_devices(ids).await;
        let before = started_session(&start(&h, &bot, 1).await);
        assert!(h.launched()[0].remote.is_some());
        put_on_mac(&h, &before, SessionState::Done);
        let dir = tempfile::tempdir().unwrap();
        use_clone(&h, dir.path(), true);
        login_is_out(&h, "macbook", 3_600);
        started_session(&start(&h, &bot, 1).await);
        let ran = h.launched();
        assert_eq!((ran.len(), ran[1].remote.is_none()), (2, true), "{ids:?}");
    }
}
