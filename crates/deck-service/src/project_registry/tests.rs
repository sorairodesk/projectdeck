use std::os::unix::fs::PermissionsExt;

use serde_json::json;

use super::*;

fn at(text: &str) -> Timestamp {
    Timestamp::parse_rfc3339(text).unwrap()
}

fn now() -> Timestamp {
    at("2026-12-24T09:00:00Z")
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

fn config(name: &str, repos: &[&str]) -> ProjectConfig {
    ProjectConfig {
        id: id(name),
        name: name.into(),
        column: Column::Todo,
        priority: None,
        tags: Vec::new(),
        repos: repos.iter().map(|text| repo(text)).collect(),
        board: None,
    }
}

fn resumes(target: &str) -> Result<Place, Refusal> {
    Ok(Place::Resume(repo(target)))
}

fn stored(name: &str, repos: &[&str]) -> ProjectSummary {
    ProjectSummary {
        id: id(name),
        name: name.into(),
        column: Column::InProgress,
        active: true,
        icon_version: None,
        priority: None,
        tags: Vec::new(),
        kinds: Vec::new(),
        tone: None,
        hue: None,
        repos: repos.iter().map(|text| repo(text)).collect(),
        updated_at: None,
    }
}

/// ファイルの1件。`change` で欄を足すか変える。
fn item(id: &str, repo: &str, change: Value) -> Value {
    let (owner, name) = repo.split_once('/').unwrap();
    let mut item = json!({
        "id": id, "name": id, "repos": [{"owner": owner, "name": name}],
        "added_at": "2026-12-22T07:00:00Z", "removed_at": null,
    });
    for (key, value) in change.as_object().unwrap() {
        item[key] = value.clone();
    }
    item
}

fn saved(items: Vec<Value>) -> Saved {
    serde_json::from_value(json!({ "projects": items })).unwrap()
}

fn removed() -> Value {
    json!({"removed_at": "2026-12-23T00:00:00Z"})
}

fn ids<'a>(entries: &[&'a Entry]) -> Vec<&'a str> {
    entries.iter().map(|entry| entry.id.0.as_str()).collect()
}

/// [`Around`] に貸す値の持ち主。
#[derive(Default)]
struct World {
    config: Vec<ProjectConfig>,
    saved: Saved,
    stored: Vec<ProjectSummary>,
    with_tracks: Vec<ProjectId>,
    /// 前の名前と、その Track が残っている企画。
    renamed: Option<(RepoRef, Vec<ProjectId>)>,
    accounts: GhAccounts,
    identities: GhIdentities,
    exclude_names: Vec<String>,
    exclude_dirs: Vec<PathBuf>,
    default_claude: bool,
    shared_bot: bool,
}

impl World {
    fn around(&self) -> Around<'_> {
        Around {
            config: &self.config,
            saved: &self.saved,
            stored: &self.stored,
            with_tracks: &self.with_tracks,
            renamed: self
                .renamed
                .as_ref()
                .map(|(from, with_tracks)| Renamed { from, with_tracks }),
            accounts: &self.accounts,
            identities: &self.identities,
            exclude_names: &self.exclude_names,
            exclude_dirs: &self.exclude_dirs,
            default_claude: self.default_claude,
            shared_bot: self.shared_bot,
        }
    }

    fn place(&self, name: &str, target: &str) -> Result<Place, Refusal> {
        place(&id(name), name, &repo(target), &self.around())
    }

    fn refused(&self, name: &str, target: &str) -> (RefusalKind, String) {
        let refusal = self.place(name, target).unwrap_err();
        (refusal.kind, refusal.message)
    }

    fn review(&self, change: impl FnOnce(&mut RepoFacts)) -> (Vec<Refusal>, Vec<String>) {
        let mut facts = facts();
        change(&mut facts);
        review(&facts, Some("Deck"), &self.around())
    }
}

/// 確かめた結果の、1か所だけを変える。
type Change = fn(&mut RepoFacts);

