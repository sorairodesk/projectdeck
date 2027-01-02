//! まとめて終わらせるとき、終わらない会話が何個あっても、待つのは1つ分（#90 設計 v2.9l 6.3 の X15）。偽の子だけを使う。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use deck_agent::{
    AgentError, AgentRuntime, ClaudeCodeExecutor, ClaudeRuntime, CliChild, CliInput, CliLauncher,
    CliReader, CliWriter, Executor, LaunchSpec, ProcessExit, Supervision,
};
use deck_api::{DeckEvent, HostId, SessionId, SessionState};
use serde_json::{Value, json};

/// 子の困った振る舞い。何もなければ、標準入力が閉じたら終わる。
#[derive(Debug, Clone, Copy, Default)]
struct Plan {
    /// 最初の発言のあと、止められるまで標準入力を読まない。
    deaf: bool,
    /// 止める信号でも終わらない。
    stuck: bool,
    /// 子が終わってから、孫がグループに残る長さ。
    group: Duration,
    /// 孫が標準出力を持ち続ける。
    holds_stdout: bool,
}

struct Child {
    plan: Plan,
    lines: Mutex<Vec<Value>>,
    exit: Mutex<Option<Instant>>,
    stuck: AtomicBool,
    kills: AtomicUsize,
    stdout: Mutex<Option<Sender<String>>>,
}

impl Child {
    fn end(&self) {
        if self.stuck.load(SeqCst) {
            return;
        }
        self.exit.lock().unwrap().get_or_insert(Instant::now());
        if !self.plan.holds_stdout {
            self.stdout.lock().unwrap().take();
        }
    }

    fn told_to_stop(&self) -> bool {
        let lines = self.lines.lock().unwrap();
        lines.iter().any(|l| l["request"]["subtype"] == "interrupt")
    }
}

struct Writer(Arc<Child>);
struct Input(Arc<Child>);
struct Reader(Receiver<String>);

impl CliInput for Input {
    fn write_line(&mut self, line: &str) -> Result<(), AgentError> {
        // 起動のあとに聞く技能の一覧（#2431）は、この試験の台本の外。
        if line.contains(r#""subtype":"initialize""#) {
            return Ok(());
        }
        let ended = || self.0.exit.lock().unwrap().is_some();
        while self.0.plan.deaf && !self.0.lines.lock().unwrap().is_empty() && !ended() {
            std::thread::sleep(Duration::from_millis(2));
        }
        if ended() {
            return Err(AgentError::Io("broken pipe".into()));
        }
        let line = serde_json::from_str(line).unwrap();
        self.0.lines.lock().unwrap().push(line);
        Ok(())
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        self.0.end();
    }
}

impl CliWriter for Writer {
    fn take_input(&mut self) -> Option<Box<dyn CliInput>> {
        Some(Box::new(Input(Arc::clone(&self.0))))
    }
    fn kill(&mut self) -> Result<(), AgentError> {
        self.0.kills.fetch_add(1, SeqCst);
        self.0.end();
        Ok(())
    }
    fn try_wait(&mut self) -> Result<Option<ProcessExit>, AgentError> {
        let exit = self.0.exit.lock().unwrap();
        Ok(exit.map(|_| ProcessExit { code: Some(0) }))
    }
    fn wait(&mut self) -> Result<ProcessExit, AgentError> {
        unreachable!("上限なく待った")
    }
    fn process_group(&self) -> Option<u32> {
        Some(4242)
    }
    fn group_empty(&self) -> Option<bool> {
        let exit = *self.0.exit.lock().unwrap();
        Some(exit.is_some_and(|at| at.elapsed() >= self.0.plan.group))
    }
}

impl CliReader for Reader {
    fn read_line(&mut self) -> Result<Option<String>, AgentError> {
        Ok(self.0.recv().ok())
    }
}

#[derive(Clone, Default)]
struct Launcher {
    plan: Arc<Mutex<Plan>>,
    children: Arc<Mutex<Vec<Arc<Child>>>>,
}

