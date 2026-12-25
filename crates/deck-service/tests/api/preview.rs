//! 作っているアプリのプレビューを Track の ID で始める・止める・様子を見る（#102）。dev server は
//! `python3 -m http.server` の偽物。

use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::common::*;

const SERVER: &str = r#"exec python3 -m http.server "$PORT" --bind 127.0.0.1"#;

fn git_init(dir: &Path) {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["init", "-q"])
        .status()
        .unwrap();
    assert!(status.success());
}

/// 帯の最初のポートで、今だれも使っていないもの。同時に走る別の試験のプロセスとも重ならないように、帯ごとの
/// ファイルの鍵を、プロセスが終わるまで持つ（`src/workspace/preview.rs` の試験も同じ）。
fn free_port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let locks = std::env::temp_dir().join("deck-preview-test-ports");
    std::fs::create_dir_all(&locks).unwrap();
    let start = (std::process::id() % 1000) as u16;
    loop {
        let index = (start + NEXT.fetch_add(1, Ordering::SeqCst)) % 1000;
        let port = 10_000 + index * 10;
        let held = std::fs::File::create(locks.join(port.to_string())).unwrap();
        if held.try_lock().is_ok() && TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok() {
            std::mem::forget(held);
            return port;
        }
    }
}

fn open(port: u16) -> bool {
    TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_ok()
}

/// 作業中の Track と、その作業用のセッションの worktree が1つある Deck。
pub(crate) struct Place {
    pub(crate) h: Harness,
    pub(crate) track: TrackId,
    pub(crate) dir: PathBuf,
    pub(crate) port: u16,
    _places: tempfile::TempDir,
}

impl Place {
    pub(crate) async fn new() -> Self {
        Self::on(harness(), tempfile::tempdir().unwrap()).await
    }

    async fn on(h: Harness, places: tempfile::TempDir) -> Self {
        h.service
            .enable_session_diff(deck_service::DiffPlaces {
                roots: vec![places.path().to_path_buf()],
                bases: Default::default(),
            })
            .unwrap();
        let track = card_of(&h.state().await, 1).track.id;
        let mut place = Place {
            h,
            track,
            dir: PathBuf::new(),
            port: 0,
            _places: places,
        };
        (place.dir, place.port) = place.add_worktree("one", T0).await;
        place
    }

    /// Track に、worktree `name` で動く作業用のセッションを足す。
    pub(crate) async fn add_worktree(&self, name: &str, started: i64) -> (PathBuf, u16) {
        let dir = self._places.path().join(name);
        std::fs::create_dir_all(dir.join(".deck")).unwrap();
        git_init(&dir);
        let port = free_port();
        std::fs::write(
            dir.join(".git/deck-slot"),
            format!("port={port}\ndb=deck_api_{port}\n"),
        )
        .unwrap();
        self.h.advance(started - T0);
        let id = self.h.start(SessionRole::Work, name).await.session.id;
        let mut idle = session(&id.0, SessionState::Idle);
        idle.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
        idle.role = Some(SessionRole::Work);
        idle.cwd = Some(dir.display().to_string());
        self.h.emit(vec![
            DeckEvent::SessionUpdated(idle),
            DeckEvent::BindingAdded(WorkBinding {
                target: BindingTarget::Track(self.track.clone()),
                session: id,
            }),
        ]);
        (dir, port)
    }

    pub(crate) fn declare(&self, dir: &Path, command: &str) {
        let json = serde_json::json!({ "preview": command }).to_string();
        std::fs::write(dir.join(".deck/hooks.json"), json).unwrap();
    }

    /// 利用者が承認したときと同じ記録を残す。
    pub(crate) fn approve(&self, dir: &Path) {
        let bytes = std::fs::read(dir.join(".deck/hooks.json")).unwrap();
        let digest: String = Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        std::fs::write(dir.join(".git/deck-hooks-approved"), format!("{digest}\n")).unwrap();
    }

    pub(crate) fn request(&self) -> PreviewRequest {
        PreviewRequest {
            track: self.track.clone(),
        }
    }

    pub(crate) async fn write(&self, path: &str) -> TrackPreview {
        read(self.h.post(path, &self.request()).await).await
    }