fn facts() -> RepoFacts {
    RepoFacts {
        login: "deck".into(),
        repo: repo("me/app"),
        private: false,
        archived: false,
        empty: false,
        issues_enabled: true,
        can_push: true,
        size_kib: Some(1),
        default_branch: Some("main".into()),
        has_base: false,
        issues: 999,
        pull_requests: 999,
        starts_by_itself: Vec::new(),
    }
}

#[test]
fn unknown_fields_and_unreadable_items_survive_a_write() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(PROJECTS_FILE);
    let before = json!({
        "later": {"a": 1},
        "projects": [
            item("a", "me/a", json!({
                "base": "develop", "clone": true, "color": "red",
                "repos": [{"owner": "me", "name": "a", "branch": "x"}],
            })),
            {"id": "b", "shape": "from the future"},
            "そもそも企画でない",
            item("-bad", "me/c", json!({})),
        ],
    });
    fs::write(&path, before.to_string()).unwrap();
    // 前に落ちたときの書きかけがあっても書ける。
    fs::write(path.with_extension("json.tmp"), "{").unwrap();
    let mut saved = read(&path).unwrap();
    assert_eq!(ids(&saved.resolve(&[]).active), ["a"]);
    saved.put(&id("d"), "D", &repo("me/d"), false, None, now());
    saved.remove(&id("a"), &[], now()).unwrap();
    write(&path, &saved).unwrap();

    let after: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let mut expected = before;
    expected["projects"][0]["removed_at"] = json!("2026-12-24T09:00:00Z");
    expected["projects"].as_array_mut().unwrap().push(json!({
        "id": "d", "name": "D", "repos": [{"owner": "me", "name": "d"}],
        "added_at": "2026-12-24T09:00:00Z", "removed_at": null,
    }));
    assert_eq!(after, expected);
    let mode = fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    // 書きかけは残らない。
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn a_broken_file_is_an_error_and_a_missing_one_is_empty() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(PROJECTS_FILE);
    assert_eq!(read(&path).unwrap(), Saved::default());
    for broken in ["{", "[]", r#"{"projects": 1}"#] {
        fs::write(&path, broken).unwrap();
        assert!(read(&path).is_err(), "{broken}");
    }
}

#[test]
fn resolve_sorts_items_and_the_config_file_wins() {
    let saved = saved(vec![
        item("a", "me/a", json!({})),
        // 同じ ID の2つ目と、同じリポジトリの2つ目。
        item("A", "me/a2", json!({})),
        item("a3", "ME/A", json!({})),
        // 設定のファイルと同じ ID、同じリポジトリ。
        item("conf", "me/x", json!({})),
        item("other", "me/conf", json!({})),
        item("gone", "me/gone", removed()),
        item("gone", "me/gone", json!({})),
        // 設定のファイルに戻した企画は、外した企画と数えない。
        item("conf2", "me/conf2", removed()),
        // 形の合わない件。
        item("n", "me/n", json!({"name": " "})),
        item("m", "me/m", json!({"repos": []})),
        item("o", "me/..", json!({})),
        json!({"id": "p"}),
    ]);
    let file = [config("Conf", &["me/conf"]), config("conf2", &["me/conf2"])];
    let resolved = saved.resolve(&file);
    assert_eq!(ids(&resolved.active), ["a"]);
    assert_eq!(ids(&resolved.removed), ["gone"]);
    let unused: Vec<_> = resolved
        .unused
        .iter()
        .map(|item| (item.id.as_str(), item.kind))
        .collect();
    use UnusedKind::*;
    assert_eq!(
        unused,
        [
            ("A", Repeated),
            ("a3", Repeated),
            ("conf", ConfigWins),
            ("other", ConfigWins),
            ("gone", Repeated),
            ("conf2", ConfigWins),
            ("n", Broken),
            ("m", Broken),
            ("o", Broken),
            ("p", Broken),
        ]
    );
    // ID を変えて設定のファイルへ移すと Track が前の ID に残るので、そろえ方を案内する。
    assert!(resolved.unused[3].reason.contains("ID を「other」に"));
    // 何が読めないかを出す。
    assert!(resolved.unused[9].reason.contains("name"));

    let catalog = saved.catalog(&file);
    let names: Vec<_> = catalog.projects().iter().map(|p| p.id.0.as_str()).collect();
    assert_eq!(names, ["Conf", "conf2", "a"]);
    assert_eq!(catalog.projects()[0], file[0]);
    assert_eq!(catalog.projects()[2].repos, [repo("me/a")]);
}

