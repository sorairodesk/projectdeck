//! #90 Astra P1-3：直接の子が終わっても、子孫（同じプロセスグループ）が残るあいだは終了を確認しない。
//! 実プロセス（シェルスクリプト）で、背景に子孫を残して親だけが終わる状況を作る。外部通信なし。

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use deck_agent::{
    AgentError, AgentRuntime, ClaudeCodeExecutor, ClaudeRuntime, CliLauncher, CliWriter, Executor,
    ExecutorSession, ImageInput, LaunchSpec, PermissionDecision, ProcessCliLauncher, SessionOutput,
};
use deck_api::{AgentSession, DeckEvent, HostId, SessionId, SessionState, Timestamp, TurnId};

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("pg-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn alive(pid: &str) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
        && !std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| s.contains(") Z "))
}

/// 試験を1つずつ動かす。子孫の走査（#773）はこのプロセス全体を見るので、並べると互いの孫を数えてしまう。
fn one_at_a_time() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

/// 残した孫を、成否にかかわらず最後に止める。
struct Grandchild(String);

impl Grandchild {
    /// 孫が pid を書くまで待ち、生きていることを確かめる。
    fn wait(pidfile: &Path) -> Self {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !pidfile.exists() {
            assert!(Instant::now() < deadline, "pid が書かれない");
            std::thread::sleep(Duration::from_millis(10));
        }
        let pid = std::fs::read_to_string(pidfile).unwrap().trim().to_string();
        assert!(!pid.is_empty());
        Self(pid)
    }

    fn alive(&self) -> bool {
        alive(&self.0)
    }

