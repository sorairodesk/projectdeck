//! ソースを見張り、変わったら画面と見本のサーバーを組み立て直して差し替える。

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::sources::{self, Snapshot};

/// ソースを見る間隔。
const TICK: Duration = Duration::from_millis(500);
/// 続けて保存されるのを待って、まとめて組み立てる。
const QUIET: Duration = Duration::from_millis(200);
/// 足りない道具が入ったかを見る間隔。
const RECHECK: Duration = Duration::from_secs(2);
/// 見本のサーバーが待ち受けるまで待つ長さ。
const SERVER_START: Duration = Duration::from_secs(30);
/// エラーの画面に出す、出力の最後の行数。
const TAIL_LINES: usize = 80;

/// 何をどう組み立てるか（試験では、偽のコマンドに替える）。
pub struct Plan {
    pub root: PathBuf,
    /// 組み立てた物と出力の置き場所。
    pub work: PathBuf,
    /// この PC で同時に1つしか組み立てないための鍵。
    pub lock: PathBuf,
    /// 足りない道具と、入れ方。
    pub missing: Box<dyn Fn() -> Vec<String> + Send + Sync>,
    /// 画面を、渡した場所に組み立てる。
    pub web: Box<dyn Fn(&Path) -> Command + Send + Sync>,
    pub server: Box<dyn Fn() -> Command + Send + Sync>,
    /// 組み立てた見本のサーバーを、渡したポートで起こす。
    pub start: Box<dyn Fn(u16) -> Command + Send + Sync>,
}

impl Plan {
    /// このリポジトリの組み立て方。
    pub fn here() -> io::Result<Self> {
        let root = fs::canonicalize(repo_root())?;
        let target = std::env::var_os("CARGO_TARGET_DIR")
            .map_or_else(|| root.join("target"), |dir| root.join(dir));
        let (web_root, server_root, tools_root) = (root.clone(), root.clone(), root.clone());
        let server = target.join("debug/examples/dev_server");
        Ok(Self {
            work: target.join("deck-preview"),
            lock: lock_file()?,
            missing: Box::new(move || missing(&tools_root)),
            web: Box::new(move |out| {
                let mut command = Command::new("bash");
                command
                    .current_dir(&web_root)
                    .args(["crates/deck-web/build.sh", "--dev"])
                    .arg(out);
                command
            }),
            server: Box::new(move || {
                let mut command = Command::new("cargo");
                command.current_dir(&server_root).args([
                    "build",
                    "--locked",
                    "-p",
                    "deck-service",
                    "--example",
                    "dev_server",
                ]);
                command
            }),
            start: Box::new(move |port| {
                let mut command = Command::new(&server);
                command.args(["--sample", &format!("127.0.0.1:{port}")]);
                command
            }),
            root,
        })
    }
}

/// このリポジトリの根。
pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// 組み立ての鍵のファイル。worktree が違っても同じ場所にする。
fn lock_file() -> io::Result<PathBuf> {
    let dir = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".cache")))
        .unwrap_or_else(std::env::temp_dir)
        .join("project-deck");
    fs::create_dir_all(&dir)?;
    Ok(dir.join("preview-build.lock"))
}