#[test]
fn a_removed_project_comes_back_with_its_own_record() {
    let change = json!({"color": "red", "repos": [
        {"owner": "me", "name": "b"}, {"owner": "me", "name": "a", "branch": "x"},
    ]});
    let mut saved = saved(vec![item("a", "me/a", change)]);
    let first = at("2026-12-23T00:00:00Z");
    saved.remove(&id("a"), &[], first).unwrap();
    // もう外してあれば、時刻は変えない。
    saved.remove(&id("a"), &[], now()).unwrap();
    saved.remove(&id("b"), &[], now()).unwrap_err();
    assert_eq!(saved.resolve(&[]).removed[0].removed_at, Some(first));
    assert!(saved.catalog(&[]).projects().is_empty());

    let world = World {
        saved: saved.clone(),
        ..World::default()
    };
    // GitHub の書き方が違っても、前の書き方のまま続ける。
    let Ok(Place::Resume(former)) = world.place("a", "Me/A") else {
        panic!("続きになる");
    };
    saved.put(&id("a"), "新しい名前", &former, false, None, now());
    let resolved = saved.resolve(&[]);
    let [entry] = resolved.active[..] else {
        panic!("{resolved:?}");
    };
    assert_eq!(entry.name, "新しい名前");
    assert_eq!(entry.added_at, at("2026-12-22T07:00:00Z"));
    // 選んだリポジトリだけになる。
    assert_eq!(entry.repos().collect::<Vec<_>>(), [repo("me/a")]);
    assert_eq!(entry.repos[0].extra["branch"], "x");
    assert_eq!(entry.extra["color"], "red");
}

#[test]
fn names_and_repositories_are_read_strictly() {
    assert_eq!(clean_name("  Deck の企画 ").unwrap(), "Deck の企画");
    assert!(clean_name(&"あ".repeat(80)).is_ok());
    for bad in ["", "  ", "a\nb", &"あ".repeat(81)] {
        assert!(clean_name(bad).is_err(), "{bad:?}");
    }
    for good in [
        "me/app.rs",
        " https://github.com/me/app.rs ",
        "https://github.com/me/app.rs/",
        "https://github.com/me/app.rs.git",
        "github.com/me/app.rs",
    ] {
        assert_eq!(parse_repo(good).unwrap(), repo("me/app.rs"), "{good}");
    }
    assert!(parse_repo("name_company/.github").is_ok());
    let long = format!("me/{}", "a".repeat(101));
    for bad in [
        "app",
        "me/",
        "/app",
        "me/..",
        "-me/app",
        "me/-app",
        "me/app/issues",
        "me/a pp",
        "https://example.com/me/app",
        "git@github.com:me/app",
        "me.x/app",
        long.as_str(),
    ] {
        assert!(parse_repo(bad).is_err(), "{bad}");
    }
}

