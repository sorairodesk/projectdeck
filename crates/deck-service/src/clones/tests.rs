use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::time::Instant;

use deck_api::{Column, ProjectId};
use serde_json::json;

use super::*;

/// 本物の git の代わりに答えるか、本物に任せる（`None`）か。
type Hook = Box<dyn Fn(&[&str]) -> Option<Result<CommandOutput, SourceError>> + Send + Sync>;

struct Call {
    line: String,
    env: Vec<(String, String)>,
    limit: Duration,
    stop: bool,
}

/// `https://github.com/` を手元のフォルダに読み替えて、本物の git を動かす。`gh` は大きさだけを答える。
struct FakeHost {
    origins: PathBuf,
    size_kib: AtomicU64,
    free_mib: AtomicU64,
    hook: Mutex<Option<Hook>>,
    calls: Mutex<Vec<Call>>,
    stopping: AtomicBool,
}

impl Host for Arc<FakeHost> {
    fn run(
        &self,
        program: &str,
        args: &[&str],
        env: &[(&str, &OsStr)],
        limit: Duration,
        stop: bool,
    ) -> Result<CommandOutput, SourceError> {
        let shown = env
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_string()))
            .collect();
        let line = format!("{program} {}", args.join(" "));
        self.calls.lock().unwrap().push(Call {
            line,
            env: shown,
            limit,
            stop,
        });
        if program == "gh" {
            return Ok(CommandOutput {
                code: Some(0),
                stdout: format!("{}\n", self.size_kib.load(SeqCst)),
                stderr: String::new(),
            });
        }
        if let Some(hook) = &*self.hook.lock().unwrap_or_else(PoisonError::into_inner)
            && let Some(answer) = hook(args)
        {
            return answer;
        }
        let here = format!(
            "url.{}/.insteadOf=https://github.com/",
            self.origins.display()
        );
        let mut full = vec!["-c", &here];
        full.extend_from_slice(args);
        let mut env = env.to_vec();
        env.push(("GIT_CONFIG_GLOBAL", OsStr::new("/dev/null")));
        SystemRunner {
            timeout: limit,
            stop_running: false,
        }
        .run_env("git", &full, &env)
    }

    fn free_mib(&self, _: &Path) -> Result<u64, String> {
        Ok(self.free_mib.load(SeqCst))
    }

    fn stopping(&self) -> bool {
        self.stopping.load(SeqCst)
    }
}

impl FakeHost {
    fn hook(
        &self,
        hook: impl Fn(&[&str]) -> Option<Result<CommandOutput, SourceError>> + Send + Sync + 'static,
    ) {
        *self.hook.lock().unwrap() = Some(Box::new(hook));
    }

    fn no_hook(&self) {
        *self.hook.lock().unwrap() = None;
    }

    fn count(&self, word: &str) -> usize {
        let calls = self.calls.lock().unwrap();
        calls.iter().filter(|call| call.line.contains(word)).count()
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    host: Arc<FakeHost>,
    clones: Arc<Clones>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let host = Arc::new(FakeHost {
            origins: dir.path().join("origins"),
            size_kib: AtomicU64::new(100),
            free_mib: AtomicU64::new(1024 * 1024),
            hook: Mutex::default(),
            calls: Mutex::default(),
            stopping: AtomicBool::new(false),
        });
        let accounts = GhAccounts::new([("Own".to_string(), PathBuf::from("/secret/gh-own"))]);
        let root = dir.path().join("worktrees");
        let clones = Clones::with_host(root, dir.path(), accounts, Box::new(Arc::clone(&host)));
        Self { dir, host, clones }
    }

    /// `main` と `develop` のあるリポジトリを、GitHub に見立てて作る。
    fn origin(&self, name: &str) -> PathBuf {
        let path = self.dir.path().join("origins").join(format!("{name}.git"));
        fs::create_dir_all(&path).unwrap();
        sh(&path, "git init -q -b main && echo 1 > a && git add a");
        commit(&path, "first");
        sh(&path, "git branch develop");
        path
    }