    fn wait_gone(&self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.alive() {
            assert!(Instant::now() < deadline, "孫が残っている");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Grandchild {
    fn drop(&mut self) {
        let _ = std::process::Command::new("kill")
            .args(["-KILL", &self.0])
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// 背景に孫を残し、孫の pid を確定してから `tail` を続ける台本。`--version` では孫を作らない（起動の前に、
/// 版を読むために同じ台本を動かすため）。
fn script(dir: &Path, redirect: &str, tail: &str) -> (PathBuf, PathBuf) {
    let (script, pidfile) = (dir.join("fake-cli.sh"), dir.join("pid"));
    let pid = pidfile.display();
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\n[ \"$1\" = --version ] && {{ echo '1.0.0'; exit 0; }}\n\
             sleep 300 {redirect} &\necho $! > '{pid}.tmp'\nmv '{pid}.tmp' '{pid}'\n{tail}\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    (script, pidfile)
}

/// Claude の形のまま、子孫まで監督すると名乗る実行役。`boom` の行を契約違反として扱う。
#[derive(Debug)]
struct Supervising;

impl Executor for Supervising {
    fn name(&self) -> &'static str {
        "supervising"
    }
    fn default_program(&self) -> &'static str {
        "supervising"
    }
    fn args(&self, _spec: &LaunchSpec) -> Result<Vec<String>, AgentError> {
        Ok(Vec::new())
    }
    fn launch_env(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }
    fn supervise_descendants(&self) -> bool {
        true
    }
    fn session(
        &self,
        spec: &LaunchSpec,
        id: SessionId,
        host: HostId,
        pid: u32,
    ) -> Box<dyn ExecutorSession> {
        Box::new(Fatal(
            ClaudeCodeExecutor.session(spec, id, host, pid),
            false,
        ))
    }
}

struct Fatal(Box<dyn ExecutorSession>, bool);

impl ExecutorSession for Fatal {
    fn snapshot(&self) -> AgentSession {
        self.0.snapshot()
    }
    fn exit_code(&self) -> Option<Option<i32>> {
        self.0.exit_code()
    }
    fn busy(&self) -> bool {
        self.0.busy()
    }
    fn set_closing(&mut self) {
        self.0.set_closing();
    }
    fn started(&mut self, now: Timestamp) -> SessionOutput {
        self.0.started(now)
    }
    fn send(
        &mut self,
        text: &str,
        images: &[ImageInput],
        turn: TurnId,
        now: Timestamp,
    ) -> Result<(bool, SessionOutput), AgentError> {
        self.0.send(text, images, turn, now)
    }
    fn answer_permission(
        &mut self,
        request_id: &str,
        decision: PermissionDecision,
        now: Timestamp,
    ) -> Result<SessionOutput, AgentError> {
        self.0.answer_permission(request_id, decision, now)
    }
    fn interrupt(&mut self, request_id: &str, now: Timestamp) -> Result<SessionOutput, AgentError> {
        self.0.interrupt(request_id, now)
    }
    fn line(&mut self, line: &str, now: Timestamp) -> SessionOutput {
        self.1 |= line == "boom";
        self.0.line(line, now)
    }
    fn exit(&mut self, code: Option<i32>, now: Timestamp) -> SessionOutput {
        self.0.exit(code, now)
    }
    fn fatal(&self) -> bool {
        self.1
    }
}

fn runtime(launcher: ProcessCliLauncher) -> ClaudeRuntime {
    ClaudeRuntime::new(launcher, HostId("host".into())).with_close_grace(Duration::from_secs(10))
}

fn supervising(script: &Path) -> ProcessCliLauncher {
    ProcessCliLauncher::with_executor(Arc::new(Supervising)).with_program(script)
}

fn ended(events: &[DeckEvent]) -> usize {
    events
        .iter()
        .filter(|event| {
            matches!(event, DeckEvent::SessionUpdated(s)
                if matches!(s.state, SessionState::Done | SessionState::Failed))
        })
        .count()
}

/// 終わりの出来事が届くまで待ち、届くまでに受けた出来事を返す。
fn until_ended(runtime: &mut ClaudeRuntime) -> Vec<DeckEvent> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut events = Vec::new();
    while ended(&events) == 0 {
        assert!(Instant::now() < deadline, "終わりの出来事が届かない");
        std::thread::sleep(Duration::from_millis(10));
        events.extend(runtime.drain_events());
    }
    events
}

/// C2：直接の子だけを止める `kill` は、孫に触らない。
#[test]
fn killing_the_direct_child_leaves_the_grandchild_alone() {
    let _one = one_at_a_time();
    let dir = scratch("c2");
    let (script, pidfile) = script(&dir, "", "exec cat > /dev/null");
    let mut spec = LaunchSpec::work(&dir);
    spec.session_id = Some(SessionId("11111111-1111-4111-8111-111111111111".into()));
    let mut child = ProcessCliLauncher::default()
        .with_program(&script)
        .launch(&spec)
        .unwrap();
    let grandchild = Grandchild::wait(&pidfile);
    assert!(grandchild.alive());
    child.stdin.kill().unwrap();
    child.stdin.wait().unwrap();
    assert!(grandchild.alive(), "Claude の孫まで止めた");
}

/// C3：Claude は、孫が残っていても、直接の子の終わりで1回だけ終わりを知らせる。
#[test]
fn claude_ends_with_its_direct_child_even_if_a_grandchild_remains() {
    let _one = one_at_a_time();
    let dir = scratch("c3");
    let (script, pidfile) = script(&dir, "< /dev/null > /dev/null 2>&1", "exit 0");
    let mut runtime = runtime(ProcessCliLauncher::default().with_program(&script));
    let started = runtime.start(LaunchSpec::work(&dir)).unwrap();
    let grandchild = Grandchild::wait(&pidfile);
    let mut events = until_ended(&mut runtime);
    // `close` の前に見る。`close` は、停止の証拠を取るために、どの実行役でもグループごと止める（#773）。
    assert!(
        grandchild.alive(),
        "終わりを知らせる前に、Claude の孫を止めた"
    );
    runtime.close(&started.id).unwrap();
    events.extend(runtime.drain_events());
    assert_eq!(ended(&events), 1);
}

/// X1：監督する実行役は、孫を止めて確かめてから、終わりを1回だけ知らせる。
#[test]
fn a_supervising_executor_ends_only_after_the_grandchild_is_gone() {
    let _one = one_at_a_time();
    let dir = scratch("x1");
    let (script, pidfile) = script(&dir, "< /dev/null > /dev/null 2>&1", "exit 0");
    let mut runtime = runtime(supervising(&script));
    let started = runtime.start(LaunchSpec::work(&dir)).unwrap();
    let mut events = until_ended(&mut runtime);
    let grandchild = Grandchild::wait(&pidfile);
    assert!(!grandchild.alive(), "孫が残っているのに終わりを知らせた");
    runtime.close(&started.id).unwrap();
    events.extend(runtime.drain_events());
    assert_eq!(ended(&events), 1);
}

/// X3：契約違反のとき、孫が stdout を持ったままでも止まり、終わりが届く。
#[test]
fn a_contract_violation_stops_a_grandchild_that_holds_stdout() {
    let _one = one_at_a_time();
    let dir = scratch("x3");
    let (script, pidfile) = script(&dir, "", "echo boom\nexec cat > /dev/null");
    let mut runtime = runtime(supervising(&script));
    runtime.start(LaunchSpec::work(&dir)).unwrap();
    until_ended(&mut runtime);
    assert!(!Grandchild::wait(&pidfile).alive());
}

/// X5：監督する実行役の runtime を drop すると、孫も止まる。
#[test]
fn dropping_the_runtime_stops_a_supervised_grandchild() {
    let _one = one_at_a_time();
    let dir = scratch("x5");
    // 孫に stdout を持たせる。閉じると、読み取りのスレッドが先に孫を止め、drop を確かめたことにならない。
    let (script, pidfile) = script(&dir, "", "exec cat > /dev/null");
    let mut runtime = runtime(supervising(&script));
    runtime.start(LaunchSpec::work(&dir)).unwrap();
    let grandchild = Grandchild::wait(&pidfile);
    assert!(grandchild.alive());
    drop(runtime);
    grandchild.wait_gone();
}

/// X7：監督する実行役では、直接の子が自分で終わったときも、回収する前にグループの残りを止める（回収したあとは、
/// 番号が使い回され得るので送れない。#773）。監督しない実行役では、残りに触らない。
#[test]
fn only_a_stopping_child_takes_its_group_along() {
    let _one = one_at_a_time();
    for stopping in [false, true] {
        let dir = scratch(&format!("x7-{stopping}"));
        let (script, pidfile) = script(&dir, "< /dev/null > /dev/null 2>&1", "exit 0");
        let mut spec = LaunchSpec::work(&dir);
        spec.session_id = Some(SessionId("11111111-1111-4111-8111-111111111111".into()));
        let mut child = supervising(&script).launch(&spec).unwrap();
        if stopping {
            child.stdin.begin_stop();
        }
        child.stdin.wait().unwrap();
        let grandchild = Grandchild::wait(&pidfile);
        if stopping {
            grandchild.wait_gone();
            assert!(child.stdin.descendants_gone());
        } else {
            assert!(grandchild.alive());
            assert!(!child.stdin.descendants_gone());
            // 回収したあとは、残りを数えるだけで、送らない。
            assert!(child.stdin.kill_group().is_err());
            assert!(grandchild.alive());
        }
    }
}

#[test]
fn only_codex_supervises_descendants() {
    assert!(!ClaudeCodeExecutor.supervise_descendants());
    assert!(deck_agent::CodexAppServerExecutor::default().supervise_descendants());
}