#[test]
fn a_new_project_needs_an_unused_id_and_repository() {
    let world = World {
        config: vec![config("Conf", &["me/conf"])],
        saved: saved(vec![
            item("a", "me/a", json!({})),
            json!({"id": "Broken", "shape": "?"}),
            // リポジトリが重なって使わない件。
            item("twice", "me/a", json!({})),
            item("lost", "me/conf", json!({})),
        ]),
        stored: vec![stored("Conf", &["me/conf"]), stored("a", &["me/a"])],
        ..World::default()
    };
    assert_eq!(world.place("new-1", "me/new"), Ok(Place::New));
    // 同じ要求の再送。ID の大文字と小文字が違えば、同じ要求とみなさない。
    let shouted = place(&id("A"), "a", &repo("me/a"), &world.around());
    assert_eq!(shouted.unwrap_err().kind, RefusalKind::Conflict);
    assert_eq!(world.place("a", "ME/a"), Ok(Place::Already));
    let renamed = place(&id("a"), "別の名前", &repo("me/a"), &world.around());
    assert_eq!(renamed.unwrap_err().kind, RefusalKind::Conflict);
    for (name, target, part) in [
        ("conf", "me/new", "「Conf」は設定のファイル"),
        ("new", "ME/conf", "企画「Conf」にある"),
        ("a", "me/new", "「a」は、名前かリポジトリの違う"),
        ("A", "me/a", "「a」は、名前かリポジトリの違う"),
        ("new", "me/a", "企画「a」にある"),
        ("broken", "me/new", "使えない件"),
        ("twice", "me/new", "使っていない同じ ID「twice」"),
        ("Twice", "me/new", "使っていない同じ ID「twice」"),
        ("lost", "me/new", "使っていない同じ ID「lost」"),
    ] {
        let (kind, message) = world.refused(name, target);
        assert_eq!(kind, RefusalKind::Conflict, "{name} {target}");
        assert!(message.contains(part), "{message}");
    }
    let long = "a".repeat(64);
    for bad in ["New", "a_b", "a.b", "-a", "", "..", long.as_str()] {
        assert_eq!(
            world.refused(bad, "me/new").0,
            RefusalKind::Invalid,
            "{bad}"
        );
    }
    assert!(world.place(&long[1..], "me/new").is_ok());
}

#[test]
fn a_former_project_continues_only_under_its_own_id() {
    let world = World {
        config: vec![config("used", &["me/used"])],
        saved: saved(vec![
            item("gone", "me/gone", removed()),
            item("back", "me/back", removed()),
        ]),
        stored: vec![
            stored("gone", &["me/gone"]),
            // 設定のファイルから消した企画。画面の決まりに合わない ID も、続けるときは使える。
            stored("Old_1", &["me/old", "me/old2"]),
        ],
        ..World::default()
    };
    assert_eq!(world.place("gone", "me/gone"), resumes("me/gone"));
    // 前の書き方のまま続ける。
    assert_eq!(world.place("Old_1", "Me/OLD2"), resumes("me/old2"));
    // DB にまだ記録がなくても、外した件があれば続きになる。
    assert_eq!(world.place("back", "me/back"), resumes("me/back"));
    // Track が1つもなければ、別の ID でも足せる。
    assert_eq!(world.place("fresh", "me/gone"), Ok(Place::New));
    for (name, target, part) in [
        ("old_1", "me/old", "「Old_1」と、大文字"),
        ("Gone", "me/gone", "「gone」と、大文字"),
        ("gone", "me/new", "別のリポジトリ"),
        ("Old_1", "me/new", "別のリポジトリ"),
    ] {
        let (kind, message) = world.refused(name, target);
        assert_eq!(kind, RefusalKind::Conflict, "{name} {target}");
        assert!(message.contains(part), "{message}");
    }
}

#[test]
fn tracks_left_under_another_id_point_back_to_it() {
    let left = |with_tracks: &[&str]| World {
        config: vec![config("used", &["me/used"])],
        saved: saved(vec![item("gone", "me/app", removed())]),
        stored: vec![
            stored("used", &["me/used"]),
            stored("gone", &["me/app"]),
            stored("moved", &["me/other"]),
        ],
        with_tracks: with_tracks.iter().map(|name| id(name)).collect(),
        ..World::default()
    };
    let (kind, message) = left(&["gone"]).refused("new", "me/app");
    assert_eq!(kind, RefusalKind::Conflict);
    assert!(message.contains("ID を「gone」にすると続き"), "{message}");
    assert_eq!(left(&["gone"]).place("gone", "me/app"), resumes("me/app"));
    // 使っている企画の ID と、このリポジトリを今は持たない企画の ID では足せないので、設定のファイルを案内する。
    for former in ["used", "moved"] {
        let (_, message) = left(&[former]).refused("new", "me/app");
        assert!(message.contains("設定のファイルに ID"), "{message}");
    }
    // 続けられる企画があれば、そちらを案内する。
    let (_, message) = left(&["used", "gone"]).refused("new", "me/app");
    assert!(message.contains("ID を「gone」にすると続き"), "{message}");
    // 2つの企画に Track が残っていても、そのどちらかの ID なら続けられる。
    let both = left(&["used", "gone"]);
    assert_eq!(both.place("gone", "me/app"), resumes("me/app"));
}

