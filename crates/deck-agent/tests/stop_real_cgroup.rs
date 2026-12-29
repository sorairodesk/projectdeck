//! #773：本物の cgroup v2 で、実行ごとの停止の証拠を確かめる。委任されたユニットの中でだけ動くので、普段は飛ばす。
//!
//! ```sh
//! cargo test -p deck-agent --test stop_real_cgroup --no-run   # 出力に試験の実行ファイルの場所が出る
//! systemd-run --user --wait --pipe --collect -p Delegate=yes -p KillMode=mixed -E DECK_EXEC_CGROUP=1 \
//!     <実行ファイル> --ignored --test-threads=1
//! ```
//!
//! 本体をユニットの1段下で動かす形は、`-p DelegateSubgroup=deck -E DECK_TEST_DELEGATE_SUBGROUP=deck` を足す
//! （systemd 254 以上）。CI は両方の形で回す。
//!
//! ユニットは試験の終わりに消える。中で起こしたプロセスと cgroup が残っていないことも、試験が確かめる。

#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use deck_agent::{
    AgentRuntime, BotStopEvidence, BotStopRequest, ClaudeRuntime, CliLauncher, CliWriter,
    ExecCgroup, ExecMode, ExecPaths, FakeKernel, LaunchSpec, ProcessCliLauncher, ProcessState,
    StopOp, StopPort, TreeState, observe_process, observe_tree, scope_digest,
};
use deck_api::{HostId, SessionId};

const NEEDS_UNIT: &str = "委任されたユニットの中で動かす（ファイルの先頭の手順）";

/// 起こし直した試験の実行ファイルに、Service の役を頼む変数。値は作業フォルダ。
const SERVICE_ENV: &str = "DECK_TEST_CGROUP_SERVICE";
const SERVICE_KIND_ENV: &str = "DECK_TEST_CGROUP_SERVICE_KIND";

fn ready() -> ExecCgroup {
    let exec = ExecCgroup::detect();
    assert_eq!(
        exec.mode(),
        ExecMode::Ready,
        "{NEEDS_UNIT}: {:?}",
        exec.reason()
    );
    exec
}

fn cgroup(path: &str) -> PathBuf {
    Path::new("/sys/fs/cgroup").join(path.trim_start_matches('/'))
}

fn work_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("deck-cgroup-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// `/proc/<pid>/stat` の（状態、親）。
fn process(pid: u32) -> Option<(char, u32)> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let mut rest = stat.rsplit_once(')')?.1.split_whitespace();
    Some((rest.next()?.chars().next()?, rest.next()?.parse().ok()?))
}

fn children(parent: u32) -> Vec<(u32, char)> {
    fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter_map(|pid| {
            process(pid)
                .filter(|(_, p)| *p == parent)
                .map(|p| (pid, p.0))
        })
        .collect()
}

/// cgroup とその配下にいる全員。
fn members(dir: &Path) -> Vec<u32> {
    let mut found: Vec<u32> = fs::read_to_string(dir.join("cgroup.procs"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.parse().ok())
        .collect();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.path().is_dir() {
            found.extend(members(&entry.path()));
        }
    }
    found
}

/// 実行役が残すもの。`$1` は自分のフォルダ。動き続けるものは、始まったら `$1/left` を作る。
const LEAVINGS: [(&str, &str); 5] = [
    ("背景の子", "sleep 300 & touch \"$1/left\""),
    (
        "setsid",
        "setsid sh -c 'touch \"$1/left\"; exec sleep 300' x \"$1\" &",
    ),
    (
        "二重 fork",
        "( setsid sh -c 'touch \"$1/left\"; sleep 300 & exit' x \"$1\" & )",
    ),
    (
        "信号を無視",
        "setsid sh -c 'trap \"\" HUP INT TERM; touch \"$1/left\"; while :; do sleep 1; done' x \"$1\" &",
    ),
    ("fork を繰り返す", "setsid \"$1/chain\" \"$1\" 0 &"),
];