    async fn now(&self) -> TrackPreview {
        read(
            self.h
                .get(&format!("{PREVIEW_PATH}?track={}", self.track.0))
                .await,
        )
        .await
    }

    async fn log(&self) -> TrackPreviewLog {
        read(
            self.h
                .get(&format!("{PREVIEW_LOG_PATH}?track={}", self.track.0))
                .await,
        )
        .await
    }

    /// 状態が `state` になるまで待つ。
    pub(crate) async fn until(&self, state: PreviewState) -> TrackPreview {
        let limit = Instant::now() + Duration::from_secs(20);
        loop {
            let now = self.now().await;
            if now.state == state {
                return now;
            }
            assert!(Instant::now() < limit, "{state:?} にならない: {now:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn group(&self) -> String {
        std::fs::read_to_string(self.dir.join(".git/deck-preview.pid")).unwrap()
    }
}

/// 始める（ポートが開くのを待たずに返る）・動いている・触る・二重に始めても1つ・止める。出力は伏字にして
/// 返し、止めたあとも読める。
#[tokio::test]
async fn a_preview_is_started_watched_and_stopped_by_its_track() {
    let place = Place::new().await;
    let token = format!("ghp_{}", "a1B2c3D4e5F6".repeat(3));
    // 開くまで少しかかる dev server。
    place.declare(
        &place.dir,
        &format!("echo key={token}; echo; sleep 1; {SERVER}"),
    );
    place.approve(&place.dir);

    let before = place.now().await;
    assert_eq!(before.state, PreviewState::Stopped);
    assert_eq!(before.approval, PreviewApproval::Approved);
    assert_eq!(before.reason, None);
    let empty = place.log().await;
    assert_eq!((empty.text.as_str(), empty.truncated), ("", false));
    // 動いていないものを触っても止めても、何も起きない。
    assert_eq!(
        place.write(PREVIEW_TOUCH_PATH).await.state,
        PreviewState::Stopped
    );
    assert_eq!(
        place.write(PREVIEW_STOP_PATH).await.state,
        PreviewState::Stopped
    );

    let started = place.write(PREVIEW_START_PATH).await;
    assert_eq!(started.state, PreviewState::Starting);
    let group = place.group();
    // 始めている途中でも、動いてからでも、もう一度始めて2つ目は起こさない。
    assert_ne!(
        place.write(PREVIEW_START_PATH).await.state,
        PreviewState::Stopped
    );
    assert_eq!(place.group(), group);
    place.until(PreviewState::Running).await;
    assert!(open(place.port));
    assert_eq!(
        place.write(PREVIEW_START_PATH).await.state,
        PreviewState::Running
    );
    assert_eq!(place.group(), group);
    assert_eq!(
        place.write(PREVIEW_TOUCH_PATH).await.state,
        PreviewState::Running
    );
    let log = place.log().await;
    assert!(log.text.contains("key=[伏字"), "{}", log.text);
    assert!(!log.text.contains("a1B2c3D4"), "{}", log.text);

    let stopped = place.write(PREVIEW_STOP_PATH).await;
    assert_eq!(stopped.state, PreviewState::Stopped);
    assert_eq!(stopped.reason, None);
    assert!(!open(place.port));
    let log = place.log().await;
    assert!(log.text.contains("終わり：止めた"), "{}", log.text);
    assert!(!log.text.contains("a1B2c3D4"), "{}", log.text);
}

/// 承認していない・書いてない・読めないものは始めない。承認が要ると分かるように断る。
#[tokio::test]
async fn only_an_approved_preview_starts() {
    let place = Place::new().await;
    assert_eq!(place.now().await.approval, PreviewApproval::Missing);
    let refused = error(
        place.h.post(PREVIEW_START_PATH, &place.request()).await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert!(refused.message.contains("preview"), "{}", refused.message);

    place.declare(&place.dir, SERVER);
    assert_eq!(place.now().await.approval, PreviewApproval::Needed);
    let refused = error(
        place.h.post(PREVIEW_START_PATH, &place.request()).await,
        ApiErrorKind::Forbidden,
    )
    .await;
    assert!(
        refused.message.contains("承認が要る"),
        "{}",
        refused.message
    );
    assert!(!place.dir.join(".git/deck-preview.pid").exists());

    // 承認したあとに書き換えた中身も、承認し直すまで始めない。
    place.approve(&place.dir);
    assert_eq!(place.now().await.approval, PreviewApproval::Approved);
    place.declare(&place.dir, "exec python3 -m http.server");
    error(
        place.h.post(PREVIEW_START_PATH, &place.request()).await,
        ApiErrorKind::Forbidden,
    )
    .await;

    // 形が違うときの文に、書いてあった値の秘密を出さない。
    let token = format!("ghp_{}", "a1B2c3D4e5F6".repeat(3));
    let json = serde_json::json!({ "setup": format!("curl -H {token}") }).to_string();
    std::fs::write(place.dir.join(".deck/hooks.json"), json).unwrap();
    assert_eq!(place.now().await.approval, PreviewApproval::Unreadable);
    let refused = error(
        place.h.post(PREVIEW_START_PATH, &place.request()).await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert!(
        refused.message.contains("形が違う") && !refused.message.contains("a1B2c3D4"),
        "{}",
        refused.message
    );
    assert_eq!(place.now().await.state, PreviewState::Stopped);
}

/// Track がない・作業の worktree がない（まだない、片付けた）ときは、どの口も 404。
#[tokio::test]
async fn a_track_without_a_worktree_has_no_preview() {
    let h = harness();
    let track = card_of(&h.state().await, 1).track.id;
    for id in [track.0.as_str(), "no-such-track"] {
        for path in [PREVIEW_PATH, PREVIEW_LOG_PATH] {
            error(
                h.get(&format!("{path}?track={id}")).await,
                ApiErrorKind::NotFound,
            )
            .await;
        }
        let request = PreviewRequest {
            track: TrackId(id.into()),
        };
        for path in [PREVIEW_START_PATH, PREVIEW_STOP_PATH, PREVIEW_TOUCH_PATH] {
            error(h.post(path, &request).await, ApiErrorKind::NotFound).await;
        }
    }

    let place = Place::new().await;
    std::fs::remove_dir_all(&place.dir).unwrap();
    let gone = error(
        place.h.post(PREVIEW_START_PATH, &place.request()).await,
        ApiErrorKind::NotFound,
    )
    .await;
    assert!(gone.message.contains("作業フォルダがない"), "{gone:?}");
}

/// コマンドが自分で終わったら失敗。わけと出力が読め、直せばまた始められる。
#[tokio::test]
async fn a_command_that_ends_is_a_failure() {
    let place = Place::new().await;
    place.declare(&place.dir, "echo こわれた; exit 3");
    place.approve(&place.dir);
    place.write(PREVIEW_START_PATH).await;
    let failed = place.until(PreviewState::Failed).await;
    assert!(
        failed.reason.as_deref().is_some_and(|r| r.contains('3')),
        "{failed:?}"
    );
    assert!(place.log().await.text.contains("こわれた"));

    place.declare(&place.dir, SERVER);
    place.approve(&place.dir);
    place.write(PREVIEW_START_PATH).await;
    let running = place.until(PreviewState::Running).await;
    assert_eq!(running.reason, None);
    place.write(PREVIEW_STOP_PATH).await;
}

/// 作業の worktree が2つある Track では、動いているほうを見て、動いていなければ新しいほうで始める。
#[tokio::test]
async fn the_running_worktree_is_the_one_shown() {
    let place = Place::new().await;
    place.declare(&place.dir, SERVER);
    place.approve(&place.dir);
    place.write(PREVIEW_START_PATH).await;
    place.until(PreviewState::Running).await;

    let (newer, port) = place.add_worktree("two", T0 + 60).await;
    place.declare(&newer, SERVER);
    place.approve(&newer);
    // 2つ目の worktree では起こさない。
    assert_eq!(
        place.write(PREVIEW_START_PATH).await.state,
        PreviewState::Running
    );
    assert!(open(place.port) && !open(port));

    place.write(PREVIEW_STOP_PATH).await;
    assert!(!open(place.port));
    place.write(PREVIEW_START_PATH).await;
    place.until(PreviewState::Running).await;
    assert!(open(port) && !open(place.port));
    place.write(PREVIEW_STOP_PATH).await;
    assert!(!open(port));
}

/// 新しい worktree が増えたあとに前のものが失敗しても、失敗したわけと出力は、始めたほうのものを見せる。
/// 承認は、次に始めるほうのもの。
#[tokio::test]
async fn a_failure_is_shown_even_after_a_newer_worktree_appears() {
    let place = Place::new().await;
    place.declare(
        &place.dir,
        "echo こわれた; while [ ! -e stop ]; do sleep 0.05; done; exit 3",
    );
    place.approve(&place.dir);
    place.write(PREVIEW_START_PATH).await;
    place.add_worktree("two", T0 + 60).await;
    std::fs::write(place.dir.join("stop"), "").unwrap();
    let failed = place.until(PreviewState::Failed).await;
    assert!(failed.reason.is_some());
    assert_eq!(failed.approval, PreviewApproval::Missing);
    assert!(place.log().await.text.contains("こわれた"));
}

/// Deck が止まるときは、その Deck が始めた dev server を残さない（始めている途中のものも）。ほかの Deck の
/// ものは止めない。止め始めた Deck は、もう始めない。
#[tokio::test]
async fn stopping_the_deck_leaves_no_dev_server() {
    let place = Place::new().await;
    place.declare(&place.dir, SERVER);
    place.approve(&place.dir);
    place.write(PREVIEW_START_PATH).await;
    place.until(PreviewState::Running).await;
    let starting = Place::new().await;
    starting.declare(&starting.dir, "sleep 600");
    starting.approve(&starting.dir);
    starting.write(PREVIEW_START_PATH).await;

    starting.h.service.shutdown();
    assert!(!starting.dir.join(".git/deck-preview.pid").exists());
    error(
        starting
            .h
            .post(PREVIEW_START_PATH, &starting.request())
            .await,
        ApiErrorKind::Conflict,
    )
    .await;
    assert_eq!(place.now().await.state, PreviewState::Running);

    place.h.service.shutdown();
    assert!(!open(place.port));
    assert!(!place.dir.join(".git/deck-preview.pid").exists());
}

/// 版の切り替えの準備中（ドレイン）は、始めない。
#[tokio::test]
async fn a_draining_deck_starts_no_preview() {
    let place = Place::new().await;
    place.declare(&place.dir, SERVER);
    place.approve(&place.dir);
    place.h.service.start_drain(60, false).unwrap();
    error(
        place.h.post(PREVIEW_START_PATH, &place.request()).await,
        ApiErrorKind::Conflict,
    )
    .await;
    place.h.service.stop_drain().unwrap();
    place.write(PREVIEW_START_PATH).await;
    place.until(PreviewState::Running).await;
    place.write(PREVIEW_STOP_PATH).await;
}

fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "{args:?}");
}

/// 選んだ要素のソースは、worktree の、git が無視していないファイルからだけ見つかり、読める。プレビューが
/// 動いていなくてもよい。
#[tokio::test]
async fn sources_are_found_only_among_the_files_of_the_worktree() {
    let place = Place::new().await;
    let dir = &place.dir;
    let put = |path: &str, text: &str| {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    put(".gitignore", ".env\nnode_modules/\n");
    put(".env", "KEY=1");
    put("node_modules/lib/index.js", "x");
    put("src/main.ts", "top");
    put("web/src/main.ts", "web");
    put("web/src/App.tsx", "one\ntwo\nthree\n");
    put("web/src/gone.tsx", "x");
    put("web/日本 語.tsx", "x");
    put("logo.bin", "a\0b");
    std::fs::write(dir.parent().unwrap().join("outside.ts"), "x").unwrap();
    std::os::unix::fs::symlink("../outside.ts", dir.join("link.ts")).unwrap();
    git(dir, &["add", "web/src/App.tsx", "web/src/gone.tsx"]);
    git(dir, &["commit", "-qm", "a"]);
    std::fs::remove_file(dir.join("web/src/gone.tsx")).unwrap();

    let ask = |files: Vec<String>| {
        let request = ResolvePreviewSourceRequest {
            track: place.track.clone(),
            files,
        };
        let h = &place.h;
        async move { h.post(PREVIEW_SOURCE_RESOLVE_PATH, &request).await }
    };
    let absolute = format!("{}/src/main.ts", dir.display());
    let found: PreviewSourceMatches = read(
        ask([
            "/src/App.tsx",
            "/src/main.ts",
            &absolute,
            "日本 語.tsx",
            ".env",
            "link.ts",
            "src/gone.tsx",
            "../outside.ts",
        ]
        .map(str::to_owned)
        .to_vec())
        .await,
    )
    .await;
    let paths: Vec<Vec<&str>> = found
        .files
        .iter()
        .map(|file| file.paths.iter().map(String::as_str).collect())
        .collect();
    assert_eq!(
        paths,
        [
            vec!["web/src/App.tsx"],
            vec!["src/main.ts", "web/src/main.ts"],
            vec!["src/main.ts"],
            vec!["web/日本 語.tsx"],
            vec![],
            vec![],
            vec![],
            vec![],
        ]
    );
    assert_eq!(found.sessions.len(), 1);
    assert_eq!(
        ask(vec!["a".to_owned(); PREVIEW_SOURCE_FILES_MAX + 1])
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );

    let open = |path: &str, line: u32| {
        let url = format!(
            "{PREVIEW_SOURCE_PATH}?track={}&path={path}&line={line}",
            place.track.0
        );
        let h = &place.h;
        async move { h.get(&url).await }
    };
    let part: PreviewSource = read(open("web/src/App.tsx", 2).await).await;
    assert_eq!((part.line, part.start, part.total), (Some(2), 1, 3));
    assert_eq!(part.lines, ["one", "two", "three"]);
    for path in [
        ".env",
        ".git/config",
        "node_modules/lib/index.js",
        "link.ts",
        "web/src/gone.tsx",
        "../outside.ts",
        "/etc/hostname",
        "src",
        "",
    ] {
        assert_eq!(
            open(path, 1).await.status(),
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    assert_eq!(open("logo.bin", 1).await.status(), StatusCode::CONFLICT);

    // あとから作業が増えると、別の worktree を読む。どのセッションのものかで分かる。
    assert_eq!(part.sessions, found.sessions);
    let (newer, _) = place.add_worktree("two", T0 + 60).await;
    std::fs::create_dir_all(newer.join("web/src")).unwrap();
    std::fs::write(newer.join("web/src/App.tsx"), "other").unwrap();
    let other: PreviewSource = read(open("web/src/App.tsx", 1).await).await;
    assert_eq!(other.lines, ["other"]);
    assert_ne!(other.sessions, part.sessions);
}

/// マージの衝突の途中では、git は1つのファイルを段ごとに並べる。2つ以上とは数えない。
#[tokio::test]
async fn a_file_in_conflict_is_still_one_file() {
    let place = Place::new().await;
    let dir = &place.dir;
    let commit = |text: &str| {
        std::fs::write(dir.join("a.ts"), text).unwrap();
        git(dir, &["add", "a.ts"]);
        git(dir, &["commit", "-qm", text]);
    };
    commit("base");
    git(dir, &["checkout", "-qb", "other"]);
    commit("other");
    git(dir, &["checkout", "-q", "-"]);
    commit("ours");
    let merge = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["merge", "-q", "other"])
        .output()
        .unwrap();
    assert!(!merge.status.success());
    let request = ResolvePreviewSourceRequest {
        track: place.track.clone(),
        files: vec!["a.ts".to_owned()],
    };
    let found: PreviewSourceMatches =
        read(place.h.post(PREVIEW_SOURCE_RESOLVE_PATH, &request).await).await;
    assert_eq!(found.files[0].paths, ["a.ts"]);
}

/// 前の Codex が残っているかもしれないフォルダでは、終わったと確かめるまで始めない（#90）。
#[tokio::test]
async fn a_guarded_worktree_starts_no_preview() {
    use crate::executor_guards::{Guarded, assert_guarded};
    let places = tempfile::tempdir().unwrap();
    let dir = places.path().join("one");
    let (guard, h) = Guarded::on(&dir.to_string_lossy());
    h.service.poll_works().unwrap();
    let place = Place::on(h, places).await;
    place.declare(&place.dir, SERVER);
    place.approve(&place.dir);
    assert_guarded(place.h.post(PREVIEW_START_PATH, &place.request()).await).await;
    assert!(!place.dir.join(".git/deck-preview.pid").exists());
    guard.lift(&place.h);
    let started = place.write(PREVIEW_START_PATH).await;
    assert_eq!(started.state, PreviewState::Starting);
    place.write(PREVIEW_STOP_PATH).await;
}