/// 画面で外したあと、同じ ID を設定のファイルで別のリポジトリにし、またそこから消した企画。
#[test]
fn the_suggested_id_is_always_accepted() {
    let world = |item: Value, stored_repos: &[&str]| World {
        saved: saved(vec![item]),
        stored: vec![stored("a", stored_repos)],
        with_tracks: vec![id("a")],
        ..World::default()
    };
    let suggests = |world: &World, target: &str| {
        let (_, message) = world.refused("b", target);
        message.contains("ID を「a」にすると続き")
    };
    let widened = world(item("a", "me/x", removed()), &["me/x", "me/y"]);
    assert!(suggests(&widened, "me/y"));
    assert_eq!(widened.place("a", "me/y"), resumes("me/y"));
    let changed = world(item("a", "me/x", removed()), &["me/y"]);
    assert!(suggests(&changed, "me/x"));
    assert_eq!(changed.place("a", "me/x"), resumes("me/x"));
    // 続けた件は、選んだリポジトリだけになる。
    let mut saved = widened.saved.clone();
    saved.put(&id("a"), "a", &repo("me/y"), false, None, now());
    assert_eq!(saved.catalog(&[]).projects()[0].repos, [repo("me/y")]);
    // 書き方は、外した件より DB のものを先に見る。
    let respelled = world(item("a", "me/x", removed()), &["Me/X"]);
    assert_eq!(respelled.place("a", "me/x"), resumes("Me/X"));
    // 起動した直後で DB がまだ前のリポジトリでも、設定のファイルが使っている ID は案内しない。
    let reused = World {
        config: vec![config("a", &["me/z"])],
        saved: Saved::default(),
        ..world(item("a", "me/x", removed()), &["me/x"])
    };
    assert!(!suggests(&reused, "me/x"));
    // 外していない件が設定のファイルに負けているときは、その ID を案内しない。
    let hidden = World {
        config: vec![config("c", &["me/x"])],
        ..world(item("a", "me/x", json!({})), &["me/x", "me/y"])
    };
    assert!(!suggests(&hidden, "me/y"));
    let (_, message) = hidden.refused("a", "me/y");
    assert!(message.contains("先にその企画を外す"), "{message}");
    // 外しても続きにならないなら、外すようには案内しない。
    let elsewhere = World {
        with_tracks: vec![],
        ..hidden
    };
    let (_, message) = elsewhere.refused("a", "me/q");
    assert!(message.contains("別の ID にする"), "{message}");
}

/// 大文字と小文字だけが違う ID が2つ残っていれば、丸ごと同じほうの続きになる。
#[test]
fn the_exact_id_is_looked_up_first() {
    let world = World {
        stored: vec![stored("a", &["me/y"]), stored("A", &["Me/X"])],
        ..World::default()
    };
    assert_eq!(world.place("A", "me/x"), resumes("Me/X"));
    assert_eq!(world.place("a", "me/y"), resumes("me/y"));
}