/// 画面の組み立てに要る道具のうち、ないもの。勝手には入れない。
fn missing(root: &Path) -> Vec<String> {
    let output = |program: &str, args: &[&str]| {
        Command::new(program)
            .args(args)
            .current_dir(root)
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    let mut lacks = Vec::new();
    let wasm = [
        "--print",
        "target-libdir",
        "--target",
        "wasm32-unknown-unknown",
    ];
    if !output("rustc", &wasm).is_some_and(|dir| Path::new(&dir).is_dir()) {
        lacks.push(
            "Rust の wasm32-unknown-unknown（rustup target add wasm32-unknown-unknown）".into(),
        );
    }
    let lock = fs::read_to_string(root.join("Cargo.lock")).unwrap_or_default();
    let want = lock
        .split_once("name = \"wasm-bindgen\"\nversion = \"")
        .and_then(|(_, rest)| rest.split('"').next())
        .unwrap_or("?");
    let have = output("wasm-bindgen", &["--version"]);
    if have.as_deref().and_then(|text| text.split(' ').nth(1)) != Some(want) {
        lacks.push(format!(
            "wasm-bindgen {want}（今は{}。cargo install --locked wasm-bindgen-cli --version {want}）",
            have.map_or_else(|| "ない".into(), |have| format!(" {have}")),
        ));
    }
    lacks
}

/// debug の WASM は 80 MB 近くあり、スマホから見るには重いので、縮めた物（`<名前>.gz`）を横に置く。
/// 縮められなければ、そのまま配る。
fn shrink(web: &Path) {
    let _ = Command::new("gzip")
        .args(["-1", "--keep", "--force", "deck_web_bg.wasm"])
        .current_dir(web)
        .stderr(Stdio::null())
        .status();
}

/// 組み立ての様子。
#[derive(Clone)]
enum Phase {
    /// している最中（何をしているか）。
    Building(&'static str),
    Done,
    /// わけと、出力の最後。
    Failed(String),
}

/// いま配っているもの。
#[derive(Clone)]
pub struct Served {
    /// 組み立てごとに変わる名前。
    pub id: String,
    pub web: PathBuf,
    /// 見本のサーバーのポート。
    pub api: u16,
}

struct Inner {
    phase: Phase,
    served: Option<Served>,
    /// 最後に組み立てを始めたときのソース。
    tried: Option<Snapshot>,
}

/// `/web/` で見せるもの。
pub enum View {
    Page(Served),
    Building(&'static str),
    Failed(String),
}

pub struct Builder {
    plan: Plan,
    web: BTreeSet<String>,
    server: BTreeSet<String>,
    all: BTreeSet<String>,
    inner: Mutex<Inner>,
}

/// 組み立てる側だけが持つもの。
#[derive(Default)]
struct Parts {
    count: u64,
    /// いまの画面とサーバーを組み立てたときのソース。
    web: Option<Snapshot>,
    server: Option<Snapshot>,
    child: Option<Running>,
}

/// 動いている見本のサーバー。手放すと止める。
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Builder {
    pub fn new(plan: Plan) -> Self {
        let web = sources::crates_used_by(&plan.root, "deck-web");
        let server = sources::crates_used_by(&plan.root, "deck-service");
        Self {
            all: web.union(&server).cloned().collect(),
            web,
            server,
            plan,
            inner: Mutex::new(Inner {
                phase: Phase::Building("始めている"),
                served: None,
                tried: None,
            }),
        }
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn served(&self) -> Option<Served> {
        self.inner().served.clone()
    }

    pub fn view(&self) -> View {
        let inner = self.inner();
        match (&inner.phase, &inner.served) {
            (Phase::Failed(why), _) => View::Failed(why.clone()),
            (_, Some(served)) => View::Page(served.clone()),
            (Phase::Building(what), None) => View::Building(what),
            (Phase::Done, None) => View::Building("始めている"),
        }
    }

    /// いま配っている画面の名前（まだなければ空）と状態。ソースは聞かれたその場で見る（見張りが気づく
    /// 前の変更も `stale` になる）。
    pub fn state(&self) -> (String, &'static str) {
        // 先に見る。あとで見ると、組み立ての始まりと行き違いになった変更を見落とす。
        let now = sources::snapshot(&self.plan.root, &self.all);
        let inner = self.inner();
        let id = inner
            .served
            .as_ref()
            .map_or_else(String::new, |s| s.id.clone());
        let state = match inner.phase {
            Phase::Building(_) => "building",
            _ if inner.tried.as_ref() != Some(&now) => "stale",
            Phase::Failed(_) => "failed",
            Phase::Done => "ready",
        };
        (id, state)
    }

    /// `going` のあいだ、ソースを見張り続ける。終わったら見本のサーバーも止める。
    pub fn run(&self, going: impl Fn() -> bool) {
        let mut parts = Parts::default();
        let mut lacking = false;
        while going() {
            let now = sources::snapshot(&self.plan.root, &self.all);
            if lacking || self.inner().tried.as_ref() != Some(&now) {
                lacking = self.wait_for_tools(&now);
                if !lacking {
                    self.settle(now);
                    self.build(&mut parts);
                }
            } else if let Some(child) = &mut parts.child
                && let Ok(Some(status)) = child.0.try_wait()
            {
                parts.child = None;
                parts.server = None;
                self.fail(format!(
                    "見本のサーバーが終わった（{status}）。ソースを直すと起こし直す"
                ));
            }
            thread::sleep(if lacking { RECHECK } else { TICK });
        }
    }

    /// 道具が足りなければ、それを画面に出して `true`。
    fn wait_for_tools(&self, now: &Snapshot) -> bool {
        let lacks = (self.plan.missing)();
        if lacks.is_empty() {
            return false;
        }
        self.inner().tried = Some(now.clone());
        self.fail(format!(
            "この PC に、画面の組み立てに要る道具がない。入れると、このまま組み立て始める。\n・{}",
            lacks.join("\n・")
        ));
        true
    }

    /// 続けて保存されているあいだは待つ。
    fn settle(&self, mut before: Snapshot) {
        let until = Instant::now() + 20 * QUIET;
        while Instant::now() < until {
            thread::sleep(QUIET);
            let now = sources::snapshot(&self.plan.root, &self.all);
            if now == before {
                return;
            }
            before = now;
        }
    }

    fn fail(&self, why: String) {
        let mut inner = self.inner();
        let same = matches!(&inner.phase, Phase::Failed(before) if *before == why);
        if !same {
            eprintln!("組み立てられない：{why}");
        }
        inner.phase = Phase::Failed(why);
    }

    fn building(&self, what: &'static str) {
        println!("{what}");
        self.inner().phase = Phase::Building(what);
    }

    fn build(&self, parts: &mut Parts) {
        self.building("ほかの作業の組み立てが終わるのを待っている");
        let lock = File::create(&self.plan.lock).and_then(|file| file.lock().map(|()| file));
        // 鍵を待つあいだの変更も入るように、始める直前に見る。
        let (web, server) = {
            let mut inner = self.inner();
            inner.tried = Some(sources::snapshot(&self.plan.root, &self.all));
            (
                sources::snapshot(&self.plan.root, &self.web),
                sources::snapshot(&self.plan.root, &self.server),
            )
        };
        let began = Instant::now();
        let built = lock
            .map_err(|error| format!("{}: {error}", self.plan.lock.display()))
            .and_then(|_held| self.build_parts(parts, web, server));
        match built {
            Ok(served) => {
                println!("画面を差し替えた（{} 秒）", began.elapsed().as_secs());
                let mut inner = self.inner();
                inner.served = Some(served);
                inner.phase = Phase::Done;
            }
            Err(why) => self.fail(why),
        }
    }

    /// 変わった方だけを組み立てる。どちらかが失敗したら、いま配っているものを替えない。
    fn build_parts(
        &self,
        parts: &mut Parts,
        web: Snapshot,
        server: Snapshot,
    ) -> Result<Served, String> {
        let before = self.served();
        let work = &self.plan.work;
        fs::create_dir_all(work).map_err(|error| format!("{}: {error}", work.display()))?;
        let mut dir = before.as_ref().map(|s| s.web.clone());
        if dir.is_none() || parts.web.as_ref() != Some(&web) {
            // 開いている画面が読み終わるまで前の分を残すように、2つの場所を交互に使う。
            let next = work.join(if dir.as_ref().is_some_and(|dir| dir.ends_with("web-a")) {
                "web-b"
            } else {
                "web-a"
            });
            self.building("画面を組み立てている（初回は数分かかる）");
            self.command((self.plan.web)(&next), "画面")?;
            shrink(&next);
            dir = Some(next);
        }
        let mut api = before.map(|s| s.api);
        if parts.child.is_none() || parts.server.as_ref() != Some(&server) {
            self.building("見本のサーバーを組み立てている（初回は数分かかる）");
            self.command((self.plan.server)(), "見本のサーバー")?;
            let (child, port) = self.start_server()?;
            // 前のものは、ここで手放して止める。
            parts.child = Some(child);
            parts.server = Some(server);
            api = Some(port);
        }
        parts.web = Some(web);
        parts.count += 1;
        let at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |at| at.as_millis());
        let (Some(web), Some(api)) = (dir, api) else {
            return Err("組み立てた物が分からない".into());
        };
        Ok(Served {
            id: format!("{at}-{}", parts.count),
            web,
            api,
        })
    }

    /// コマンドを終わるまで待つ。失敗したら、出力の最後を返す。
    fn command(&self, mut command: Command, what: &str) -> Result<(), String> {
        let log = self.plan.work.join("build.log");
        let fail = |error: io::Error| format!("{what}の組み立てを始められない: {error}");
        let out = File::create(&log).map_err(fail)?;
        let status = command
            .stdin(Stdio::null())
            .stdout(out.try_clone().map_err(fail)?)
            .stderr(out)
            .status()
            .map_err(fail)?;
        if status.success() {
            return Ok(());
        }
        let bytes = fs::read(&log).unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        let tail = lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n");
        Err(format!("{what}の組み立てに失敗した（{status}）\n\n{tail}"))
    }

    /// 見本のサーバーを空いたポートで起こし、待ち受けるまで待つ。
    fn start_server(&self) -> Result<(Running, u16), String> {
        let fail = |error: io::Error| format!("見本のサーバーを起こせない: {error}");
        // 帯のほかのポートは作業のテストが使うので、OS が選ぶ空いたポートにする。
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .and_then(|listener| listener.local_addr())
            .map_err(fail)?
            .port();
        let mut child = Running(
            (self.plan.start)(port)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .spawn()
                .map_err(fail)?,
        );
        let until = Instant::now() + SERVER_START;
        while Instant::now() < until {
            if let Ok(Some(status)) = child.0.try_wait() {
                return Err(format!("見本のサーバーがすぐ終わった（{status}）"));
            }
            if TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_ok() {
                return Ok((child, port));
            }
            thread::sleep(Duration::from_millis(100));
        }
        Err("見本のサーバーが待ち受けない".into())
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::super::http;
    use super::*;

    /// 偽のリポジトリと、偽の組み立てで動く台本。
    struct Fixture {
        root: PathBuf,
        builder: Arc<Builder>,
        port: u16,
        going: Arc<AtomicBool>,
        running: Option<thread::JoinHandle<()>>,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir()
                .join(format!("deck-preview-test-{}-{name}", std::process::id()));
            for (file, text) in [
                ("Cargo.toml", ""),
                (
                    "crates/deck-web/Cargo.toml",
                    "[dependencies]\ndeck-api.workspace = true\n",
                ),
                ("crates/deck-web/index.html", "<p>one</p>"),
                ("crates/deck-api/Cargo.toml", ""),
                ("crates/deck-service/Cargo.toml", "deck-api = {}\n"),
                ("crates/deck-service/answer.txt", "api one"),
            ] {
                let file = root.join(file);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, text).unwrap();
            }
            let sh = |root: &Path, script: &str| {
                let mut command = Command::new("sh");
                command.current_dir(root).args(["-c", script]);
                command
            };
            let (a, b, c, d) = (root.clone(), root.clone(), root.clone(), root.clone());
            let builder = Arc::new(Builder::new(Plan {
                work: root.join("work"),
                lock: root.join("lock"),
                missing: Box::new(move || {
                    let lacks = a.join("lacks").exists();
                    lacks.then(|| "道具X".to_owned()).into_iter().collect()
                }),
                web: Box::new(move |out| {
                    let mut command = sh(
                        &b,
                        "while [ -e hold ]; do sleep 0.02; done
                         if grep BROKEN crates/deck-web/index.html; then echo 'error: <T>'; exit 1; fi
                         mkdir -p \"$OUT\" && cp crates/deck-web/index.html \"$OUT\"
                         echo wasm > \"$OUT/deck_web_bg.wasm\"",
                    );
                    command.env("OUT", out);
                    command
                }),
                server: Box::new(move || {
                    sh(&c, "mkdir -p api && cp crates/deck-service/answer.txt api")
                }),
                start: Box::new(move |port| {
                    let mut command = Command::new("python3");
                    command
                        .args(["-m", "http.server", "--bind", "127.0.0.1", "--directory"])
                        .arg(d.join("api"))
                        .arg(port.to_string())
                        .stderr(Stdio::null());
                    command
                }),
                root: root.clone(),
            }));
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            let served = Arc::clone(&builder);
            thread::spawn(move || http::serve(&listener, &served));
            Self {
                root,
                builder,
                port,
                going: Arc::new(AtomicBool::new(true)),
                running: None,
            }
        }

        fn start(mut self) -> Self {
            let (builder, going) = (Arc::clone(&self.builder), Arc::clone(&self.going));
            self.running = Some(thread::spawn(move || {
                builder.run(|| going.load(Ordering::SeqCst));
            }));
            self
        }

        fn write(&self, file: &str, text: &str) {
            fs::write(self.root.join(file), text).unwrap();
        }

        /// 応答の全部（頭も）。
        fn get(&self, target: &str, headers: &str) -> String {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port)).unwrap();
            write!(stream, "GET {target} HTTP/1.1\r\nHost: x\r\n{headers}\r\n").unwrap();
            let mut out = Vec::new();
            stream.read_to_end(&mut out).unwrap();
            String::from_utf8_lossy(&out).into_owned()
        }

        /// 今の `id` と状態。
        fn state(&self) -> (String, String) {
            let answer = self.get(http::BUILD_PATH, "");
            let body = answer.split_once("\r\n\r\n").unwrap().1;
            assert!(body.len() < 1024, "{body}");
            let body: serde_json::Value = serde_json::from_str(body).unwrap();
            assert_eq!(body["deck_build"], 1);
            let text = |key: &str| body[key].as_str().unwrap().to_owned();
            (text("id"), text("state"))
        }

        fn wait(&self, state: &str) -> String {
            let until = Instant::now() + Duration::from_secs(20);
            loop {
                let (id, now) = self.state();
                if now == state {
                    return id;
                }
                assert!(Instant::now() < until, "{state} にならない（{now}）");
                thread::sleep(Duration::from_millis(20));
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.going.store(false, Ordering::SeqCst);
            let _ = fs::remove_file(self.root.join("hold"));
            if let Some(running) = self.running.take() {
                let _ = running.join();
            }
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    /// 最初の組み立てが済むまでは「組み立て中」を返し、済んだら画面と見本のサーバーの返事を返す。
    #[test]
    fn answers_before_the_first_build_ends() {
        let deck = Fixture::new("first");
        deck.write("hold", "");
        let deck = deck.start();
        let page = deck.get("/web/", "");
        assert!(page.starts_with("HTTP/1.1 503 "), "{page}");
        assert!(page.contains("組み立て中"), "{page}");
        assert!(deck.get("/v2/state", "").starts_with("HTTP/1.1 503 "));
        assert_eq!(deck.wait("building"), "");
        fs::remove_file(deck.root.join("hold")).unwrap();
        assert_ne!(deck.wait("ready"), "");
        assert!(deck.get("/web/?theme=dark", "").contains("<p>one</p>"));
        assert!(deck.get("/answer.txt", "").contains("api one"));
        assert!(
            deck.get("/?theme=dark", "")
                .contains("Location: /web/?theme=dark\r\n")
        );
    }

    /// ソースを変えたら、その場で `stale`、組み立て中は前の `id` のまま、済んだら別の `id` になる。
    #[test]
    fn the_id_belongs_to_the_page_being_served() {
        let deck = Fixture::new("id").start();
        let first = deck.wait("ready");
        deck.write("hold", "");
        deck.write("crates/deck-web/index.html", "<p>two</p>");
        let (id, state) = deck.state();
        assert_ne!(state, "ready", "変えた直後");
        assert_eq!(id, first);
        assert_eq!(deck.wait("building"), first);
        assert!(deck.get("/web/", "").contains("<p>one</p>"));
        fs::remove_file(deck.root.join("hold")).unwrap();
        let second = deck.wait("ready");
        assert_ne!(second, first);
        assert!(deck.get("/web/", "").contains("<p>two</p>"));
        // 見張りより先に聞かれても、変わったと分かる。
        deck.going.store(false, Ordering::SeqCst);
        thread::sleep(2 * TICK);
        deck.write("crates/deck-api/new.rs", "");
        assert_eq!(deck.state(), (second, "stale".into()));
    }

    /// 失敗したら、`/web/` にわけを出し、`id` は変えない。直せば戻る。
    #[test]
    fn a_failed_build_is_shown_on_the_page() {
        let deck = Fixture::new("fail").start();
        let first = deck.wait("ready");
        deck.write("crates/deck-web/index.html", "BROKEN");
        assert_eq!(deck.wait("failed"), first);
        let page = deck.get("/web/", "");
        assert!(page.contains("error: &lt;T&gt;"), "{page}");
        deck.write("crates/deck-web/index.html", "<p>three</p>");
        assert_ne!(deck.wait("ready"), first);
        assert!(deck.get("/web/", "").contains("<p>three</p>"));
    }

    /// サーバーの側だけの変更でも作り直し、別の `id` にする。
    #[test]
    fn rebuilds_the_sample_server_too() {
        let deck = Fixture::new("server").start();
        let first = deck.wait("ready");
        deck.write("crates/deck-service/answer.txt", "api two!");
        thread::sleep(Duration::from_millis(10));
        assert_ne!(deck.wait("ready"), first);
        assert!(deck.get("/answer.txt", "").contains("api two!"));
    }

    /// 道具がなければ、何が要るかを出す。入ったら、そのまま組み立てる。
    #[test]
    fn says_which_tools_are_missing() {
        let deck = Fixture::new("tools");
        deck.write("lacks", "");
        let deck = deck.start();
        assert_eq!(deck.wait("failed"), "");
        assert!(deck.get("/web/", "").contains("・道具X"));
        fs::remove_file(deck.root.join("lacks")).unwrap();
        deck.wait("ready");
    }

    /// 縮めた WASM と、持っている分の使い回し。
    #[test]
    fn the_wasm_is_sent_small_and_once() {
        let deck = Fixture::new("cache").start();
        let id = deck.wait("ready");
        let wasm = "/web/deck_web_bg.wasm";
        assert!(deck.get(wasm, "").ends_with("\r\n\r\nwasm\n"));
        let zipped = deck.get(wasm, "Accept-Encoding: gzip\r\n");
        assert!(zipped.contains("Content-Encoding: gzip"), "{zipped}");
        let again = deck.get(wasm, &format!("If-None-Match: \"{id}\"\r\n"));
        assert!(again.starts_with("HTTP/1.1 304 "), "{again}");
        let other = deck.get(wasm, "If-None-Match: \"x\"\r\n");
        assert!(other.starts_with("HTTP/1.1 200 "), "{other}");
        for outside in ["/web/../lock", "/web/%2e%2e/lock", "/web//etc/hostname"] {
            let answer = deck.get(outside, "");
            assert!(answer.starts_with("HTTP/1.1 404 "), "{outside}: {answer}");
        }
    }

    /// Deck が読む `.deck/hooks.json` が、この example を起こす。
    #[test]
    fn the_hook_starts_this_example() {
        let file = repo_root().join(".deck/hooks.json");
        let hooks: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap();
        let command = hooks["preview"].as_str().unwrap();
        assert!(
            command.contains("-p deck-web --example preview"),
            "{command}"
        );
    }
}
