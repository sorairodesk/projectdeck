//! 足す企画の、作業を始める起点の枝（#419）。

use super::removal::register_p_with;
use super::*;

fn with_base(name: &str, target: &str, base: &str) -> Value {
    let mut body = wanted(name, target);
    body["base"] = json!(base);
    body
}

impl Deck {
    async fn check_base(&self, base: &str) -> ProjectCheck {
        let body = json!({"repo": "me/app", "base": base});
        read(self.post(CHECK, &body).await).await
    }

    async fn add_with_base(&self, name: &str, base: &str) -> ProjectRegistry {
        let body = with_base(name, &format!("me/{name}"), base);
        read(self.post(PROJECT_REGISTRY, &body).await).await
    }

    async fn prepare_with(&self, name: &str, base: &str) -> Response {
        let body = json!({"id": name, "base": base});
        self.post(CLONE, &body).await
    }

    fn saved_base(&self) -> Option<Value> {
        self.file().unwrap()["projects"][0].get("base").cloned()
    }
}

/// 既定の枝なら何も保存せず、違う枝なら、あることを確かめて注意を出す。
#[tokio::test]
async fn the_check_tells_what_a_branch_means() {
    let dir = tempfile::tempdir().unwrap();
    let deck = deck(dir.path());
    let check = deck.check_base("develop").await;
    assert_eq!(check.base.as_deref(), Some("develop"));
    assert_eq!(check.refusals, Vec::<String>::new());
    assert!(check.warnings[0].contains("自動で閉じない"), "{check:?}");
    for base in ["main", " "] {
        let check = deck.check_base(base).await;
        assert_eq!((check.base, check.warnings), (None, vec![]));
    }
    let check = deck.check_base("no-such-branch").await;
    assert!(check.refusals[0].contains("枝 no-such-branch がない"));
    let body = json!({"repo": "me/app", "base": "a b"});
    error(deck.post(CHECK, &body).await, ApiErrorKind::Invalid).await;
}

/// 枝も要求の中身の1つ。同じなら何度でも通り、違えば断る。変えるのは、外して足し直すとき。
#[tokio::test]
async fn the_branch_is_part_of_the_request() {
    let dir = tempfile::tempdir().unwrap();
    let deck = deck(dir.path());
    let list = deck.add_with_base("app", "develop").await;
    assert_eq!(list.projects[0].base.as_deref(), Some("develop"));
    let calls = deck.gh.calls();
    deck.add_with_base("app", "develop").await;
    assert_eq!(deck.gh.calls(), calls);
    for body in [
        wanted("app", "me/app"),
        with_base("app", "me/app", "next"),
        with_base("app", "me/app", "main"),
    ] {
        let refusal = deck.refused(&body, ApiErrorKind::Conflict).await;
        assert!(refusal.contains("今は develop"), "{refusal}");
    }
    let _: ProjectRegistry = read(deck.post(REMOVE, &json!({"id": "app"})).await).await;
    let list = deck.add_with_base("app", "next").await;
    assert_eq!(list.projects[0].base.as_deref(), Some("next"));
    let _: ProjectRegistry = read(deck.post(REMOVE, &json!({"id": "app"})).await).await;
    // 既定の枝を選んだ要求は、選ばなかったのと同じ。
    for _ in 0..2 {
        deck.add_with_base("app", "main").await;
        assert_eq!(deck.saved_base(), None);
        deck.added("app", "me/app").await;
    }
}