/// GitHub で名前が変わったリポジトリは、前の名前で持つ企画があれば、別の企画として足せない。
#[test]
fn a_renamed_repository_is_still_held_under_its_old_name() {
    // me/old は、今は me/new。
    let renamed = |with_tracks: Vec<ProjectId>| Some((repo("me/old"), with_tracks));
    let free = World {
        renamed: renamed(vec![]),
        ..World::default()
    };
    assert_eq!(free.place("new", "me/new"), Ok(Place::New));

    let in_config = World {
        config: vec![config("p", &["me/old"])],
        ..free
    };
    let (_, message) = in_config.refused("new", "me/new");
    assert!(
        message.contains("設定のファイルの企画「p」にある"),
        "{message}"
    );
    assert!(message.contains("me/new に名前が変わっている"), "{message}");
    let added = World {
        saved: saved(vec![item("app", "me/old", json!({}))]),
        renamed: renamed(vec![]),
        ..World::default()
    };
    let (_, message) = added.refused("new", "me/new");
    assert!(message.contains("企画「app」にある"), "{message}");
    assert_eq!(added.place("app", "me/new"), Ok(Place::Already));

    // Track の残る企画は、前の名前のまま続ける。
    let left = World {
        stored: vec![stored("former", &["me/old"])],
        renamed: renamed(vec![id("former")]),
        ..World::default()
    };
    assert_eq!(left.place("former", "me/new"), resumes("me/old"));
    let refusal = left.place("new", "me/new").unwrap_err();
    assert_eq!(refusal.former, Some(id("former")));
    let suggested = suggest(&repo("me/new"), &left.around()).unwrap();
    assert_eq!(suggested, (id("former"), true));
    // 今の名前を別の企画が持っていれば、前の名前でも続けられない。
    let both = World {
        config: vec![config("p", &["me/new"])],
        ..left
    };
    assert!(
        both.refused("former", "me/new")
            .1
            .contains("企画「p」にある")
    );
    // 続けられない ID は、案内もおすすめもしない。
    let refusal = both.place("new", "me/new").unwrap_err();
    assert!(refusal.message.contains("企画「p」にある"), "{refusal:?}");
    let refusal = suggest(&repo("me/new"), &both.around()).unwrap_err();
    assert!(refusal.message.contains("企画「p」にある"), "{refusal:?}");
    // 今の名前で残っている記録があれば、そちらの続きにする。
    let moved = World {
        stored: vec![stored("former", &["me/old", "me/new"])],
        config: vec![],
        ..both
    };
    assert_eq!(moved.place("former", "me/new"), resumes("me/new"));
    // 今の名前の Track がほかの企画に残っていれば、前の名前を持つだけの企画では続けない。
    let elsewhere = World {
        stored: vec![stored("a", &["me/old"]), stored("b", &["me/new"])],
        renamed: renamed(vec![]),
        with_tracks: vec![id("b")],
        ..World::default()
    };
    let refusal = elsewhere.place("a", "me/new").unwrap_err();
    assert_eq!(refusal.former, Some(id("b")));
    // Track の残る ID を設定のファイルが使っていれば、ID でなく、直し方を返す。
    let used = World {
        config: vec![config("app", &["me/z"])],
        with_tracks: vec![id("app")],
        ..World::default()
    };
    let refusal = suggest(&repo("me/app"), &used.around()).unwrap_err();
    assert!(
        refusal.message.contains("設定のファイルに ID「app」で"),
        "{refusal:?}"
    );
    // 2つの名前の Track が別々の企画に残っていれば、どちらの ID も案内しない。
    let split = World {
        stored: vec![stored("a", &["me/old"]), stored("b", &["me/new"])],
        renamed: renamed(vec![id("a")]),
        with_tracks: vec![id("b")],
        ..World::default()
    };
    for name in ["a", "b", "c"] {
        let refusal = split.place(name, "me/new").unwrap_err();
        assert_eq!(refusal.former, None, "{name}");
        assert!(
            refusal.message.contains("別々の企画「a」「b」"),
            "{refusal:?}"
        );
    }
    assert!(suggest(&repo("me/new"), &split.around()).is_err());
    // 両方を持つ企画があれば、それだけを案内する。
    let shared = World {
        stored: vec![stored("a", &["me/old"]), stored("b", &["me/new", "me/old"])],
        renamed: renamed(vec![id("a"), id("b")]),
        ..split
    };
    let refusal = shared.place("a", "me/new").unwrap_err();
    assert_eq!(refusal.former, Some(id("b")));
    assert_eq!(shared.place("b", "me/new"), resumes("me/new"));
}