/// 自分の下の cgroup を作って移りながら、次の自分を起こしては終わる。
const CHAIN: &str = r#"own=$(sed -n 's/^0:://p' /proc/self/cgroup)
base=/sys/fs/cgroup${own%/m[01]}
mkdir -p "$base/m$2" && echo $$ > "$base/m$2/cgroup.procs"
touch "$1/left"
sleep 0.01
setsid "$0" "$1" $((1 - $2)) &"#;

struct Running {
    runtime: ClaudeRuntime,
    port: StopPort,
    root: PathBuf,
    dir: PathBuf,
}

impl Running {
    /// 実行役は、自分の作業フォルダの `leave` を動かし、`exit` があれば終わり、なければ標準入力が閉じるまで待つ。
    fn new(exec: &ExecCgroup, dir: PathBuf) -> Self {
        let program = dir.join("claude");
        script(
            &program,
            "if [ \"$1\" = --version ]; then echo '2.0.0 (Claude Code)'; exit 0; fi\n\
             [ -f leave ] && . ./leave\n\
             touch ran\n\
             [ -f exit ] && exit 0\n\
             cat > /dev/null",
        );
        let port = StopPort::new(1);
        let launcher = ProcessCliLauncher::default()
            .with_program(program)
            .with_exec_cgroup(exec);
        let runtime = ClaudeRuntime::new(launcher, HostId("test".into()))
            .with_stop_port(port.clone())
            .with_close_grace(Duration::from_secs(5));
        Self {
            runtime,
            port,
            root: cgroup(exec.exec_root().unwrap()),
            dir,
        }
    }

    fn start(&mut self, id: &str, leave: Option<&str>, exits: bool) -> u32 {
        let dir = self.dir.join(id);
        fs::create_dir_all(&dir).unwrap();
        script(&dir.join("chain"), CHAIN);
        if let Some(leave) = leave {
            fs::write(
                dir.join("leave"),
                format!("set -- \"{}\"\n{leave}\n", dir.display()),
            )
            .unwrap();
        }
        if exits {
            fs::write(dir.join("exit"), "").unwrap();
        }
        let mut spec = LaunchSpec::work(&dir);
        spec.session_id = Some(SessionId(id.into()));
        let pid = self.runtime.start(spec).unwrap().pid;
        until("実行役が動かない", || dir.join("ran").exists());
        if leave.is_some() {
            until("残すものが動かない", || dir.join("left").exists());
        }
        pid
    }

    fn ask(&self, id: &str, op: StopOp) -> BotStopEvidence {
        let known = self.port.known();
        let (registered, _, _) = known
            .iter()
            .find(|(registered, _, _)| registered.execution_id == id)
            .unwrap();
        let request = BotStopRequest {
            request_id: format!("{id}-{op:?}"),
            stop_generation: 1,
            execution_id: id.into(),
            execution_generation: registered.execution_generation,
            service_boot: registered.service_boot,
            scope_digest: scope_digest(&[&self.dir.join(id).to_string_lossy(), id]),
            op,
        };
        self.port
            .request(request, Instant::now() + Duration::from_secs(20))
            .unwrap()
    }

