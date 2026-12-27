//! 起動役の試験（`bwrap` なし）。`run` が替わる先を、`bwrap` の代わりに `init` かシェルにする。
#![cfg(target_os = "linux")]

mod support;

use std::fs;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use deck_box::launch::{CONTROL_CLOSED, NOT_STARTED};
use deck_box::{Control, Held};
use support::Dir;

const DECK_BOX: &str = env!("CARGO_BIN_EXE_deck-box");
const WAIT: Duration = Duration::from_secs(20);

/// 箱の1番の代わりに直に動かす `init`。この後ろに、動かす物を続ける。
const INIT: [&str; 7] = [
    DECK_BOX,
    "init",
    "--port",
    "0",
    "--max-file",
    "1048576",
    "--",
];

struct Bench(Dir);

impl Bench {
    fn new() -> Self {
        Self(Dir::new())
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.0.join(name)
    }

    /// `deck-box run … -- <program>` を起こす準備。
    fn run(&self, program: &[&str]) -> Command {
        let mut command = support::clean(DECK_BOX);
        command.args(["run", "--control"]);
        command.arg(self.path("control")).arg("--").args(program);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    /// `run` から `init` を通して、`script` を動かす準備。
    fn init(&self, script: &str) -> Command {
        self.run(&[&INIT[..], &["/bin/sh", "-c", script]].concat())
    }

    /// 起こして、待ち受けを受け取る。
    fn start(&self, command: &mut Command) -> (Child, TcpListener, Held) {
        let control = Control::listen(self.path("control")).unwrap();
        let child = command.spawn().unwrap();
        let (listener, held) = control.accept(WAIT).unwrap();
        (child, listener, held)
    }

    /// 終わるまで動かす。
    fn finish(&self, script: &str) -> Output {
        let (child, _listener, _held) = self.start(&mut self.init(script));
        child.wait_with_output().unwrap()
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim().to_owned()
}

/// 終わるのを待つ。返すのは終わりの値。
fn code(child: &mut Child) -> i32 {
    let end = Instant::now() + WAIT;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code().unwrap();
        }
        assert!(Instant::now() < end, "終わらない");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn the_end_of_the_program_is_passed_on() {
    let bench = Bench::new();
    assert_eq!(bench.finish("exit 0").status.code(), Some(0));
    assert_eq!(bench.finish("exit 7").status.code(), Some(7));
    assert_eq!(bench.finish("kill -9 $$").status.code(), Some(128 + 9));
}

#[test]
fn the_program_gets_the_real_standard_streams_and_nothing_else() {
    let bench = Bench::new();
    let mut command = bench.init("cat; echo err >&2; ls /proc/$$/fd");
    let (mut child, _listener, _held) = bench.start(command.stdin(Stdio::piped()));
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"from deck\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(text(&out.stdout), "from deck\n0\n1\n2");
    assert_eq!(text(&out.stderr), "err");
}

#[test]
fn the_listener_is_handed_over_and_not_kept() {
    let bench = Bench::new();
    let (mut child, listener, held) = bench.start(&mut bench.init("echo ready; sleep 10"));
    let at = listener.local_addr().unwrap();
    let mut ready = [0; 6];
    child
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut ready)
        .unwrap();

    let mut client = TcpStream::connect(at).unwrap();
    client.write_all(b"hi").unwrap();
    let mut got = [0; 2];
    listener.accept().unwrap().0.read_exact(&mut got).unwrap();
    assert_eq!(&got, b"hi");
    // 渡した側が持ったままなら、こちらで閉じてもつながる。
    drop(listener);
    // ほかの試験が子を起こす途中は、その子が口の写しを持っていることがある。
    let end = Instant::now() + WAIT;
    while TcpStream::connect(at).is_ok() {
        assert!(Instant::now() < end, "待ち受けが残っている");
        std::thread::sleep(Duration::from_millis(10));
    }

    drop(held);
    assert_eq!(code(&mut child), CONTROL_CLOSED.into());
}

#[test]
fn it_ends_as_soon_as_control_closes() {
    let bench = Bench::new();
    let (mut child, _listener, held) = bench.start(&mut bench.init("echo $$; exec sleep 60"));
    let mut pid = [0; 16];
    let count = child.stdout.as_mut().unwrap().read(&mut pid).unwrap();
    let start = Instant::now();
    drop(held);
    assert_eq!(code(&mut child), CONTROL_CLOSED.into());
    assert!(start.elapsed() < Duration::from_secs(5));
    // 箱の外では1番ではないので、動かした物は残る。片付ける。
    Command::new("kill")
        .arg(text(&pid[..count]))
        .status()
        .unwrap();
}

#[test]
fn the_program_cannot_touch_the_launcher() {
    let bench = Bench::new();
    // `exe` を読む許しは、`ptrace` と同じ決まり。親（`$PPID`）が起動役で、`$$` は動かす物の1つ。
    let script =
        r#"for p in $PPID $$; do readlink "/proc/$p/exe" >/dev/null && echo yes || echo no; done"#;
    let inner = bench.init(script);
    // 管理者として試すときは、何にでも触れる権限を先に外す。
    let mut command = support::clean("/bin/sh");
    command.args([
        "-c",
        r#"[ "$(id -u)" = 0 ] && exec setpriv --bounding-set -sys_ptrace "$@"; exec "$@""#,
        "sh",
    ]);
    command.arg(inner.get_program()).args(inner.get_args());
    command.stdin(Stdio::null()).stdout(Stdio::piped());
    let (child, _listener, _held) = bench.start(&mut command);
    let out = child.wait_with_output().unwrap();
    assert_eq!(text(&out.stdout), "no\nyes");
}

#[test]
fn files_stop_at_the_size_and_no_core_is_left() {
    let bench = Bench::new();
    let file = bench.path("file");
    let write = |size: &str| {
        let script = format!("head -c {size} /dev/zero > {}", file.display());
        bench.finish(&script).status.success()
    };
    assert!(write("1M"));
    assert!(!write("2M"));
    assert_eq!(fs::metadata(&file).unwrap().len(), 1 << 20);
    // 動かした物が自分で上げることもできない（管理者は別）。
    let said = text(&bench.finish("cat /proc/self/limits").stdout);
    let limit = |name: &str| {
        let line = said.lines().find_map(|line| line.strip_prefix(name));
        let words: Vec<_> = line.unwrap().split_whitespace().take(2).collect();
        words.join(" ")
    };
    assert_eq!(limit("Max file size"), "1048576 1048576");
    assert_eq!(limit("Max core file size"), "0 0");
}

#[test]
fn orphans_are_reaped() {
    let bench = Bench::new();
    // 親（`$PPID`＝起動役）に引き取られ、先に終わる孫を3つ作る。
    let out = bench.finish(
        r#"
        for n in 1 2 3; do (sh -c 'sleep 0.2; ps -o ppid= -p $$ 2>/dev/null || cut -d" " -f4 /proc/$$/stat' &) ; done
        sleep 1.5
        for f in /proc/[0-9]*/stat; do
          rest=$(sed 's/.*) //' "$f" 2>/dev/null) || continue
          set -- $rest
          [ "$2" = "$PPID" ] && [ "$1" = Z ] && echo zombie
        done
        echo "parent $PPID"
        "#,
    );
    let out = text(&out.stdout);
    let lines: Vec<&str> = out.lines().map(str::trim).collect();
    let parent = lines.last().unwrap().strip_prefix("parent ").unwrap();
    assert_eq!(
        lines[..lines.len() - 1],
        [parent; 3],
        "孤児の親は起動役で、終わった後に残らない"
    );
}

#[test]
fn what_arrives_on_control_is_not_used() {
    let bench = Bench::new();
    let listener = UnixListener::bind(bench.path("control")).unwrap();
    let mut child = bench.init("sleep 0.5; echo done").spawn().unwrap();
    let (mut control, _) = listener.accept().unwrap();
    control.write_all(b"exit\n").unwrap();
    assert_eq!(code(&mut child), 0);
}

/// `run` が替わる先を、`init` を起こすシェルにする。
fn around<'a>(shell: &'a str, script: &'a str) -> Vec<&'a str> {
    let sh = ["/bin/sh", "-c"];
    [&sh[..], &[shell, "sh"], &INIT, &sh, &[script]].concat()
}

#[test]
fn nothing_starts_without_deck() {
    let bench = Bench::new();
    let mark = bench.path("started");
    let script = format!("touch {}", mark.display());
    let around = |shell| around(shell, &script);

    // つないだ後、待ち受けを渡す前に閉じられた。
    let listener = UnixListener::bind(bench.path("control")).unwrap();
    let go = bench.path("go");
    let slow = format!(
        r#"until [ -e {} ]; do sleep 0.02; done; exec "$@""#,
        go.display()
    );
    let mut child = bench.run(&around(&slow)).spawn().unwrap();
    let (control, _) = listener.accept().unwrap();
    control.shutdown(Shutdown::Both).unwrap();
    fs::write(go, "").unwrap();
    assert_eq!(code(&mut child), NOT_STARTED.into());

    // 待っている Deck がいない。
    fs::remove_file(bench.path("control")).unwrap();
    let out = bench.run(&["/bin/sh", "-c", &script]).output().unwrap();
    assert_eq!(out.status.code(), Some(NOT_STARTED.into()));
    assert!(!mark.exists());
}

#[test]
fn a_leaked_descriptor_stops_the_start() {
    let bench = Bench::new();
    let mark = bench.path("started");
    let script = format!("touch {}", mark.display());
    // `run` の後、`init` の前に漏れた形（`bwrap` か Deck の漏れの代わり）。
    let around = |shell| around(shell, &script);
    let leak = r#"exec 7</dev/null; exec "$@""#;
    let _control = Control::listen(bench.path("control")).unwrap();
    let out = bench.run(&around(leak)).output().unwrap();
    assert_eq!(out.status.code(), Some(NOT_STARTED.into()));
    assert!(
        text(&out.stderr).contains("余分な口を引き継いでいる: 7"),
        "{}",
        text(&out.stderr)
    );
    assert!(!mark.exists());
}

#[test]
fn wrong_usage_starts_nothing() {
    let init = |args: &[&str]| {
        let out = Command::new(DECK_BOX)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(NOT_STARTED.into()), "{args:?}");
        text(&out.stderr)
    };
    for args in [
        &[][..],
        &["run"],
        &["run", "--control", "/x", "--"],
        &["run", "--control", "/x", "/bin/true", "x"],
        &["run", "--port", "1", "--", "/bin/true"],
        &["init", "--port", "0", "--", "/bin/true"],
        &["init", "--port", "0", "--max-file", "--", "/bin/true"],
        &["init", "--port", "x", "--max-file", "1", "--", "/bin/true"],
        &[
            "init",
            "--port",
            "65536",
            "--max-file",
            "1",
            "--",
            "/bin/true",
        ],
    ] {
        assert!(init(args).contains("使い方が違う"), "{args:?}");
    }
    assert!(init(&["run", "--control", "/x", "--", "bwrap"]).contains("絶対の道のり"));
    // `run` を通らずに起こした。
    let said = init(&[&INIT[1..], &["/bin/true"]].concat());
    assert!(!said.contains("使い方が違う"), "{said}");
}