#[test]
fn the_suggestion_can_be_added_as_it_is() {
    let suggested = |world: &World, target: &str| {
        let (id, resumes) =
            suggest(&repo(target), &world.around()).map_err(|refusal| refusal.message)?;
        let placed = place(&id, "名前", &repo(target), &world.around()).unwrap();
        assert_eq!(matches!(placed, Place::Resume(_)), resumes, "{id}");
        assert_ne!(placed, Place::Already);
        Ok::<_, String>((id.0, resumes))
    };
    let plain = |id: &str| Ok((id.to_string(), false));
    let empty = World::default();
    assert_eq!(suggested(&empty, "me/My_App.rs"), plain("my-app-rs"));
    assert_eq!(suggested(&empty, "me/_._"), plain("project"));
    let long = suggested(&empty, &format!("me/{}", "x".repeat(100)));
    assert_eq!(long, plain(&"x".repeat(63)));

    // 使われていれば、owner を付け、それでもだめなら番号を付ける。
    let mut busy = World {
        config: vec![config("app", &["me/z"])],
        ..World::default()
    };
    assert_eq!(suggested(&busy, "you/app"), plain("you-app"));
    busy.saved = saved(vec![item("you-app", "me/w", json!({}))]);
    assert_eq!(suggested(&busy, "you/app"), plain("app-2"));

    // 前の企画の続きは、前の ID にする。
    let former = World {
        stored: vec![stored("Old_App", &["me/app"])],
        with_tracks: vec![id("Old_App")],
        ..World::default()
    };
    let resumed = Ok(("Old_App".to_string(), true));
    assert_eq!(suggested(&former, "me/app"), resumed);
    let removed = World {
        saved: saved(vec![item("Old_App", "me/app", removed())]),
        ..World::default()
    };
    assert_eq!(suggested(&removed, "me/app"), resumed);

    // Track がなくても、書類と会話の残る前の ID を使う。
    let trackless = World {
        with_tracks: vec![],
        ..former
    };
    assert_eq!(suggested(&trackless, "me/app"), resumed);

    let named = |name: &str| suggest_name(name, &id("app"));
    assert_eq!(named(&"名".repeat(100)), "名".repeat(80));
    assert_eq!(named(" My\nApp "), "MyApp");
    assert_eq!(named("\n"), "app");

    // ほかの企画が持つリポジトリは、どの ID でも足せない。
    for target in ["me/z", "me/w"] {
        assert!(suggested(&busy, target).unwrap_err().contains("にある"));
    }
}

#[test]
fn a_branch_is_kept_only_when_it_differs_from_the_default() {
    for (text, kept) in [
        (None, None),
        (Some("  "), None),
        (Some(" rel/1.0 "), Some("rel/1.0")),
    ] {
        assert_eq!(clean_base(text).unwrap().as_deref(), kept);
    }
    for text in ["a b", "--upload-pack=x", "/a", "a/", "a..b", "a:b", "枝"] {
        clean_base(Some(text)).unwrap_err();
    }
    let settle = |base: &str, there| {
        let mut facts = facts();
        facts.has_base = there;
        settle_base(Some(base.into()), &facts)
    };
    assert_eq!(settle("main", true), Ok(None));
    assert_eq!(settle("next", true), Ok(Some("next".into())));
    assert_eq!(
        settle("next", false).unwrap_err().kind,
        RefusalKind::Invalid
    );
    // 手で書いた使えない枝は、渡さずに、使わない件にする。
    let saved = saved(vec![item("a", "me/a", json!({"base": "--upload-pack=x"}))]);
    let unused = saved.resolve(&[]).unused;
    assert!(unused[0].reason.contains("起点の枝"));
}