    /// 終わったあとに、プロセス・ゾンビ・cgroup が残っていない。
    fn nothing_is_left(&self, what: &str) {
        until(&format!("{what}: cgroup が残った"), || {
            fs::read_dir(&self.root)
                .unwrap()
                .flatten()
                .all(|entry| !entry.path().is_dir())
        });
        assert_eq!(
            children(std::process::id()),
            [],
            "{what}: 子かゾンビが残った"
        );
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = fs::write(self.root.join("cgroup.kill"), "1");
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// 残し方5種 × 通常の終了・強制終了。残っている間は証拠にならず、終えれば全員が消えて証拠になる。
#[test]
#[ignore = "委任されたユニットの中で動かす"]
fn every_kind_of_leftover_is_seen_and_ended() {
    let exec = ready();
    let mut running = Running::new(&exec, work_dir("leavings"));
    for (at, (what, leave)) in LEAVINGS.into_iter().enumerate() {
        for forced in [false, true] {
            let what = format!("{what}（{}）", if forced { "強制" } else { "通常" });
            let id = format!("exec-{at}-{forced}");
            // 強制終了は、直接の子が先に終わって子孫だけが残ったところに当てる。
            let leader = running.start(&id, Some(leave), forced);
            if forced {
                until("直接の子が終わらない", || {
                    process(leader).is_none_or(|(state, _)| state == 'Z')
                });
            }
            let early = running.ask(&id, StopOp::CapabilityCheck);
            assert!(!early.proves_no_write(), "{what}: {early:?}");
            assert!(!members(&running.root).is_empty(), "{what}");
            if forced {
                let done = running.ask(&id, StopOp::Terminate);
                assert!(done.proves_no_write(), "{what}: {done:?}");
                let _ = running.runtime.close(&SessionId(id.clone()));
            } else {
                running.runtime.close(&SessionId(id.clone())).unwrap();
            }
            let after = running.ask(&id, StopOp::CapabilityCheck);
            assert!(after.proves_no_write(), "{what}: {after:?}");
            running.nothing_is_left(&what);
        }
    }
}

/// Codex の上限のためにコントローラーを有効にした後も、Claude の実行は止まり、上限は付かない。1段下の形だけで見る。
#[test]
#[ignore = "委任されたユニットの中で動かす"]
fn a_claude_run_still_stops_after_codex_limits_are_enabled() {
    if std::env::var_os("DECK_TEST_DELEGATE_SUBGROUP").is_none_or(|name| name.is_empty()) {
        return;
    }
    let exec = ready();
    assert_eq!(exec.codex_limits(), Ok(()));
    let mut running = Running::new(&exec, work_dir("limited"));
    running.start("after", Some(LEAVINGS[1].1), false);
    let cell = fs::read_dir(&running.root)
        .unwrap()
        .flatten()
        .find(|entry| entry.path().is_dir())
        .unwrap()
        .path();
    let limit = fs::read_to_string(cell.join("memory.max")).unwrap();
    assert_eq!(limit.trim(), "max");
    let done = running.ask("after", StopOp::Terminate);
    assert!(done.proves_no_write(), "{done:?}");
    let _ = running.runtime.close(&SessionId("after".into()));
    running.nothing_is_left("コントローラーを有効にした後");
}

/// 別の実行の子孫が残っていても、終わった実行は証拠を出せる。残っているほうは出せない。
#[test]
#[ignore = "委任されたユニットの中で動かす"]
fn leftovers_of_one_run_do_not_hold_the_evidence_of_another() {
    let exec = ready();
    let mut running = Running::new(&exec, work_dir("two"));
    running.start("dirty", Some(LEAVINGS[1].1), true);
    running.start("clean", None, false);
    assert!(
        !running
            .ask("clean", StopOp::CapabilityCheck)
            .proves_no_write()
    );
    running.runtime.close(&SessionId("clean".into())).unwrap();
    let clean = running.ask("clean", StopOp::CapabilityCheck);
    assert!(clean.proves_no_write(), "{clean:?}");
    let dirty = running.ask("dirty", StopOp::CapabilityCheck);
    assert!(!dirty.proves_no_write(), "{dirty:?}");
    assert!(running.ask("dirty", StopOp::Terminate).proves_no_write());
    let _ = running.runtime.close(&SessionId("dirty".into()));
    running.nothing_is_left("2つの実行");
}

/// 短く終わる実行を並行して起こしながら、終わった実行の片付け（ゾンビの回収）を繰り返しても、直接の子の終了の状態は
/// 片付けに取られない。どの実行も終了コードを読め、証拠を出せる。
#[test]
#[ignore = "委任されたユニットの中で動かす"]
fn sweeping_zombies_never_takes_the_exit_status_of_a_direct_child() {
    let exec = ready();
    let dir = work_dir("short");
    let program = dir.join("claude");
    // 残した孫は、直接の子のあとに終わってゾンビになり、片付けの相手になる。
    script(&program, "setsid sleep 0.02 & exit 7");
    let launcher = ProcessCliLauncher::default()
        .with_program(program)
        .with_exec_cgroup(&exec);
    std::thread::scope(|scope| {
        for lane in 0..4 {
            let (launcher, dir) = (launcher.clone(), dir.clone());
            scope.spawn(move || {
                for at in 0..25 {
                    let mut spec = LaunchSpec::work(&dir);
                    spec.session_id = Some(SessionId(format!("short-{lane}-{at}")));
                    let mut child = launcher.launch_held(&spec).unwrap().stdin;
                    child.release().unwrap();
                    assert_eq!(child.wait().unwrap().code, Some(7), "{lane}-{at}");
                    until("空にならない", || child.group_empty() == Some(true));
                }
            });
        }
    });
    let root = cgroup(exec.exec_root().unwrap());
    // 片付けは次の実行の作成のときにもやり直す。
    until("ゾンビか cgroup が残った", || {
        let mut spec = LaunchSpec::work(&dir);
        spec.session_id = Some(SessionId("sweep".into()));
        let mut child = launcher.launch_held(&spec).unwrap().stdin;
        child.release().unwrap();
        child.wait().unwrap();
        until("空にならない", || child.group_empty() == Some(true));
        children(std::process::id()).is_empty()
            && fs::read_dir(&root)
                .unwrap()
                .flatten()
                .all(|entry| !entry.path().is_dir())
    });
    fs::remove_dir_all(dir).unwrap();
}

/// 前の Service が落ちたあと、その実行の子孫が fork と移動を繰り返していても、実行の親を見れば残っていると分かる。
#[test]
#[ignore = "委任されたユニットの中で動かす"]
fn a_moving_descendant_of_a_dead_service_is_always_seen() {
    let exec = ready();
    let paths = ExecPaths::default();
    let dir = work_dir("moving");
    let mut service = Service::spawn(&dir, "moving", false);
    until("前の Service が実行を起こさない", || {
        dir.join("exec-1/left").exists() && dir.join("root").exists()
    });
    let root = fs::read_to_string(dir.join("root")).unwrap();
    let (pid, started) = (service.pid(), start_time(service.pid()));
    assert_ne!(exec.exec_root(), Some(root.as_str()));
    assert_eq!(observe_process(&paths, pid, started), ProcessState::Alive);
    service.kill();
    assert_eq!(observe_process(&paths, pid, started), ProcessState::Ended);
    let mut seen = std::collections::HashSet::new();
    let watching = Instant::now();
    while watching.elapsed() < Duration::from_secs(2) {
        assert_eq!(observe_tree(&paths, &root), TreeState::Populated);
        seen.extend(members(&cgroup(&root)));
    }
    assert!(seen.len() > 10, "入れ替わっていない: {seen:?}");
    fs::write(cgroup(&root).join("cgroup.kill"), "1").unwrap();
    until("止まらない", || {
        observe_tree(&paths, &root) == TreeState::Empty
    });
    // 次の Service が、空になった実行の親を片付ける。
    let next = ready();
    assert_eq!(observe_tree(&paths, &root), TreeState::Gone);
    fs::remove_dir(cgroup(next.exec_root().unwrap())).unwrap();
    fs::remove_dir_all(dir).unwrap();
}

/// 子を止めたあと、cgroup に移す前に Service が落ちる。カーネルが止まった子を起こしても、実行役は動かない。
#[test]
#[ignore = "委任されたユニットの中で動かす"]
fn a_service_killed_before_moving_the_child_runs_nothing() {
    ready();
    for ignore_hangup in [false, true] {
        let dir = work_dir("unplaced");
        let mut service = Service::spawn(&dir, "unplaced", ignore_hangup);
        // `cgroup.procs` の代わりの FIFO を開くところで、Service が止まっている。
        let mut held = 0;
        until("止まった子ができない", || {
            held = children(service.pid())
                .into_iter()
                .find(|(_, state)| *state == 'T')
                .map_or(0, |(pid, _)| pid);
            held != 0 && dir.join("fifo").exists()
        });
        service.kill();
        until("止まった子が終わらない", || {
            process(held).is_none_or(|(state, _)| state == 'Z')
        });
        assert!(
            !dir.join("exec-1/ran").exists(),
            "cgroup の外で実行役が動いた（SIGHUP の無視 {ignore_hangup}）"
        );
        fs::remove_dir_all(dir).unwrap();
    }
}

fn start_time(pid: u32) -> u64 {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let rest = stat.rsplit_once(')').unwrap().1;
    rest.split_whitespace().nth(19).unwrap().parse().unwrap()
}

/// 別のプロセスで動く Service の役（[`service_process`]）。
struct Service(Child);

impl Service {
    fn spawn(dir: &Path, kind: &str, ignore_hangup: bool) -> Self {
        let trap = if ignore_hangup { "trap '' HUP; " } else { "" };
        let child = Command::new("sh")
            .args(["-c", &format!("{trap}exec \"$@\""), "sh"])
            .arg(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "service_process"])
            .env(SERVICE_ENV, dir)
            .env(SERVICE_KIND_ENV, kind)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        Self(child)
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }

    fn kill(&mut self) {
        self.0.kill().unwrap();
        self.0.wait().unwrap();
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// 実行の cgroup の `cgroup.procs` を FIFO にして、子を移す書き込みで Service を止める。
struct Stuck(PathBuf);

impl FakeKernel for Stuck {
    fn created(&self, dir: &Path) {
        fs::write(dir.join("cgroup.events"), "populated 1\n").unwrap();
        fs::write(dir.join("cgroup.kill"), "").unwrap();
        let procs = dir.join("cgroup.procs");
        let made = Command::new("mkfifo").arg(procs).status().unwrap();
        assert!(made.success());
        fs::write(self.0.join("fifo"), "").unwrap();
    }
    fn placed(&self, _: &Path, _: u32) {
        unreachable!("移す書き込みが終わらない");
    }
    fn removing(&self, _: &Path) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
#[ignore = "ほかの試験が別のプロセスで起こす Service の役"]
fn service_process() {
    let Some(dir) = std::env::var_os(SERVICE_ENV).map(PathBuf::from) else {
        return;
    };
    let kind = std::env::var(SERVICE_KIND_ENV).unwrap();
    let exec = if kind == "unplaced" {
        let own = fs::read_to_string("/proc/self/cgroup").unwrap();
        let unit = own.trim().strip_prefix("0::").unwrap();
        let tree = dir.join("tree");
        let place = tree.join(unit.trim_start_matches('/'));
        fs::create_dir_all(&place).unwrap();
        fs::write(tree.join("cgroup.controllers"), "").unwrap();
        fs::write(place.join("cgroup.procs"), std::process::id().to_string()).unwrap();
        ExecCgroup::detect_in(
            true,
            ExecPaths {
                cgroup: tree,
                proc: "/proc".into(),
                kernel: Some(Arc::new(Stuck(dir.clone()))),
            },
        )
    } else {
        ExecCgroup::detect()
    };
    assert_eq!(exec.mode(), ExecMode::Ready, "{:?}", exec.reason());
    fs::write(dir.join("root"), exec.exec_root().unwrap()).unwrap();
    let mut running = Running::new(&exec, dir);
    running.start("exec-1", (kind == "moving").then_some(LEAVINGS[4].1), true);
    std::thread::sleep(Duration::from_secs(60));
}