impl CliLauncher for Launcher {
    type Writer = Writer;
    type Reader = Reader;

    fn executor(&self) -> &dyn Executor {
        &ClaudeCodeExecutor
    }
    fn supervision(&self, _: &LaunchSpec) -> Supervision {
        Supervision::ExecutionUnit
    }
    fn launch(&self, _: &LaunchSpec) -> Result<CliChild<Writer, Reader>, AgentError> {
        let plan = *self.plan.lock().unwrap();
        let (stdout, lines) = mpsc::channel();
        let child = Arc::new(Child {
            plan,
            lines: Mutex::default(),
            exit: Mutex::default(),
            stuck: AtomicBool::new(plan.stuck),
            kills: AtomicUsize::new(0),
            stdout: Mutex::new(Some(stdout)),
        });
        self.children.lock().unwrap().push(Arc::clone(&child));
        Ok(CliChild {
            pid: 1,
            stdin: Writer(child),
            stdout: Reader(lines),
        })
    }
}

const MS: Duration = Duration::from_millis(1);
const LEFT: Result<(), AgentError> = Err(AgentError::NotReaped);

struct Bench {
    runtime: ClaudeRuntime<Launcher>,
    launcher: Launcher,
    ids: Vec<SessionId>,
}

impl Bench {
    /// 猶予・諦めるまで・全部の上限。
    fn new(grace: Duration, reap: Duration, all: Duration) -> Self {
        let launcher = Launcher::default();
        let runtime = ClaudeRuntime::new(launcher.clone(), HostId("host".into()))
            .with_close_grace(grace)
            .with_reap_limit(reap)
            .with_close_all_limit(all);
        Self {
            runtime,
            launcher,
            ids: Vec::new(),
        }
    }

    /// ターンの途中の会話を `n` 個。
    fn add(&mut self, n: usize, plan: Plan) {
        *self.launcher.plan.lock().unwrap() = plan;
        for _ in 0..n {
            let mut spec = LaunchSpec::work("/work");
            spec.prompt = Some("go".into());
            self.ids.push(self.runtime.start(spec).unwrap().id);
        }
    }

    fn child(&self, at: usize) -> Arc<Child> {
        Arc::clone(&self.launcher.children.lock().unwrap()[at])
    }

    fn close_all(&mut self) -> (Vec<Result<(), AgentError>>, Duration) {
        let started = Instant::now();
        let closed = self.runtime.close_all(&self.ids);
        (closed, started.elapsed())
    }

    fn ends(&mut self) -> Vec<SessionId> {
        let events = self.runtime.drain_events().into_iter();
        let ended = events.filter_map(|event| match event {
            DeckEvent::SessionUpdated(s) if s.state == SessionState::Done => Some(s.id),
            _ => None,
        });
        ended.collect()
    }

    /// 終わりの出来事を、起こした順に並べる（出る順は決まっていない）。
    fn sorted_ends(&mut self) -> Vec<SessionId> {
        let mut ended = self.ends();
        ended.sort_by_key(|id| self.ids.iter().position(|known| known == id));
        ended
    }
}

/// 中断の行を読まない会話の後ろにいても、ふつうの会話には中断が届き、止める信号なしで終わる。
#[test]
fn sessions_that_do_not_read_neither_delay_nor_rob_the_next_one() {
    let mut b = Bench::new(300 * MS, 300 * MS, 10_000 * MS);
    b.add(
        5,
        Plan {
            deaf: true,
            ..Plan::default()
        },
    );
    b.add(1, Plan::default());
    let (closed, took) = b.close_all();
    assert_eq!(closed, vec![Ok(()); 6]);
    assert!(took < 1500 * MS, "{took:?}");
    let healthy = b.child(5);
    assert!(healthy.told_to_stop() && healthy.kills.load(SeqCst) == 0);
    assert_eq!(b.sorted_ends(), b.ids);
}