#[test]
fn review_refuses_what_cannot_be_undone_or_never_works() {
    let world = World {
        identities: GhIdentities::read(r#"{"org": "bot"}"#, &["org"]).unwrap(),
        exclude_names: vec!["my-company".into()],
        exclude_dirs: vec!["/home/u/app2".into(), "/home/u/Private".into()],
        ..World::default()
    };
    assert_eq!(world.review(|_| ()), (vec![], vec![]));
    let refusal = |change: Change| {
        let (mut refusals, warnings) = world.review(change);
        assert_eq!((refusals.len(), warnings.len()), (1, 0), "{refusals:?}");
        refusals.pop().unwrap()
    };
    let moved = refusal(|f| f.login = "someone".into());
    assert_eq!(moved.kind, RefusalKind::Conflict);
    // フォルダの名前は、途中では当てない。
    assert!(
        world
            .review(|f| f.repo.name = "my-app2".into())
            .0
            .is_empty()
    );
    let cases: [(Change, &str); 8] = [
        (|f| f.repo.owner = "Org".into(), "bot と決めて"),
        (|f| f.issues_enabled = false, "Issue を使わない"),
        (|f| f.issues = 1000, "1000 件未満"),
        (|f| f.pull_requests = 1000, "1000 件未満"),
        (|f| f.repo.owner = "MyCompany".into(), "exclude_names"),
        (|f| f.repo.name = "my_company-app".into(), "exclude_names"),
        (|f| f.repo.name = "App2".into(), "exclude_names"),
        (|f| f.repo.owner = "private".into(), "exclude_names"),
    ];
    for (change, part) in cases {
        let refusal = refusal(change);
        assert_eq!(refusal.kind, RefusalKind::Invalid);
        assert!(refusal.message.contains(part), "{}", refusal.message);
    }
    // 名義を決めた owner でも、決めた名義なら通る。
    let mut facts = facts();
    (facts.login, facts.repo.owner) = ("Bot".into(), "org".into());
    assert!(review(&facts, None, &world.around()).0.is_empty());
    let missing = missing_repo("deck", &repo("me/app"));
    assert_eq!(missing.kind, RefusalKind::Invalid);
    assert!(missing.message.contains("me/app を名義 deck で"));
}

#[test]
fn review_warns_about_what_depends_on_use() {
    let world = World {
        config: vec![config("a", &["one/a"])],
        saved: saved(vec![item("b", "two/b", json!({}))]),
        accounts: GhAccounts::new([
            ("one".to_string(), "/gh".into()),
            ("two".to_string(), "/gh".into()),
            ("three".to_string(), "/gh".into()),
        ]),
        default_claude: true,
        shared_bot: true,
        ..World::default()
    };
    let warning = |world: &World, change: Change| {
        let (refusals, warnings) = world.review(|facts| {
            facts.repo.owner = "three".into();
            change(facts);
        });
        assert_eq!(refusals, []);
        warnings
    };
    assert_eq!(warning(&world, |_| ()), Vec::<String>::new());
    let cases: [(Change, &str); 6] = [
        (|f| f.can_push = false, "書き込めない"),
        (|f| f.archived = true, "archived"),
        (|f| f.empty = true, "空の"),
        (|f| f.private = true, "非公開"),
        (|f| f.repo.owner = "four".into(), "サービスの環境の"),
        (|f| f.starts_by_itself = vec![4, 7], "#4、#7"),
    ];
    for (change, part) in cases {
        let warnings = warning(&world, change);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains(part), "{warnings:?}");
    }
    // 画面から足した企画のせいで、もうサービスの環境のログインになっていれば、何も変わらない。
    let mixed = World {
        saved: saved(vec![item("b", "five/b", json!({}))]),
        accounts: world.accounts.clone(),
        config: world.config.clone(),
        shared_bot: true,
        ..World::default()
    };
    let four: Change = |f| f.repo.owner = "four".into();
    assert_eq!(warning(&mixed, four), Vec::<String>::new());
    // 別のアカウントの企画と、企画をまたぐ bot のいない Deck では、変わるものがない。
    let quiet = World {
        default_claude: false,
        shared_bot: false,
        ..world
    };
    let both: Change = |f| {
        f.private = true;
        f.repo.owner = "four".into();
    };
    assert_eq!(warning(&quiet, both), Vec::<String>::new());
}
