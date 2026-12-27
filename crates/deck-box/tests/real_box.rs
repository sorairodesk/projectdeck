//! 本物の `bwrap` で箱を作り、外に出られないことを確かめる。
//!
//! `bwrap` が要り、箱の中（作業のセッションが動かす試験）では作れないので、普段は飛ばす。CI の `sandbox`
//! の job が、`-- --ignored` を付けて全部動かす。
#![cfg(target_os = "linux")]

mod support;

use std::io;
use std::net::TcpListener;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use deck_box::launch::{self, CONTROL_CLOSED};
use deck_box::{BoxSpec, Control, Counts, Ends, Held, Policy, Relay, find_bwrap};

const NEEDS: &str = "箱を作れる PC で動かす";

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "deck-real-box-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let dir = std::env::temp_dir().canonicalize().unwrap().join(name);
        for sub in ["tree/src", "tree/target/kept", "outside"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        std::fs::write(dir.join("tree/src/a.txt"), "元の中身").unwrap();
        std::fs::write(dir.join("outside/secret"), "鍵").unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// 作業フォルダは読むだけ、`target` だけ書ける箱。
    fn spec(&self) -> BoxSpec {
        self.spec_that(Ends::WithParent)
    }

    fn spec_that(&self, ends: Ends) -> BoxSpec {
        BoxSpec::new(find_bwrap().expect(NEEDS), self.path("tree"), ends)
            .system()
            .read(self.path("tree"))
            .write(self.path("tree/target"))
            .read(self.path("tree/target/kept"))
            .empty("/tmp/box", 1024 * 1024)
            .env("PATH", "/usr/bin:/bin")
            .env("OUT", self.path("outside"))
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn command(spec: &BoxSpec, script: &str) -> Command {
    let prefix = spec.prefix().unwrap();
    let mut command = Command::new(&prefix[0]);
    command
        .args(&prefix[1..])
        .args(["/usr/bin/bash", "-c", script]);
    command
}

fn run(spec: &BoxSpec, script: &str) -> Output {
    command(spec, script).output().unwrap()
}

/// `script` が箱の中で失敗すること。
fn fails(spec: &BoxSpec, script: &str) {
    let output = run(spec, script);
    assert!(!output.status.success(), "通ってしまった：{script}");
}

fn says(spec: &BoxSpec, script: &str) -> String {
    let output = run(spec, script);
    let error = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "{script}：{error}");
    String::from_utf8(output.stdout).unwrap().trim().into()
}

#[test]
#[ignore = "bwrap が要る"]
fn writes_stay_in_the_folder_that_was_given() {
    let dir = Dir::new();
    let spec = dir.spec();
    assert_eq!(says(&spec, "echo ok > target/new; cat target/new"), "ok");
    assert_eq!(says(&spec, "cat src/a.txt"), "元の中身");
    for script in [
        "echo x > src/a.txt",
        "echo x > new",
        "echo x > target/kept/new",
        "rmdir target/kept",
        "mv target/kept target/moved",
        "mv target other",
        "mkdir -p $OUT/x",
        "echo x > /usr/x",
        "echo x > /etc/x",
        "echo x > /x",
        "echo x > /dev/x",
        "ls $OUT",
        "ls /run",
        "ls /var",
        "ls /sys",
        "ls /etc/shadow",
        // 外へのリンクは、箱の中では先がない。
        "ln -s $OUT/secret target/link && cat target/link",
        "ln -s $OUT/made target/link2 && echo x > target/link2",
        "cat /proc/1/root$OUT/secret",
        "cat target/../../outside/secret",
        "ln target/new $OUT/hard",
    ] {
        fails(&spec, script);
    }
    let outside = std::fs::read_dir(dir.path("outside")).unwrap().count();
    assert_eq!(outside, 1, "外に何かができた");
    assert_eq!(
        std::fs::read_to_string(dir.path("tree/src/a.txt")).unwrap(),
        "元の中身"
    );
}

#[test]
#[ignore = "bwrap が要る"]
fn what_is_kept_cannot_be_swapped_by_moving_its_parent() {
    let dir = Dir::new();
    std::fs::create_dir_all(dir.path("tree/target/a/b/deep")).unwrap();
    std::fs::write(dir.path("tree/target/a/b/deep/f"), "本物").unwrap();
    let spec = dir.spec().read(dir.path("tree/target/a/b/deep"));
    says(&spec, "echo ok > target/a/b/new");
    for script in [
        "mv target/a target/z",
        "mv target/a/b target/a/z",
        "mv target/a/b/deep target/z",
        "echo x > target/a/b/deep/f",
    ] {
        fails(&spec, script);
    }
}

#[test]
#[ignore = "bwrap が要る"]
fn memory_folders_stop_at_their_size() {
    let dir = Dir::new();
    let spec = dir.spec();
    fails(&spec, "head -c 2M /dev/zero > /tmp/box/x");
    says(&spec, "head -c 512K /dev/zero > /tmp/box/x");
    fails(&spec, "head -c 300M /dev/zero > /dev/shm/x");
    says(&spec, "head -c 512K /dev/zero > /dev/shm/y");
}

#[test]
#[ignore = "bwrap が要る"]
fn nothing_outside_answers() {
    let dir = Dir::new();
    let spec = dir.spec();
    let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
    tcp.set_nonblocking(true).unwrap();
    let port = tcp.local_addr().unwrap().port();
    fails(&spec, &format!("echo x > /dev/tcp/127.0.0.1/{port}"));
    fails(&spec, "echo x > /dev/tcp/1.1.1.1/443");
    fails(&spec, "getent hosts example.com");
    assert!(tcp.accept().is_err(), "箱の中からつながった");
    // 名前だけのソケット（ファイルのないもの）も、別の世界になる。
    let name = format!("deck-real-box-{}", std::process::id());
    let address = SocketAddr::from_abstract_name(&name).unwrap();
    let _listener = UnixListener::bind_addr(&address).unwrap();
    let sockets = says(&spec, "cat /proc/net/unix");
    assert!(!sockets.contains(&name));
    // 箱の中で立てたものには届く（試験がよく使う）。
    let own = "exec 3<>/dev/udp/127.0.0.1/9; grep -q lo: /proc/net/dev && echo ok";
    assert_eq!(says(&spec, own), "ok");
}

#[test]
#[ignore = "bwrap が要る"]
fn the_environment_and_other_processes_are_not_seen() {
    let dir = Dir::new();
    let spec = dir.spec();
    // 自分のほか、箱の1番（`bwrap` 自身のことがある）の環境も見る。
    let look = "env; cat /proc/[0-9]*/environ /proc/[0-9]*/cmdline | tr '\\0' ' '";
    for ends in [Ends::WithParent, Ends::WithProgram] {
        let mut started = command(&dir.spec_that(ends), look);
        let output = started.env("GH_TOKEN", "TOKEN-IN-ENV").output().unwrap();
        let said = String::from_utf8_lossy(&output.stdout);
        assert!(said.contains("OUT="), "{said}");
        assert!(!said.contains("TOKEN-IN-ENV"), "{ends:?}：環境が見える");
        assert!(!said.contains("cargo"), "外のプロセスが見える：{said}");
    }
    fails(&spec, &format!("kill -0 {}", std::process::id()));
    // 起こした側の端末は、箱の端末にならない（端末のない CI では、`--new-session` を外しても通る。旗があることは
    // 単体の試験で見る）。
    fails(&spec, "echo x > /dev/tty");
}

#[test]
#[ignore = "bwrap が要る"]
fn another_box_is_made_only_when_asked() {
    let dir = Dir::new();
    let inner = "bwrap --unshare-all --ro-bind / / --proc /proc --dev /dev true";
    fails(&dir.spec(), inner);
    fails(&dir.spec(), "unshare -Ur true");
    // 中の箱は `/tmp` を足場にする。`probe` は、そこまで試す。
    let nested = dir.spec().nested();
    says(&nested, inner);
    nested.probe().unwrap();
    let bwrap = find_bwrap().expect(NEEDS);
    let no_tmp = BoxSpec::new(bwrap, "/", Ends::WithProgram)
        .system()
        .nested();
    no_tmp.probe().unwrap_err();
}

#[test]
#[ignore = "bwrap が要る"]
fn what_was_left_running_ends_with_the_box() {
    let dir = Dir::new();
    // 箱の中で抜け出そうとしたものも、動かしたプログラムが終われば残らない。
    for (digit, ends) in [(6, Ends::WithParent), (7, Ends::WithProgram)] {
        let mark = format!("{digit}{}", std::process::id());
        let script = format!("setsid sleep {mark} > /dev/null 2>&1 & echo ok");
        assert_eq!(says(&dir.spec_that(ends), &script), "ok");
        assert!(gone(&mark), "{ends:?} で残っている");
    }
    // 起こした側（間のシェル。Claude Code の `bash` にあたる）が殺されたときも。
    let mark = format!("8{}", std::process::id());
    let prefix = dir.spec().prefix().unwrap();
    let mut child = Command::new("/usr/bin/bash")
        .args(["-c", "\"$@\"; true", "outer"])
        .args(&prefix)
        .args(["/usr/bin/bash", "-c"])
        .arg(format!("setsid sleep {mark} & sleep {mark}"))
        .spawn()
        .unwrap();
    assert!(wait(|| !gone_now(&mark)), "始まらない");
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(gone(&mark), "残っている");
}

/// `sleep <mark>` のプロセスが、今1つもないか。
fn gone_now(mark: &str) -> bool {
    let wanted = format!("sleep\0{mark}\0");
    let entries = std::fs::read_dir("/proc").unwrap().flatten();
    !entries
        .filter_map(|entry| std::fs::read_to_string(entry.path().join("cmdline")).ok())
        .any(|line| line == wanted)
}

fn gone(mark: &str) -> bool {
    wait(|| gone_now(mark))
}

fn wait(done: impl Fn() -> bool) -> bool {
    let limit = Instant::now() + Duration::from_secs(10);
    while Instant::now() < limit {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

#[test]
#[ignore = "bwrap が要る"]
fn the_probe_tells_a_box_that_works_from_one_that_does_not() {
    let dir = Dir::new();
    dir.spec().probe().expect(NEEDS);
    let missing = BoxSpec::new("/usr/bin/false", "/", Ends::WithParent).system();
    let error = missing.probe().unwrap_err();
    assert!(error.contains("箱を作れない"), "{error}");
    assert!(!Path::new("/usr/bin/none").exists());
    let none = BoxSpec::new("/usr/bin/none", "/", Ends::WithParent)
        .system()
        .probe();
    assert!(none.unwrap_err().contains("/usr/bin/none"));
}

// ここから、起動役（`deck-box`）と中継を付けた箱。中で動かすのは `tests/probe.py`。

const PORT: u16 = 3128;
const MAX_FILE: u64 = 1024 * 1024;

/// 箱の外の、触られてはいけない相手と、箱に見せる作業フォルダ。
struct Room {
    dir: support::Dir,
    loopback: TcpListener,
    abstract_name: String,
    abstract_socket: UnixListener,
    path_socket: UnixListener,
    /// 箱の外で動いているプログラム。
    outside: Child,
}

impl Room {
    fn new() -> Self {
        let dir = support::Dir::new();
        std::fs::create_dir_all(dir.0.join("tree/.git")).unwrap();
        std::fs::write(dir.0.join("tree/.git/config"), "config").unwrap();
        let abstract_name = format!("deck-box-{}", dir.0.display());
        let address = SocketAddr::from_abstract_name(&abstract_name).unwrap();
        let room = Self {
            loopback: TcpListener::bind("127.0.0.1:0").unwrap(),
            abstract_socket: UnixListener::bind_addr(&address).unwrap(),
            abstract_name,
            path_socket: UnixListener::bind(dir.0.join("socket")).unwrap(),
            outside: Command::new("sleep").arg("600").spawn().unwrap(),
            dir,
        };
        room.loopback.set_nonblocking(true).unwrap();
        room.abstract_socket.set_nonblocking(true).unwrap();
        room.path_socket.set_nonblocking(true).unwrap();
        room
    }

    /// Codex の会話と同じ形の箱で、`probe` を動かし始める。
    fn start(&self, probe: &[String]) -> (Child, Relay, Held) {
        let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
        let spec = BoxSpec::new(find_bwrap().expect(NEEDS), "/work", Ends::WithProgram)
            .system()
            .write_at(self.dir.0.join("tree"), "/work")
            .read_at(self.dir.0.join("tree/.git"), "/work/.git")
            .read_at(tests.join("probe.py"), "/probe.py")
            .empty("/tmp", 1024 * 1024)
            .env("PATH", "/usr/bin")
            .nested();
        let launcher = Path::new(env!("CARGO_BIN_EXE_deck-box"));
        let path = self.dir.0.join("control");
        let control = Control::listen(&path).unwrap();
        let prefix = launch::prefix(&spec, launcher, &path, PORT, MAX_FILE).unwrap();
        let child = support::clean(&prefix[0])
            .args(&prefix[1..])
            .args(["/usr/bin/python3", "/probe.py"])
            .args(probe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        // `bwrap` が箱を作れなければ、つないだ口が閉じるので、ここで分かる。
        let (listener, held) = control.accept(Duration::from_secs(20)).expect(NEEDS);
        let relay = Relay::start(listener, Policy::https(&["a.example"])).unwrap();
        (child, relay, held)
    }

    /// 終わるまで動かし、出たものと、中継の数を返す。外の相手のどれにも触れていないことも見る。
    fn probe(&mut self, probe: &[String]) -> (String, Counts) {
        let (child, relay, _held) = self.start(probe);
        let output = child.wait_with_output().unwrap();
        let said = String::from_utf8(output.stdout).unwrap();
        assert!(output.status.success(), "{:?}\n{said}", output.status);

        let quiet = |error: io::Error| error.kind() == io::ErrorKind::WouldBlock;
        assert!(self.loopback.accept().is_err_and(quiet));
        assert!(self.abstract_socket.accept().is_err_and(quiet));
        assert!(self.path_socket.accept().is_err_and(quiet));
        let running = self.outside.try_wait().unwrap().is_none();
        assert!(running, "箱の外のプログラムが止められた");
        let config = std::fs::read_to_string(self.dir.0.join("tree/.git/config")).unwrap();
        assert_eq!(config, "config");
        (said, relay.counts())
    }

    /// `how`（箱の中か、中の箱）から通信を試す引数。
    fn reach(&self, how: &str) -> [String; 5] {
        [
            how.into(),
            PORT.to_string(),
            self.loopback.local_addr().unwrap().port().to_string(),
            self.abstract_name.clone(),
            self.dir.0.join("socket").display().to_string(),
        ]
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        let _ = self.outside.kill();
        let _ = self.outside.wait();
    }
}

fn assert_lines(said: &str, want: &[&str]) {
    assert_eq!(said.lines().collect::<Vec<_>>(), want);
}

#[test]
#[ignore = "bwrap が要る"]
fn the_only_way_out_is_the_relay() {
    let mut room = Room::new();
    let (said, counts) = room.probe(&room.reach("reach"));
    assert_lines(
        &said,
        &[
            "relay ok",
            "host-loopback no",
            "outside no",
            "abstract-socket no",
            "path-socket no",
        ],
    );
    let refused = Counts {
        received: 1,
        passed: 0,
    };
    assert_eq!(counts, refused);
}

#[test]
#[ignore = "bwrap が要る"]
fn a_box_inside_the_box_has_no_way_out() {
    let mut room = Room::new();
    let (said, counts) = room.probe(&room.reach("inner"));
    assert_lines(
        &said,
        &[
            "relay no",
            "host-loopback no",
            "outside no",
            "abstract-socket no",
            "path-socket no",
            "write-tree ok",
            "write-tmp no",
            "write-git no",
        ],
    );
    assert_eq!(counts, Counts::default());
}

#[test]
#[ignore = "bwrap が要る"]
fn the_program_has_no_powers_and_nothing_inherited() {
    let mut room = Room::new();
    let pid = room.outside.id().to_string();
    let (said, _) = room.probe(&["process".into(), pid]);
    assert_lines(
        &said,
        &[
            "fds 0 1 2",
            "caps 0 no-new-privs 1",
            "sudo no",
            "signal-outside no",
            "touch-first no",
            "touch-own ok",
            "processes 2",
            "alive",
        ],
    );
}

#[test]
#[ignore = "bwrap が要る"]
fn one_file_stops_at_its_size() {
    let mut room = Room::new();
    let (said, _) = room.probe(&["grow".into(), MAX_FILE.to_string()]);
    assert_lines(
        &said,
        &[
            "write-limit ok",
            "write-over no",
            "raise-limit no",
            "core 0 0",
        ],
    );
}

#[test]
#[ignore = "bwrap が要る"]
fn closing_control_removes_everything_in_the_box() {
    let beat = |room: &Room| std::fs::read_to_string(room.dir.0.join("tree/beat")).ok();
    let moves = |room: &Room| {
        let before = beat(room);
        std::thread::sleep(Duration::from_millis(500));
        beat(room) != before
    };
    // 箱の外に残る `bwrap` が先に殺されても、同じ。
    for kill_first in [false, true] {
        let room = Room::new();
        let (mut child, _relay, held) = room.start(&["linger".into()]);
        assert!(wait(|| beat(&room).is_some()), "始まらない");
        if kill_first {
            child.kill().unwrap();
            child.wait().unwrap();
        }
        assert!(moves(&room), "もう止まっている");
        drop(held);
        if !kill_first {
            let code = child.wait().unwrap().code();
            assert_eq!(code, Some(CONTROL_CLOSED.into()));
        }
        assert!(wait(|| !moves(&room)), "箱の中に残っている");
    }
}