/// 看板だけで足した企画も、clone を用意するときに枝を決められる。決めたあとは変えない。
#[tokio::test]
async fn a_branch_can_be_chosen_with_the_clone() {
    let dir = tempfile::tempdir().unwrap();
    let deck = deck(dir.path());
    deck.added("app", "me/app").await;
    for base in ["no-such-branch", "a b"] {
        error(deck.prepare_with("app", base).await, ApiErrorKind::Invalid).await;
        assert_eq!(deck.file().unwrap()["projects"][0].get("clone"), None);
    }
    let _: ProjectRegistry = read(deck.prepare_with("app", "main").await).await;
    assert_eq!(deck.saved_base(), None);

    // 確かめている間に、ほかの要求が別の枝に決めていれば断る。既定の枝を選んだ要求も同じ。
    let service = deck.h.service.clone();
    deck.gh.0.lock().unwrap().before_answer = Some(Box::new(move || {
        let request = json!({"id": "app", "base": "develop"});
        let request = serde_json::from_value(request).unwrap();
        service.prepare_project_clone(request).unwrap();
    }));
    let refusal = error(
        deck.prepare_with("app", "main").await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert!(refusal.message.contains("develop に決めて"), "{refusal:?}");
    error(
        deck.prepare_with("app", "next").await,
        ApiErrorKind::Conflict,
    )
    .await;
    let calls = deck.gh.calls();
    for body in [
        json!({"id": "app"}),
        json!({"id": "app", "base": "develop"}),
    ] {
        let list: ProjectRegistry = read(deck.post(CLONE, &body).await).await;
        assert_eq!(list.projects[0].base.as_deref(), Some("develop"));
    }
    assert_eq!(deck.gh.calls(), calls);
}

/// 手で2つのリポジトリを書いた企画では、どちらかの既定と違えば残す。
#[tokio::test]
async fn a_branch_is_kept_when_one_of_the_repositories_needs_it() {
    let dir = tempfile::tempdir().unwrap();
    let deck = deck(dir.path());
    deck.added("app", "me/app").await;
    let mut file = deck.file().unwrap();
    let repos = file["projects"][0]["repos"].as_array_mut().unwrap();
    repos.push(json!({"owner": "me", "name": "lib"}));
    fs::write(dir.path().join(FILE), file.to_string()).unwrap();
    deck.gh.change(|found| {
        if found["name"] == "lib" {
            found["defaultBranchRef"] = json!({"name": "develop"});
        }
    });
    let _: ProjectRegistry = read(deck.prepare_with("app", "develop").await).await;
    assert_eq!(deck.saved_base(), Some(json!("develop")));
}

fn git(place: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(place)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().into()
}

/// 選んだ枝から作業の枝を切り、PR の向き先と、変更の比べ先もその枝にする。
#[tokio::test]
async fn work_starts_from_the_chosen_branch() {
    let h = harness_full(MemoryStore::default(), None, true, None, devices());
    let dir = tempfile::tempdir().unwrap();
    let origin = dir.path().join("origin");
    fs::create_dir(&origin).unwrap();
    git(&origin, &["init", "-q", "-b", "main"]);
    for branch in ["main", "develop", "next"] {
        git(&origin, &["switch", "-q", "-C", branch]);
        git(&origin, &["commit", "-q", "--allow-empty", "-m", branch]);
    }
    // 作業の枝と同じ名前のタグがあっても、向き先は決まる。
    git(&origin, &["tag", "feature/first-task"]);
    git(&origin, &["switch", "-q", "main"]);
    let root = dir.path().join("worktrees");
    let place = root.join(".clones/o/r");
    let cloned = [origin.to_str().unwrap(), place.to_str().unwrap()];
    git(dir.path(), &["clone", "-q", cloned[0], cloned[1]]);

    let saved = json!({"projects": [{
        "id": "p", "name": "P", "added_at": "2026-12-22T07:00:00Z", "clone": true,
        "base": "next", "repos": [{"owner": "O", "name": "r"}],
    }]});
    fs::write(dir.path().join(FILE), saved.to_string()).unwrap();
    let rules = RepoRules {
        runner: Arc::new(Gh::default()),
        accounts: GhAccounts::default(),
        identities: GhIdentities::default(),
        exclude_names: Vec::new(),
        exclude_dirs: Vec::new(),
    };
    let settings = clone_settings(dir.path(), &[]);
    let registry = Registry::open(dir.path(), Vec::new(), settings, rules);
    let clones = registry.clones();
    h.service.enable_project_registry(registry).unwrap();
    let base = Workspaces {
        worktree_root: root.clone(),
        repos: Default::default(),
        chat_root: dir.path().join("chat"),
        shell: Shell::Local,
        gh_accounts: GhAccounts::default(),
        bases: Default::default(),
    };
    let try_resolve = |issue: u32, title: &str| {
        let hint = WorkHint {
            title: Some(title),
            pr: None,
            guarded: &[],
        };
        let target = BindingTarget::Work(work_ref(issue));
        clones.resolve(&base, SessionRole::Work, &target, hint)
    };
    let resolve = |issue: u32, title: &str| try_resolve(issue, title).unwrap();
    let folder = resolve(1, "First task");
    assert_eq!(git(&folder, &["log", "-1", "--format=%s"]), "next");
    let aim = "branch.feature/first-task.gh-merge-base";
    assert_eq!(git(&folder, &["config", aim]), "next");
    // 利用者が変えた向き先は、続きを始めても戻さない。
    git(&folder, &["config", aim, "main"]);
    resolve(1, "First task");
    assert_eq!(git(&folder, &["config", aim]), "main");

    let places = deck_service::DiffPlaces {
        roots: vec![root],
        bases: Default::default(),
    };
    h.service.enable_session_diff(places).unwrap();
    let mut work = start_request(SessionRole::Work, "k");
    work.target = BindingTarget::Work(work_ref(1));
    h.service.poll_works().unwrap();
    let started: SessionResponse = read(h.post("/v2/sessions", &work).await).await;
    let id = started.session.id;
    let mut idle = session(&id.0, SessionState::Idle);
    idle.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    idle.role = Some(SessionRole::Work);
    idle.cwd = Some(folder.display().to_string());
    h.emit(vec![DeckEvent::SessionUpdated(idle)]);
    let diff: SessionDiff = read(h.get(&format!("/v2/sessions/{id}/diff")).await).await;
    assert_eq!(diff.base.as_deref(), Some("origin/next"));

    // 選んだ枝がなくなっていれば、別の枝からは始めずに断る。もうある作業は続けられる（#1610）。
    git(&origin, &["branch", "-q", "-D", "next"]);
    git(&place, &["fetch", "-q", "--prune"]);
    let refusal = try_resolve(2, "Second task").unwrap_err();
    assert!(refusal.contains("枝 next が GitHub にない"), "{refusal}");
    assert_eq!(
        git(&place, &["branch", "--list", "feature/second-task"]),
        ""
    );
    assert_eq!(resolve(1, "First task"), folder);
}

/// 選んだ枝はほかの端末に渡していないので、設定のファイルに clone があっても、サービスの PC で始める。
#[tokio::test]
async fn work_with_a_chosen_branch_stays_on_the_service_pc() {
    for (fields, stays) in [(json!({}), false), (json!({"base": "next"}), true)] {
        let h = harness_full(MemoryStore::default(), None, true, None, devices());
        h.service.poll_works().unwrap();
        let dir = tempfile::tempdir().unwrap();
        register_p_with(&h, dir.path(), &["o/r"], &fields);
        let on = SetDeviceAvailableRequest { available: true };
        let _: Device = read(h.post("/v2/devices/macbook/available", &on).await).await;
        let mut work = start_request(SessionRole::Work, "w1");
        work.target = BindingTarget::Work(work_ref(1));
        let _: SessionResponse = read(h.post("/v2/sessions", &work).await).await;
        assert_eq!(h.launched()[0].remote.is_none(), stays);
    }
}
