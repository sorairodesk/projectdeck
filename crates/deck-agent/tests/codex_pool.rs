//! Codex が使う枠（#90 設計 v2.9l 6.3・8.2）。Claude と Codex を同じ [`ProcessPool`] に入れ、偽の子だけを使う。

mod codex_support;

use std::sync::atomic::{AtomicI64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use codex_support::*;
use deck_agent::fake::FakeCliLauncher;
use deck_agent::{
    AgentError, AgentRuntime, CliRuntime, FencedWhy, ImageInput, LaunchSpec, PoolLimits,
    ProcessPool, RemoteHost, RoutedRuntime, SshKeys, StartFrom, StartedBy,
};
use deck_api::{DeckEvent, HostId, SessionId, SessionState};
use serde_json::json;

type Hook = Box<dyn FnOnce() + Send>;

const MS: Duration = Duration::from_millis(1);

struct Bench {
    pool: ProcessPool<RoutedRuntime>,
    launcher: Launcher,
    clock: Arc<AtomicI64>,
    /// 次に時刻を見るときに、1回だけ呼ぶ。
    on_clock: Arc<Mutex<Option<Hook>>>,
    events: Vec<DeckEvent>,
}

impl Bench {
    /// 全部の上限と、Codex の上限。
    fn new(max: Option<u32>, codex: u32) -> Self {
        Self::with(max, codex, |_| {})
    }

    fn with(max: Option<u32>, codex_max: u32, set: impl Fn(&mut Launcher)) -> Self {
        let (opts, clock) = (Opts::default(), Arc::new(AtomicI64::new(T0)));
        let mut launcher = launcher(&opts);
        set(&mut launcher);
        let codex = runtime_for(&launcher, &clock, &Arc::default(), &opts)
            .with_reap_limit(200 * MS)
            .with_close_all_limit(200 * MS);
        let host = || HostId("host".into());
        let claude = FakeCliLauncher::with_scripts(vec![Vec::new(); 9]);
        let claude = CliRuntime::new(claude, host());
        let limits = PoolLimits {
            max_live_processes: max,
            idle_stop_secs: Some(100),
        };
        let time = Arc::clone(&clock);
        let on_clock = Arc::new(Mutex::new(None::<Hook>));
        let hook = Arc::clone(&on_clock);
        let routed = RoutedRuntime::new(Box::new(claude), Box::new(codex));
        let pool = ProcessPool::new(routed, limits, host())
            .with_clock(move || {
                if let Some(hook) = hook.lock().unwrap().take() {
                    hook();
                }
                ts(time.load(SeqCst))
            })
            .with_codex_max_live(codex_max);
        Self {
            pool,
            launcher,
            clock,
            on_clock,
            events: Vec::new(),
        }
    }

    /// 作業中の Claude（`busy`）か、手の空いた Claude。順番待ちになったら `false`。
    fn claude(&mut self, busy: bool) -> (SessionId, bool) {
        self.claude_in("/work", busy)
    }

    fn claude_in(&mut self, cwd: &str, busy: bool) -> (SessionId, bool) {
        let mut spec = LaunchSpec::work(cwd);
        spec.prompt = busy.then(|| "go".into());
        let started = self.pool.start(spec).unwrap();
        (started.id, started.pid != 0)
    }

    /// 準備の済んだ Codex と、その偽の子。`prompt` があれば、それでターンを始める。
    fn codex(&mut self, prompt: Option<&str>) -> (SessionId, World) {
        let (started, events) = start_ready(&mut self.pool, spec(None)).unwrap();
        self.events.extend(events);
        let world = self.launcher.worlds.lock().unwrap().last().unwrap().clone();
        if let Some(prompt) = prompt {
            start_turn(&mut self.pool, &started.id, prompt);
            world.settle("turn/start");
        }
        self.drain();
        (started.id, world)
    }

    fn refused(&mut self) -> AgentError {
        self.pool.start(spec(None)).unwrap_err()
    }

    fn drain(&mut self) {
        self.events.extend(self.pool.drain_events());
    }

    fn states(&self, id: &SessionId) -> Vec<SessionState> {
        let states = self.events.iter().filter_map(|event| match event {
            DeckEvent::SessionUpdated(s) if s.id == *id => Some(s.state),
            _ => None,
        });
        states.collect()
    }

    fn wait(&mut self, id: &SessionId, want: SessionState) {
        let until = Instant::now() + 5000 * MS;
        loop {
            self.drain();
            if self.states(id).last() == Some(&want) {
                return;
            }
            assert!(Instant::now() < until, "{want:?}: {:?}", self.states(id));
            std::thread::sleep(MS);
        }
    }

    fn ends(&self, id: &SessionId) -> Vec<SessionState> {
        let mut states = self.states(id);
        states.retain(|s| matches!(s, SessionState::Done | SessionState::Failed));
        states
    }

    /// 孫が残ったまま、自分で落ちた Codex。
    fn crashed(&mut self) -> (SessionId, World) {
        let (id, world) = self.codex(None);
        world.descendants_alive.store(true, SeqCst);
        world.crash();
        self.wait(&id, SessionState::Interrupted);
        (id, world)
    }

    /// 孫が消えて、終わりが1回だけ出て、枠が空く。
    fn assert_frees(&mut self, id: &SessionId, world: &World, want: SessionState) {
        assert_eq!(self.ends(id), []);
        world.stuck.store(false, SeqCst);
        world.descendants_alive.store(false, SeqCst);
        self.wait(id, want);
        std::thread::sleep(50 * MS);
        self.drain();
        assert_eq!(self.ends(id), [want]);
        assert_eq!(self.pool.unreaped(), []);
        assert!(!self.pool.live_sessions().contains(id));
        self.codex(None);
    }

    /// 枠を持つが、続けられるものとしては見せず、何も受け取らない。
    fn assert_ending(&mut self, id: &SessionId) {
        let me = std::slice::from_ref(id);
        assert_eq!(self.pool.unreaped(), me);
        assert!(self.pool.live_sessions().contains(id));
        assert!(!self.pool.parked_sessions().contains(id));
        assert_eq!(self.pool.unstarted_sessions(), []);
        assert!(!self.pool.can_run_now(id));
        let gone = AgentError::NotReaped;
        assert_eq!(self.pool.start_turn(id, "x", "a").unwrap_err(), gone);
        assert!(!self.pool.can_start_turn(id));
        assert_sends_refused(&mut self.pool, id);
        assert_eq!(self.pool.mark_bot_work(id).unwrap_err(), gone);
        let mut again = spec(None);
        again.start = StartFrom::Resume(id.clone());
        assert_eq!(self.pool.start(again).unwrap_err(), gone);
        assert_eq!(self.pool.interrupt(id), Ok(()));
        assert_eq!(self.pool.set_pausing(id, true), Ok(()));
        assert_eq!(self.pool.close(id), Ok(()));
        assert_eq!(self.pool.take_waiting(), []);
        self.pool.finish_closing();
        self.drain();
        assert_eq!(self.ends(id), []);
        assert_eq!(self.refused(), AgentError::NoSlot);
    }
}

/// 結果を見られない送り方は、どれも断る。
fn assert_sends_refused(pool: &mut ProcessPool<RoutedRuntime>, id: &SessionId) {
    let image = ImageInput {
        media_type: "image/png".into(),
        bytes: vec![0],
    };
    let refused = [
        pool.send(id, "x"),
        pool.send_with_images(id, "x", &[]),
        pool.send_with_images(id, "x", &[image]),
        pool.send_within(id, "x", &[], MS),
        pool.send_now(id, "x", &[]),
        pool.send_by_person(id, "x", false),
        pool.send_by_person(id, "x", true),
        pool.send_before_person(id, "x"),
    ];
    for sent in refused {
        assert_eq!(sent.unwrap_err(), AgentError::NotOwned(id.clone()));
    }
}

/// `Ok` を「渡した」と読む送り方は、手が空いていても作業中でも、何も書かず、何も変えずに断る。最初の発言つきでも起こさない。
#[test]
fn a_codex_takes_messages_only_as_attempts() {
    let mut b = Bench::new(None, 1);
    let with_prompt = b.pool.start(spec(Some("go"))).unwrap_err();
    assert!(with_prompt.to_string().contains("最初の発言"));
    assert_eq!(b.launcher.launches.load(SeqCst), 0);
    // Claude は、今までどおり。
    let (claude, _) = b.claude(true);
    b.pool.send_within(&claude, "x", &[], MS * 1000).unwrap();
    b.pool.start_turn(&claude, "x", "a").unwrap_err();

    let (id, world) = b.codex(None);
    for busy in [false, true] {
        if busy {
            start_turn(&mut b.pool, &id, "go");
            world.settle("turn/start");
            b.wait(&id, SessionState::Working);
        }
        let (frames, events) = (world.total_frames(), b.events.len());
        assert_sends_refused(&mut b.pool, &id);
        std::thread::sleep(30 * MS);
        b.drain();
        assert_eq!((world.total_frames(), b.events.len()), (frames, events));
        assert_eq!(b.pool.take_waiting(), []);
    }
}

/// 渡せるかを先に見られる。ターンの間は渡せず、断っても何も書かない。終われば渡せる。手すきの時計は、渡した時に直す。
#[test]
fn a_codex_takes_the_next_turn_only_when_it_can_run() {
    let mut b = Bench::new(None, 1);
    let (id, world) = b.codex(None);
    b.clock.fetch_add(60, SeqCst);
    for (n, turn) in [(1, "tu1"), (2, "tu2")] {
        assert!(b.pool.can_run_now(&id) && b.pool.can_start_turn(&id));
        start_turn(&mut b.pool, &id, turn);
        assert!(!b.pool.can_run_now(&id) && !b.pool.can_start_turn(&id));
        while world.count_method("turn/start") < n {
            std::thread::sleep(MS);
        }
        world.settle("turn/start");
        let frames = world.total_frames();
        b.pool.start_turn(&id, "x", "x").unwrap_err();
        assert_eq!(b.refused(), AgentError::NoSlot, "作業中");
        assert_eq!(world.total_frames(), frames);
        let turn = json!({ "id": turn, "status": "completed" });
        world.push_json(
            json!({ "method": "turn/completed", "params": { "threadId": "th1", "turn": turn } }),
        );
        b.wait(&id, SessionState::Idle);
    }
    assert_eq!(world.count_method("turn/start"), 2);
    // 60秒は、最後の発言から数える。
    assert_eq!(b.pool.stop_if_idle(&id, 60), Ok(false));
    std::thread::sleep(30 * MS);
    assert_eq!(b.pool.unreaped(), []);
    assert!(b.pool.can_run_now(&id));
}

/// X16・X19・p6：自分で落ちた Codex は、消えるまで Codex の枠だけを持つ。Claude は待たない。
#[test]
fn a_codex_that_is_ending_holds_only_its_own_slot() {
    let mut b = Bench::new(Some(3), 1);
    let (stopped, _) = b.claude(false);
    b.clock.fetch_add(60, SeqCst);
    assert!(b.pool.park(&stopped));
    let (codex, world) = b.crashed();
    b.assert_ending(&codex);
    assert!(b.claude(true).1);
    assert!(!b.pool.send(&stopped, "続き").unwrap().queued);
    // 3つで一杯。
    assert!(!b.claude(true).1);
    // 消えた枠は、先に待っている Claude のもの。
    world.descendants_alive.store(false, SeqCst);
    b.wait(&codex, SessionState::Failed);
    assert_eq!(b.ends(&codex), [SessionState::Failed]);
    assert_eq!(b.pool.live_sessions().len(), 3);
    assert_eq!(b.refused(), AgentError::NoSlot);
}

#[test]
fn a_crashed_codex_frees_its_slot_when_it_is_gone() {
    let mut b = Bench::new(None, 1);
    let (id, world) = b.crashed();
    b.pool.close(&id).unwrap();
    b.assert_frees(&id, &world, SessionState::Failed);
    // 閉じてあるので、中の runtime にも残らない。
    let gone = b.pool.start_turn(&id, "x", "a").unwrap_err();
    assert_eq!(gone, AgentError::NotOwned(id));
}

/// 親だけが終わって孫が出力を持つと、閉じた後も、しばらく記録は「手が空いた」のまま。発言を待っているとは言わない。
#[test]
fn a_closed_codex_is_not_said_to_wait() {
    let mut b = Bench::new(None, 1);
    let (id, world) = b.codex(None);
    world.descendants_alive.store(true, SeqCst);
    world.gone.store(true, SeqCst);
    b.pool.close(&id).unwrap();
    assert_eq!(b.refused(), AgentError::NoSlot);
    b.assert_frees(&id, &world, SessionState::Failed);
}

/// X17：枠を待つ Claude を追い越さず、そのために手の空いた Claude を止めない。
#[test]
fn a_codex_does_not_pass_a_waiting_claude() {
    let mut b = Bench::new(Some(2), 1);
    b.claude(true);
    let (idle, _) = b.claude(false);
    // 手が空いたばかりなので、まだ止めない。
    let (waiting, runs) = b.claude(true);
    assert!(!runs);
    b.clock.fetch_add(10, SeqCst);
    assert_eq!(b.refused(), AgentError::NoSlot);
    assert_eq!(b.pool.parked_sessions(), []);
    b.wait(&waiting, SessionState::Working);
    assert_eq!(b.pool.parked_sessions(), [idle]);
}

/// p1：枠を持つ Codex が、どれも発言か答えを待っているときだけ、その ID を言う。
#[test]
fn a_full_codex_says_who_holds_the_slot() {
    let mut b = Bench::new(None, 2);
    let (idle, _) = b.codex(None);
    let (asking, world) = b.codex(Some("go"));
    assert_eq!(b.refused(), AgentError::NoSlot, "作業中");
    world.push_json(
        json!({"id": 7, "method": "item/commandExecution/requestApproval",
        "params": {"threadId":"th1","turnId":"tu1","itemId":"i","command":"ls","cwd":work()}}),
    );
    b.wait(&asking, SessionState::WaitingPermission);
    let mut held = vec![idle, asking.clone()];
    held.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(b.refused(), AgentError::SlotHeldIdle(held));
    world.descendants_alive.store(true, SeqCst);
    world.crash();
    b.wait(&asking, SessionState::Interrupted);
    assert_eq!(b.refused(), AgentError::NoSlot, "終わる途中");
}

/// 準備の途中は、発言がなくても作業中。bot の停止でも終わらせず、発言も渡せない。
#[test]
fn a_codex_being_prepared_is_busy() {
    let silent = |launcher: &mut Launcher| launcher.script.lock().unwrap().no_init_reply = true;
    let mut b = Bench::with(None, 1, silent);
    let id = b.pool.start(spec(None)).unwrap().id;
    b.drain();
    b.launcher.worlds.lock().unwrap()[0].settle("initialize");
    assert_eq!(b.refused(), AgentError::NoSlot);
    assert!(!b.pool.can_run_now(&id));
    assert_eq!(b.pool.stop_if_idle(&id, 0), Ok(false));
    assert_eq!(b.pool.unreaped(), []);
    b.launcher.script.lock().unwrap().no_init_reply = false;
    b.wait(&id, SessionState::Failed);
    let (next, _) = b.codex(None);
    assert!(b.pool.can_run_now(&next));
}

/// p2：全部の上限が一杯なら、手の空いた Claude を1つ止めて起きる。いなければ断り、順番待ちにしない。
#[test]
fn a_codex_takes_the_slot_of_an_idle_claude() {
    let mut b = Bench::new(Some(2), 1);
    b.claude(true);
    let (idle, _) = b.claude(false);
    assert_eq!(b.refused(), AgentError::NoSlot, "手が空いたばかり");
    b.clock.fetch_add(10, SeqCst);
    b.codex(None);
    assert_eq!(b.pool.parked_sessions(), [idle]);

    let mut b = Bench::new(Some(2), 1);
    b.claude(true);
    b.claude(true);
    assert_eq!(b.refused(), AgentError::NoSlot);
    assert_eq!(b.pool.live_sessions().len(), 2);
}

/// Codex の枠が一杯なら、どうせ起きないので、Claude を止めない。
#[test]
fn a_refused_codex_does_not_stop_a_claude() {
    let mut b = Bench::new(Some(2), 1);
    let (codex, _) = b.codex(None);
    b.claude(false);
    b.clock.fetch_add(10, SeqCst);
    assert_eq!(b.refused(), AgentError::SlotHeldIdle(vec![codex]));
    assert_eq!(b.pool.parked_sessions(), []);
}

/// p3：手の空いた Codex は、無操作でも、枠を待つ Claude がいても、Deck からは止めない。
#[test]
fn an_idle_codex_is_never_stopped_by_deck() {
    let mut b = Bench::new(Some(2), 1);
    let (codex, _) = b.codex(None);
    b.claude(true);
    let (waiting, runs) = b.claude(true);
    assert!(!runs);
    for _ in 0..3 {
        b.clock.fetch_add(60 * 60, SeqCst);
        b.drain();
        assert!(!b.pool.park(&codex));
        assert!(!b.pool.stop_leftover());
    }
    assert_eq!(b.states(&waiting), [SessionState::Queued]);
    assert_eq!(b.states(&codex).last(), Some(&SessionState::Idle));
    // 譲る相手がいても、続きの発言を渡せる。
    assert!(b.pool.can_run_now(&codex));
}

/// 終わる途中の Codex のフォルダでは、止めてあった Claude も、枠を待っていた Claude も、新しい Claude も起きない。消えたら
/// 起きる。別のフォルダの Claude は、待たせも追い越されもしない。
#[test]
fn no_claude_wakes_in_the_folder_of_a_codex_that_is_ending() {
    let mut b = Bench::new(Some(4), 1);
    let inside = format!("{}/sub", work());
    let (stopped, _) = b.claude_in(&inside, false);
    b.clock.fetch_add(60, SeqCst);
    assert!(b.pool.park(&stopped));
    let (codex, world) = b.codex(None);
    // 動いている間は、同じフォルダで一緒に動ける。
    b.pool.send(&stopped, "先に").unwrap();
    b.claude(true);
    b.claude(true);
    let (waiting, runs) = b.claude_in(work(), true);
    assert!(!runs);
    let (elsewhere, runs) = b.claude(true);
    assert!(!runs);

    world.descendants_alive.store(true, SeqCst);
    world.crash();
    b.wait(&codex, SessionState::Interrupted);
    let mut fresh = LaunchSpec::work(work());
    fresh.prompt = Some("go".into());
    let refused = AgentError::Fenced(FencedWhy::Reclaiming);
    assert_eq!(b.pool.start(fresh.clone()).unwrap_err(), refused);
    // 場所が空くと、順番が後でも、別のフォルダのものが起きる。
    b.pool.close(&stopped).unwrap();
    b.wait(&elsewhere, SessionState::Working);
    assert_eq!(b.states(&waiting), [SessionState::Queued]);

    world.descendants_alive.store(false, SeqCst);
    b.wait(&codex, SessionState::Failed);
    b.wait(&waiting, SessionState::Working);
}

/// 止めてあった会話への発言は、断ってから、消えた後にもう一度送れば届く。
#[test]
fn a_message_to_a_stopped_claude_is_refused_until_the_codex_is_gone() {
    let mut b = Bench::new(None, 1);
    let (stopped, _) = b.claude_in(work(), false);
    b.clock.fetch_add(60, SeqCst);
    assert!(b.pool.park(&stopped));
    let (codex, world) = b.crashed();
    let refused = AgentError::Fenced(FencedWhy::Reclaiming);
    assert_eq!(b.pool.send(&stopped, "x").unwrap_err(), refused);
    assert_eq!(b.pool.send_now(&stopped, "x", &[]).unwrap_err(), refused);
    assert_eq!(b.pool.parked_sessions(), std::slice::from_ref(&stopped));
    assert!(!refused.to_string().contains("bot_pause"), "{refused}");
    // 別の端末の同じパスは、別のフォルダ。
    let mut far = LaunchSpec::work(work());
    far.remote = Some(RemoteHost {
        host: HostId("far".into()),
        ssh: "far".into(),
        program: "/claude".into(),
        keys: SshKeys::default(),
    });
    b.pool.start(far).unwrap();
    world.descendants_alive.store(false, SeqCst);
    b.wait(&codex, SessionState::Failed);
    assert!(!b.pool.send(&stopped, "x").unwrap().queued);
}

/// Claude の枠を空けている間に Codex が落ちても、そのフォルダでは起こさない。
#[test]
fn a_codex_that_crashes_while_room_is_made_keeps_its_folder() {
    for queued in [false, true] {
        let mut b = Bench::new(Some(2), 1);
        let (stopped, _) = b.claude_in(work(), false);
        b.clock.fetch_add(60, SeqCst);
        assert!(b.pool.park(&stopped));
        let (codex, world) = b.codex(None);
        let (idle, _) = b.claude(false);
        // 手が空いたばかりの会話は止めないので、順番待ちになる。
        let behind = queued.then(|| {
            assert!(b.pool.send(&stopped, "x").unwrap().queued);
            b.claude(true).0
        });
        b.clock.fetch_add(10, SeqCst);
        *b.on_clock.lock().unwrap() = Some(Box::new(move || {
            world.descendants_alive.store(true, SeqCst);
            world.crash();
            std::thread::sleep(100 * MS);
        }));
        match &behind {
            Some(behind) => {
                b.drain();
                // 空けた枠は、同じ回に、後ろの別のフォルダのものが使う。
                assert_eq!(b.states(behind).last(), Some(&SessionState::Working));
            }
            None => {
                let refused = AgentError::Fenced(FencedWhy::Reclaiming);
                assert_eq!(b.pool.send(&stopped, "x").unwrap_err(), refused);
            }
        }
        b.wait(&codex, SessionState::Interrupted);
        // 枠は空けたが、使っていない。
        assert!(b.pool.parked_sessions().contains(&idle), "{queued}");
        let mut live = b.pool.live_sessions();
        live.retain(|id| *id != codex);
        if let Some(behind) = behind {
            // 順番を待っているものも、続けられる会話に入る。
            live.retain(|id| *id != behind);
            assert_eq!(live, std::slice::from_ref(&stopped));
            assert_eq!(b.states(&stopped).last(), Some(&SessionState::Queued));
        } else {
            assert_eq!(live, []);
        }
    }
}

/// 予約の前に見る口は、起こすときと同じ理由で断り、枠を空け、起こさない。
#[test]
fn asking_for_room_does_all_but_the_start() {
    let mut b = Bench::new(Some(2), 1);
    b.claude(true);
    let (idle, _) = b.claude(false);
    let mut ask = spec(None);
    ask.cwd = Default::default();
    assert_eq!(b.pool.codex_room(&ask).unwrap_err(), AgentError::NoSlot);
    b.clock.fetch_add(10, SeqCst);
    assert_eq!(b.pool.codex_room(&ask), Ok(()));
    assert_eq!(b.pool.parked_sessions(), [idle]);
    assert_eq!(b.launcher.launches.load(SeqCst), 0);
    let (codex, _) = b.codex(None);
    let held = AgentError::SlotHeldIdle(vec![codex.clone()]);
    assert_eq!(b.pool.codex_room(&ask).unwrap_err(), held);
    ask.session_id = Some(codex);
    let refused = b.pool.codex_room(&ask).unwrap_err().to_string();
    assert!(refused.contains("もう持っている"), "{refused}");
    let mut b = Bench::new(None, 0);
    let refused = b.pool.codex_room(&spec(None)).unwrap_err();
    assert_eq!(refused, AgentError::CodexDisabled);
}

/// bot の停止は、利用者が始めた Codex を終わらせない（続きから起こせないため）。
#[test]
fn stopping_the_bot_leaves_the_users_codex() {
    let mut b = Bench::new(None, 1);
    let mut users = spec(None);
    users.started_by = StartedBy::Manual;
    let (started, events) = start_ready(&mut b.pool, users).unwrap();
    b.events.extend(events);
    b.wait(&started.id, SessionState::Idle);
    b.clock.fetch_add(60 * 60, SeqCst);
    assert_eq!(b.pool.stop_if_idle(&started.id, 60), Ok(false));
    std::thread::sleep(50 * MS);
    b.drain();
    assert_eq!(b.states(&started.id).last(), Some(&SessionState::Idle));
}

/// p4：bot の停止は、bot が始めた、手の空いた Codex に終わりを頼むだけで、「止めた」とは答えない。
#[test]
fn stopping_an_idle_codex_ends_it_later() {
    let mut b = Bench::new(None, 1);
    let (id, world) = b.codex(None);
    world.stuck.store(true, SeqCst);
    assert_eq!(b.pool.stop_if_idle(&id, 60), Ok(false));
    assert_eq!(b.pool.unreaped(), []);
    b.clock.fetch_add(60, SeqCst);
    assert_eq!(b.pool.stop_if_idle(&id, 60), Ok(false));
    b.wait(&id, SessionState::Interrupted);
    b.assert_ending(&id);
    b.assert_frees(&id, &world, SessionState::Done);

    let mut b = Bench::new(None, 1);
    let (busy, _) = b.codex(Some("go"));
    assert_eq!(b.pool.stop_if_idle(&busy, 0), Ok(false));
    assert_eq!(b.pool.unreaped(), []);
}

/// p5・p8・p12：閉じるのは待たない。ターンの途中でも、閉じた後は動いているものに戻らない。
#[test]
fn closing_a_codex_does_not_wait_and_keeps_the_slot() {
    for prompt in [None, Some("go")] {
        let mut b = Bench::new(None, 1);
        let (id, world) = b.codex(prompt);
        world.stuck.store(true, SeqCst);
        let started = Instant::now();
        assert_eq!(b.pool.close(&id), Ok(()));
        assert!(started.elapsed() < 100 * MS, "{:?}", started.elapsed());
        b.assert_ending(&id);
        b.wait(&id, SessionState::Interrupted);
        b.assert_ending(&id);
        b.assert_frees(&id, &world, SessionState::Done);
    }
}

/// p7：枠がなければ、待っても直らないと言う。Claude の枠は、いつも1つ残る。
#[test]
fn without_a_codex_slot_nothing_starts() {
    for (max, codex) in [(None, 0), (Some(8), 0), (Some(1), 4), (Some(0), 4)] {
        let mut b = Bench::new(max, codex);
        assert_eq!(b.refused(), AgentError::CodexDisabled, "{max:?} {codex}");
        assert_eq!(b.launcher.launches.load(SeqCst), 0);
    }
    let mut b = Bench::new(Some(2), 4);
    let (first, _) = b.codex(None);
    assert_eq!(b.refused(), AgentError::SlotHeldIdle(vec![first]));
}

/// p9：まとめて閉じても残った Codex は、終わったとは言わず、消えてから1回だけ言う。
#[test]
fn a_codex_left_by_close_all_is_not_told_as_done() {
    let mut b = Bench::new(None, 2);
    let (idle, stuck) = b.codex(None);
    stuck.stuck.store(true, SeqCst);
    let (crashed, left) = b.crashed();
    let closed = b.pool.close_all(&[idle.clone(), crashed.clone()]);
    assert!(closed.iter().all(Result::is_err), "{closed:?}");
    b.pool.finish_closing();
    b.drain();
    assert_eq!((b.ends(&idle), b.ends(&crashed)), (vec![], vec![]));
    let refused = b.pool.start_turn(&idle, "x", "a").unwrap_err();
    assert_eq!(refused, AgentError::NotReaped);
    assert_eq!(b.refused(), AgentError::NoSlot);
    left.descendants_alive.store(false, SeqCst);
    b.wait(&crashed, SessionState::Failed);
    b.assert_frees(&idle, &stuck, SessionState::Done);
    assert_eq!(b.ends(&crashed), [SessionState::Failed]);

    let mut b = Bench::new(None, 1);
    let (id, _) = b.codex(None);
    assert_eq!(b.pool.close_all(std::slice::from_ref(&id)), [Ok(())]);
    b.drain();
    assert_eq!(b.ends(&id), [SessionState::Done]);
    b.codex(None);
}

/// p10：持っている会話の経路は変えられない。Codex は、持っている会話をもう1度起こさない。
#[test]
fn a_held_session_is_not_started_again() {
    let mut b = Bench::new(Some(3), 2);
    let (codex, _) = b.codex(None);
    let (stopped, _) = b.claude(false);
    b.clock.fetch_add(60, SeqCst);
    assert!(b.pool.park(&stopped));
    let (running, _) = b.claude(true);
    b.claude(true);
    let (queued, runs) = b.claude(true);
    assert!(!runs);
    let live = b.pool.live_sessions().len();
    let mut asks = vec![(codex.clone(), LaunchSpec::work("/work"))];
    for id in [&codex, &stopped, &running, &queued] {
        asks.push((id.clone(), spec(None)));
    }
    for (id, mut ask) in asks {
        ask.start = StartFrom::Resume(id.clone());
        let refused = b.pool.start(ask).unwrap_err().to_string();
        assert!(refused.contains("もう持っている"), "{refused}");
    }
    let mut unnamed = spec(None);
    unnamed.session_id = None;
    let refused = b.pool.start(unnamed).unwrap_err().to_string();
    assert!(refused.contains("ID がない"), "{refused}");
    assert_eq!(b.pool.live_sessions().len(), live);
    assert_eq!(b.pool.parked_sessions(), [stopped]);
    assert_eq!(b.pool.unstarted_sessions(), [queued]);
    assert!(b.pool.can_run_now(&codex));
}

/// p11：起動に失敗して子が残ったときも、消えるまで枠を持つ。もう知らせた失敗なので、終わりは出さない。
#[test]
fn a_child_left_by_a_failed_launch_holds_the_slot() {
    let mut b = Bench::with(None, 1, |launcher| {
        launcher.fails_after_launch = true;
        launcher.script.lock().unwrap().leaves = true;
    });
    let ask = spec(None);
    let id = ask.session_id.clone().unwrap();
    let failed = b.pool.start(ask).unwrap_err();
    assert!(matches!(failed, AgentError::LaunchedThenFailed { .. }));
    assert_eq!(b.refused(), AgentError::NoSlot);
    b.pool.close(&id).unwrap_err();
    assert!(b.pool.close_all(std::slice::from_ref(&id))[0].is_err());
    assert_eq!(b.refused(), AgentError::NoSlot);
    // 残った子のフォルダでは、Claude も起こさない。
    let reclaiming = AgentError::Fenced(FencedWhy::Reclaiming);
    assert_eq!(
        b.pool.start(LaunchSpec::work(work())).unwrap_err(),
        reclaiming
    );
    let world = b.launcher.worlds.lock().unwrap()[0].clone();
    world.crash();
    world.descendants_alive.store(false, SeqCst);
    let until = Instant::now() + 5000 * MS;
    while !b.pool.unreaped().is_empty() {
        assert!(Instant::now() < until);
        b.drain();
    }
    assert_eq!(b.states(&id), []);
    // 枠を通って、次の子を起こした。
    assert!(matches!(b.refused(), AgentError::LaunchedThenFailed { .. }));
    let other = b.launcher.worlds.lock().unwrap().last().unwrap().clone();
    other.crash();
    other.descendants_alive.store(false, SeqCst);
    while !b.pool.unreaped().is_empty() {
        assert!(Instant::now() < until);
        b.drain();
    }
    b.pool.start(LaunchSpec::work(work())).unwrap();
}