/// 止まらない会話が何個あっても、諦める時刻は1つ。全部に止める信号が届き、後で消えれば終わりが1回出る。
#[test]
fn sessions_that_never_end_share_one_limit() {
    let stuck = Plan {
        stuck: true,
        ..Plan::default()
    };
    // 2つ目は諦める時刻より、3つ目は猶予よりも、全部の上限のほうが短い。
    for (grace, reap, all) in [(200, 300, 10_000), (200, 5000, 500), (5000, 5000, 400)] {
        let mut b = Bench::new(grace * MS, reap * MS, all * MS);
        b.add(25, stuck);
        let (closed, took) = b.close_all();
        assert_eq!(closed, vec![LEFT; 25]);
        assert!(took < 1000 * MS, "{took:?}");
        assert!((0..25).all(|at| b.child(at).kills.load(SeqCst) > 0));
        assert!(b.ends().is_empty() && b.runtime.unreaped().len() == 25);
        for at in 0..25 {
            b.child(at).stuck.store(false, SeqCst);
        }
        let (mut ended, until) = (Vec::new(), Instant::now() + 5000 * MS);
        while ended.len() < 25 {
            assert!(Instant::now() < until, "{ended:?}");
            ended.extend(b.ends());
            std::thread::sleep(10 * MS);
        }
        ended.sort_by_key(|id| b.ids.iter().position(|known| known == id));
        assert_eq!(ended, b.ids);
    }
}

/// 子が終わったあとに孫が残る会話も、1つずつは待たない。全部の上限も超えない。
#[test]
fn leftovers_after_the_child_share_the_wait() {
    let long = Duration::from_secs(60);
    for (grace, all, most) in [(300, 10_000, 1200), (5000, 400, 1000)] {
        let mut b = Bench::new(grace * MS, 5000 * MS, all * MS);
        let (group, holds) = (
            Plan {
                group: long,
                ..Plan::default()
            },
            Plan {
                holds_stdout: true,
                ..Plan::default()
            },
        );
        b.add(4, group);
        b.add(4, holds);
        let (closed, took) = b.close_all();
        assert_eq!(closed, vec![Ok(()); 8]);
        assert!(took < most * MS, "{took:?}");
        let nothing: Vec<bool> = b.ids.iter().map(|id| b.runtime.left_nothing(id)).collect();
        assert_eq!(nothing, [[false; 4], [true; 4]].concat());
    }
}

/// 終わらない会話と一緒でも、ふつうに終わる会話の記録は欠けない（孫が少し残る・最後の出力が遅れて届く）。
#[test]
fn a_normal_end_is_recorded_in_full_next_to_ones_that_never_end() {
    // 終わらない会話を諦めるのは1秒後。最後の行は、その後に届く。
    let mut b = Bench::new(1000 * MS, MS, 10_000 * MS);
    b.add(
        3,
        Plan {
            stuck: true,
            ..Plan::default()
        },
    );
    b.add(
        1,
        Plan {
            group: 400 * MS,
            holds_stdout: true,
            ..Plan::default()
        },
    );
    let child = b.child(3);
    let late = std::thread::spawn(move || {
        while child.exit.lock().unwrap().is_none() {
            std::thread::sleep(MS);
        }
        std::thread::sleep(1200 * MS);
        let text = json!({ "type": "assistant", "message": { "id": "m", "role": "assistant",
            "content": [{ "type": "text", "text": "最後の行" }] } });
        let stdout = child.stdout.lock().unwrap().take().unwrap();
        stdout.send(text.to_string()).unwrap();
    });
    let (closed, _) = b.close_all();
    late.join().unwrap();
    assert_eq!(closed, [LEFT, LEFT, LEFT, Ok(())]);
    assert!(b.runtime.left_nothing(&b.ids[3]));
    let events = b.runtime.drain_events();
    let at = |found: &dyn Fn(&DeckEvent) -> bool| events.iter().position(found);
    let said = at(&|e| format!("{e:?}").contains("最後の行")).expect("最後の行");
    let done = at(&|e| matches!(e, DeckEvent::SessionUpdated(s) if s.state == SessionState::Done));
    assert!(said < done.expect("終わり"), "{events:?}");
}