    fn temps(&self) -> Vec<String> {
        let root = self.dir.path().join("worktrees/.clones");
        let names = fs::read_dir(root).into_iter().flatten().flatten();
        names
            .map(|entry| entry.file_name().into_string().unwrap())
            .filter(|name| name.starts_with(TEMP_PREFIX))
            .collect()
    }

    /// 作るスレッドが止まるまで待って、`repo` の様子を返す。
    fn settled(&self, repo: &RepoRef) -> CloneState {
        let started = Instant::now();
        while self.clones.lock().working {
            assert!(started.elapsed() < Duration::from_secs(30), "終わらない");
            std::thread::sleep(Duration::from_millis(5));
        }
        self.clones.state(repo)
    }

    fn made(&self, target: &CloneTarget) -> PathBuf {
        self.clones.begin(vec![target.clone()]);
        assert_eq!(self.settled(&target.repo), CloneState::Ready);
        self.clones.path(&target.repo).unwrap()
    }
}

fn sh(dir: &Path, script: &str) -> String {
    let output = std::process::Command::new("sh")
        .args(["-ec", script])
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(output.status.success(), "{script}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

fn commit(dir: &Path, message: &str) {
    sh(
        dir,
        &format!("git -c user.name=t -c user.email=t@example.com commit -qam '{message}'"),
    );
}

fn repo(name: &str) -> RepoRef {
    let (owner, name) = name.split_once('/').unwrap();
    RepoRef {
        owner: owner.into(),
        name: name.into(),
    }
}

fn target(name: &str, base: Option<&str>) -> CloneTarget {
    CloneTarget {
        repo: repo(name),
        base: base.map(str::to_string),
    }
}

fn failed(state: CloneState) -> String {
    match state {
        CloneState::Failed(why) => why,
        other => panic!("{other:?}"),
    }
}

#[test]
fn makes_a_clone_that_keeps_using_gh_for_its_login() {
    let f = Fixture::new();
    f.origin("Own/App");
    let clone = f.made(&target("Own/App", Some("develop")));
    assert_eq!(clone, f.dir.path().join("worktrees/.clones/own/App"));
    assert_eq!(sh(&clone, "git symbolic-ref --short HEAD"), "develop");
    assert_eq!(
        sh(&clone, "git config remote.origin.url"),
        "https://github.com/Own/App.git"
    );
    // 空の値で利用者の helper を外してから、`gh` の helper を足す。
    assert_eq!(
        sh(
            &clone,
            "git config --local --get-all credential.https://github.com.helper | sed 's/^/>/'"
        ),
        ">\n>!gh auth git-credential"
    );
    // 試しに作った作業の場所と、作りかけは残らない。
    assert_eq!(sh(&clone, "git worktree list | wc -l").trim(), "1");
    assert!(f.temps().is_empty());
    for Call { line, env, .. } in &*f.host.calls.lock().unwrap() {
        for (name, value) in [
            ("GIT_TERMINAL_PROMPT", "0"),
            ("GIT_ASKPASS", ""),
            (GH_CONFIG_DIR, "/secret/gh-own"),
        ] {
            assert!(
                env.contains(&(name.into(), value.into())),
                "{line}: {env:?}"
            );
        }
    }
    // もうあるものは、作り直さない。
    let state = f.clones.request(target("own/App", None));
    assert_eq!(state, CloneState::Ready);
    assert_eq!(f.host.count(" clone --quiet"), 1);
}

#[test]
fn runs_commands_and_measures_the_disk_of_this_pc() {
    let dir = tempfile::tempdir().unwrap();
    let clones = Clones::new(dir.path().into(), dir.path(), GhAccounts::default());
    let version = clones.run(&repo("o/r"), "git", &["--version"], SHORT_LIMIT, true);
    assert!(version.unwrap().starts_with("git version"));
    assert!(clones.host.free_mib(dir.path()).unwrap() > 0);
}

#[test]
fn a_failure_leaves_nothing_and_can_be_tried_again() {
    /// どこで失敗するか。
    const STEPS: [&str; 3] = [" clone --quiet", "worktree add", "for-each-ref"];
    for step in STEPS {
        let f = Fixture::new();
        f.origin("o/r");
        f.host.hook(move |args| {
            if !args.join(" ").contains(step) {
                return None;
            }
            if step.contains("clone") {
                // 途中まで書いたところで、時間切れになった。
                let half = Path::new(args.last().unwrap());
                fs::create_dir_all(half.join(".git/objects")).unwrap();
                fs::write(half.join(".git/HEAD"), "x").unwrap();
            }
            Some(Err(SourceError::Failed(
                "git が 1800 秒以内に終わらなかった".into(),
            )))
        });
        f.clones.begin(vec![target("o/r", None)]);
        let why = failed(f.settled(&repo("o/r")));
        assert!(
            step == "rev-parse" || why.contains("1800 秒"),
            "{step}: {why}"
        );
        assert!(!f.clones.path(&repo("o/r")).unwrap().exists(), "{step}");
        assert!(f.temps().is_empty(), "{step}");

        f.host.no_hook();
        assert_eq!(f.clones.request(target("o/r", None)), CloneState::Queued);
        assert_eq!(f.settled(&repo("o/r")), CloneState::Ready, "{step}");
    }
}

/// サービスを止めるときに打ち切ったものは、失敗にしない。次の起動でやり直す。
#[test]
fn a_clone_cut_off_by_the_shutdown_is_not_a_failure() {
    let f = Fixture::new();
    f.origin("o/a");
    let host = Arc::downgrade(&f.host);
    f.host.hook(move |_| {
        host.upgrade().unwrap().stopping.store(true, SeqCst);
        Some(Err(SourceError::Failed("打ち切った".into())))
    });
    f.clones.begin(vec![target("o/a", None)]);
    let started = Instant::now();
    while f.host.count("clone") == 0 || Arc::strong_count(&f.clones) > 1 {
        assert!(started.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(f.clones.state(&repo("o/a")), CloneState::Cloning);
    assert!(f.temps().is_empty());
}

#[test]
fn a_panic_does_not_stop_the_next_one() {
    let f = Fixture::new();
    f.origin("o/a");
    f.origin("o/b");
    f.host.hook(|args| {
        assert!(!args.join(" ").contains("o/a.git"), "わざと");
        None
    });
    f.clones
        .begin(vec![target("o/a", None), target("o/b", None)]);
    assert_eq!(f.settled(&repo("o/b")), CloneState::Ready);
    failed(f.clones.state(&repo("o/a")));
    assert!(f.temps().is_empty());
}

#[test]
fn does_nothing_until_begun_and_then_cleans_up_and_makes_what_is_missing() {
    let f = Fixture::new();
    f.origin("o/a");
    f.origin("o/b");
    let root = f.dir.path().join("worktrees/.clones");
    let half = root.join(format!("{}old/clone/.git", f.clones.temp_prefix));
    fs::create_dir_all(&half).unwrap();
    fs::create_dir_all(root.join("o/b")).unwrap();
    let both = [target("o/a", None), target("o/b", None)];

    // `--standby` の間。
    f.clones.refresh(&both);
    assert_eq!(f.clones.request(both[0].clone()), CloneState::Queued);
    assert!(!f.clones.lock().working && half.exists());
    assert!(f.host.calls.lock().unwrap().is_empty());

    f.clones.begin(both.to_vec());
    assert_eq!(f.settled(&repo("o/a")), CloneState::Ready);
    assert!(f.temps().is_empty());
    assert_eq!(f.host.count(" clone --quiet"), 1, "ある方は作らない");
    assert_eq!(f.clones.take_made(), [repo("o/a")]);
    assert!(f.clones.take_made().is_empty(), "渡すのは1回だけ");
}

/// `worktree_root` が同じ別の Deck（本番と試しの Deck など）の作りかけは、起動しても、作っても、消さない。
#[test]
fn another_deck_s_half_made_clone_is_left_alone() {
    let f = Fixture::new();
    f.origin("o/a");
    let data = tempfile::tempdir().unwrap();
    let root = f.dir.path().join("worktrees");
    let there = |data: &Path| {
        Clones::new(root.clone(), data, GhAccounts::default())
            .temp_prefix
            .clone()
    };
    let other = there(data.path());
    assert_ne!(other, f.clones.temp_prefix);
    // 起動し直しても、書き方の違う同じ場所でも、印は同じ。
    assert_eq!(there(&data.path().join(".")), other);

    let half = root.join(format!(".clones/{other}new/clone/.git"));
    fs::create_dir_all(&half).unwrap();
    f.clones.begin(vec![target("o/a", None)]);
    assert_eq!(f.settled(&repo("o/a")), CloneState::Ready);
    assert!(half.exists());
    assert_eq!(f.temps(), [format!("{other}new")]);
    // 作るときも、自分の印を付ける（付けないと、落ちたときに、どの Deck も片付けない）。
    assert!(f.host.count(&f.clones.temp_prefix) > 0);
}

#[test]
fn makes_one_at_a_time() {
    let f = Fixture::new();
    let names = ["o/a", "o/b", "o/c"];
    let running = Arc::new(AtomicUsize::new(0));
    let most = Arc::new(AtomicUsize::new(0));
    let (now, max) = (Arc::clone(&running), Arc::clone(&most));
    f.host.hook(move |args| {
        if !args.contains(&"clone") {
            return None;
        }
        max.fetch_max(now.fetch_add(1, SeqCst) + 1, SeqCst);
        std::thread::sleep(Duration::from_millis(30));
        now.fetch_sub(1, SeqCst);
        Some(Err(SourceError::Failed("だめ".into())))
    });
    f.clones.begin(vec![target(names[0], None)]);
    for name in names {
        f.clones.request(target(name, None));
    }
    for name in names {
        failed(f.settled(&repo(name)));
    }
    assert_eq!(most.load(SeqCst), 1);
    assert_eq!(f.host.count(" clone --quiet"), 3);
}

#[test]
fn a_waiting_one_can_be_changed_or_cancelled() {
    let f = Fixture::new();
    f.origin("o/a");
    f.origin("o/b");
    f.clones.request(target("o/a", None));
    f.clones.request(target("O/A", Some("develop")));
    f.clones.request(target("o/b", None));
    f.clones.cancel_queued(&repo("O/b"));
    assert_eq!(f.clones.state(&repo("o/b")), CloneState::Missing);
    f.clones.begin(Vec::new());
    assert_eq!(f.settled(&repo("o/b")), CloneState::Missing);
    assert_eq!(f.host.count(" clone --quiet"), 1);
    assert_eq!(f.host.count("--branch develop"), 1);
}

#[test]
fn says_why_it_cannot_make_one() {
    let f = Fixture::new();
    f.origin("o/r");
    let empty = f.dir.path().join("origins/o/empty.git");
    fs::create_dir_all(&empty).unwrap();
    sh(&empty, "git init -q");
    f.clones.begin(Vec::new());
    let why = |target: CloneTarget| {
        f.clones.request(target.clone());
        failed(f.settled(&target.repo))
    };
    assert!(why(target("o/empty", None)).contains("まだコミットがない"));
    assert!(why(target("o/r", Some("none"))).contains("none"));
    sh(&f.host.origins.join("o/r.git"), "git tag v1");
    assert!(why(target("o/r", Some("v1"))).contains("枝 v1 がない"));
    assert!(why(target("o/.github", None)).contains("フォルダ名にできない"));
    assert!(f.temps().is_empty());

    // 10 GiB と、リポジトリの大きさの2倍。
    let clones = f.host.count(" clone --quiet");
    f.host.size_kib.store(1024 * 1024, SeqCst);
    f.host.free_mib.store(12 * 1024 - 1, SeqCst);
    let low = why(target("o/r", None));
    assert!(
        low.contains("空きが足りない") && low.contains("12.0 GiB"),
        "{low}"
    );
    assert_eq!(f.host.count(" clone --quiet"), clones, "始めない");
    f.host.free_mib.store(12 * 1024, SeqCst);
    f.clones.request(target("o/r", None));
    assert_eq!(f.settled(&repo("o/r")), CloneState::Ready);
}

#[test]
fn the_reason_hides_keys_and_the_account_folder() {
    let f = Fixture::new();
    // 1行に書くと、このファイルが秘密の検査に当たる。
    let key = format!("{}{}", "ghp_", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
    let said = format!(
        "{}\nfatal: {key} では /secret/gh-own/hosts.yml を読めない\n",
        "x".repeat(400)
    );
    f.host.hook(move |_| {
        Some(Ok(CommandOutput {
            code: Some(128),
            stdout: String::new(),
            stderr: said.clone(),
        }))
    });
    f.clones.begin(vec![target("own/App", None)]);
    let why = failed(f.settled(&repo("own/App")));
    assert!(
        !why.contains("/secret") && why.contains("を読めない"),
        "{why}"
    );
    assert!(!why.contains("a1B2"), "{why}");
    assert!(why.chars().count() <= REASON_CHARS);
}

#[test]
fn follows_the_origin_but_leaves_changes_alone() {
    let f = Fixture::new();
    let origin = f.origin("o/r");
    let mut target = target("o/r", None);
    let clone = f.made(&target);
    let read = || {
        fs::read_to_string(clone.join("a"))
            .unwrap()
            .trim()
            .to_string()
    };
    sh(&origin, "echo 2 > a");
    commit(&origin, "second");
    f.clones.refresh(std::slice::from_ref(&target));
    assert_eq!(read(), "2");

    // 起点の枝を変えると、変更がなければ、その枝に移る。
    sh(&origin, "git checkout -q develop && echo dev > a");
    commit(&origin, "third");
    target.base = Some("develop".into());
    f.clones.refresh(std::slice::from_ref(&target));
    assert_eq!(read(), "dev");
    target.base = Some("main".into());
    f.clones.refresh(std::slice::from_ref(&target));
    assert_eq!(read(), "2");
    // 既定のブランチが変わったら、付いていく（`origin` は develop の上にいる）。
    target.base = None;
    f.clones.refresh(std::slice::from_ref(&target));
    assert_eq!(read(), "dev");

    // 変更があれば触らない。追跡していないファイルも変更と数える。
    sh(&origin, "echo dev2 > a");
    commit(&origin, "fourth");
    for (change, back) in [
        ("echo mine > a", "git checkout -q a"),
        ("echo > new", "rm new"),
    ] {
        sh(&clone, change);
        let before = (read(), sh(&clone, "git rev-parse HEAD"));
        f.clones.refresh(std::slice::from_ref(&target));
        assert_eq!((read(), sh(&clone, "git rev-parse HEAD")), before);
        sh(&clone, back);
    }
    // 枝の上にいないときも、触らない。
    sh(&clone, "git checkout -q --detach");
    f.clones.refresh(std::slice::from_ref(&target));
    assert_eq!(read(), "dev");
    // 早送りできないコミットがあるときも、触らない。
    sh(
        &clone,
        "git checkout -q develop && echo own > b && git add b",
    );
    commit(&clone, "own");
    f.clones.refresh(std::slice::from_ref(&target));
    assert_eq!(read(), "dev");
    sh(&clone, "git reset -q --hard HEAD~1");
    f.clones.refresh(std::slice::from_ref(&target));
    assert_eq!(read(), "dev2");
}

#[test]
fn counts_the_work_folders_of_another_clone() {
    let f = Fixture::new();
    f.origin("Own/App");
    let works = f.dir.path().join("worktrees/own/App");
    let other = f.origin("other/App");
    fs::create_dir_all(&works).unwrap();
    let add = |clone: &Path, number: u32| {
        let path = works.join(format!("issue-{number}"));
        sh(
            clone,
            &format!("git worktree add -q --detach '{}'", path.display()),
        );
    };
    add(&other, 12);
    add(&other, 3);
    fs::create_dir_all(works.join("notes")).unwrap();
    assert_eq!(f.clones.foreign_worktrees(&repo("Own/App")), [3, 12]);
    let clone = f.made(&target("Own/App", None));
    add(&clone, 7);
    assert_eq!(f.clones.foreign_worktrees(&repo("Own/App")), [3, 12]);
}

#[test]
fn only_added_projects_in_use_get_a_clone() {
    let entry = |id: &str, extra: serde_json::Value| {
        let mut entry = json!({
            "id": id, "name": id, "repos": [{"owner": "O", "name": id}],
            "added_at": "2026-12-22T07:00:00Z", "clone": true,
        });
        entry
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        entry
    };
    let saved: Saved = serde_json::from_value(json!({"projects": [
        entry("plain", json!({})),
        entry("based", json!({"base": "develop"})),
        entry("board-only", json!({"clone": false})),
        entry("removed", json!({"removed_at": "2026-12-23T07:00:00Z"})),
        entry("loses-by-id", json!({})),
        entry("loses-by-repo", json!({})),
        entry("has-path", json!({})),
        entry("bad-base", json!({"base": "--upload-pack=x"})),
        entry("odd-base", json!({"base": 1})),
    ]}))
    .unwrap();
    let config = |id: &str, name: &str| ProjectConfig {
        id: ProjectId(id.into()),
        name: id.into(),
        column: Column::InProgress,
        priority: None,
        tags: Vec::new(),
        repos: vec![repo(name)],
        board: None,
    };
    let config = [
        config("loses-by-id", "o/another"),
        config("another", "o/loses-by-repo"),
    ];
    let configured = BTreeMap::from([("o/HAS-path".to_string(), PathBuf::from("/code/has-path"))]);
    assert_eq!(
        targets(&saved, &config, &configured),
        [target("O/plain", None), target("O/based", Some("develop"))]
    );
}

#[test]
fn a_tag_with_the_same_name_does_not_hide_the_branch() {
    let f = Fixture::new();
    let origin = f.origin("o/r");
    sh(&origin, "git tag develop && git tag main");
    let mut target = target("o/r", Some("develop"));
    let clone = f.made(&target);
    sh(
        &origin,
        "git checkout -q refs/heads/main && git switch -q main && echo 2 > a",
    );
    commit(&origin, "second");
    target.base = None;
    f.clones.refresh(std::slice::from_ref(&target));
    assert_eq!(sh(&clone, "git symbolic-ref HEAD"), "refs/heads/main");
    assert_eq!(fs::read_to_string(clone.join("a")).unwrap(), "2\n");
}

#[test]
fn follows_a_default_branch_with_an_unusual_name() {
    let f = Fixture::new();
    let origin = f.origin("o/r");
    let target = target("o/r", None);
    let clone = f.made(&target);
    sh(&origin, "git checkout -q -b 'next+1@開発'");
    f.clones.refresh_one(&target).unwrap();
    assert_eq!(
        sh(&clone, "git symbolic-ref HEAD"),
        "refs/heads/next+1@開発"
    );
}

#[test]
fn a_refresh_starts_what_was_left_waiting() {
    let f = Fixture::new();
    f.origin("o/r");
    f.clones.begin(Vec::new());
    assert_eq!(f.settled(&repo("o/r")), CloneState::Missing);
    // スレッドを起こせなかったあとの形。
    {
        let mut state = f.clones.lock();
        state.progress.insert("o/r".into(), Progress::Queued);
        state.queue.push_back(target("o/r", None));
    }
    f.clones.refresh(&[]);
    assert_eq!(f.settled(&repo("o/r")), CloneState::Ready);
}

#[test]
fn other_branches_do_not_stop_the_refresh() {
    let f = Fixture::new();
    let origin = f.origin("o/r");
    sh(&origin, "git branch release");
    let target = target("o/r", Some("main"));
    let clone = f.made(&target);
    let next = |text: &str| {
        sh(&origin, &format!("echo {text} > a"));
        commit(&origin, text);
        f.clones.refresh(std::slice::from_ref(&target));
        fs::read_to_string(clone.join("a"))
            .unwrap()
            .trim()
            .to_string()
    };
    sh(&origin, "git branch -D release && git branch release/1.0");
    assert_eq!(next("2"), "2");
    // `a` が消えて `a/b` ができても、取れない枝を残さない。
    f.clones.refresh_one(&target).unwrap();
    // 取れない枝があっても、取れた分までは進める。
    f.host.hook(|args| {
        args.contains(&"fetch")
            .then(|| Err(SourceError::Failed("一部を取れない".into())))
    });
    sh(&origin, "echo 3 > a");
    commit(&origin, "3");
    sh(
        &clone,
        &format!(
            "git fetch -q '{}' main:refs/remotes/origin/main",
            origin.display()
        ),
    );
    let why = f.clones.refresh_one(&target).unwrap_err();
    assert!(why.contains("一部を取れない"), "{why}");
    assert_eq!(fs::read_to_string(clone.join("a")).unwrap(), "3\n");
    // 起点の枝がなくなったら、知らせる。
    f.host.no_hook();
    sh(&origin, "git checkout -q develop && git branch -D main");
    assert!(f.clones.refresh_one(&target).is_err());
}

#[test]
fn hooks_in_the_clone_do_not_run() {
    let f = Fixture::new();
    let origin = f.origin("o/r");
    let target = target("o/r", Some("main"));
    let clone = f.made(&target);
    for hook in ["post-merge", "post-checkout", "reference-transaction"] {
        sh(
            &clone,
            &format!(
                "echo '#!/bin/sh\necho ran > ../hooked' > .git/hooks/{hook}; chmod +x .git/hooks/{hook}"
            ),
        );
    }
    sh(&clone, "git config core.fsmonitor 'touch ../hooked; false'");
    sh(&origin, "echo 2 > a");
    commit(&origin, "second");
    f.clones.refresh_one(&target).unwrap();
    assert_eq!(fs::read_to_string(clone.join("a")).unwrap(), "2\n");
    let hooked = clone.parent().unwrap().join("hooked");
    assert!(!hooked.exists());
    // 偽物でないことを確かめる。
    sh(
        &clone,
        "git config --unset core.fsmonitor; git checkout -q --detach",
    );
    assert!(hooked.exists());
}

#[test]
fn long_reads_stop_with_the_service_and_local_writes_do_not() {
    let f = Fixture::new();
    f.origin("o/r");
    let target = target("o/r", None);
    f.made(&target);
    f.clones.refresh_one(&target).unwrap();
    for (word, limit, stop) in [
        (" clone --quiet", CLONE_LIMIT, true),
        ("worktree add", WORKTREE_LIMIT, true),
        (" fetch ", FETCH_LIMIT, true),
        (" merge ", SHORT_LIMIT, false),
    ] {
        let calls = f.host.calls.lock().unwrap();
        let call = calls.iter().find(|call| call.line.contains(word)).unwrap();
        assert_eq!((call.limit, call.stop), (limit, stop), "{word}");
    }
}

#[test]
fn a_refresh_does_not_overlap_the_one_before() {
    let f = Fixture::new();
    f.origin("o/r");
    let target = target("o/r", None);
    f.made(&target);
    let turn = f.clones.refreshing.lock().unwrap();
    f.clones.refresh(std::slice::from_ref(&target));
    assert_eq!(f.host.count(" fetch "), 0);
    drop(turn);
    f.clones.refresh(std::slice::from_ref(&target));
    assert_eq!(f.host.count(" fetch "), 1);
}
