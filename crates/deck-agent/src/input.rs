//! 子の標準入力への書き込みを、実行ごとの専用のスレッドで行う（#773）。
//!
//! 子が標準入力を読まなくなると、パイプが一杯になって書き込みは止まる。書く側が何かのロックを持ったままだと、
//! 停止もそこで止まる。そこで [`CliInput`] はこのスレッドだけが持ち、頼む側は [`WRITE_LIMIT`] までしか待たない。
//! 過ぎたら「届いたか分からない」（[`AgentError::DeliveryUnknown`]）を返し、その実行には以後書かない。
//!
//! 監督（終了の観測、強制終了、空の確認、回収）は、このスレッドを待たない。子が死ねば書き込みは `EPIPE` で戻り、
//! スレッドは自分で終わる。
//!
//! 頼み方は2つある。Claude は書き終わるまで待つ（[`InputThread::new`]）。Codex は待たずに積む
//! （[`InputThread::queued`]。#90 設計 v2.9l 2章）：セッションの状態を変えたロックの中で積むので、状態を変えた順と
//! 書く順が同じになる。積めないか書けなければ、後ろの行を全部捨てて、持ち主に回収を頼む。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use crate::{AgentError, CliInput};

/// 1回の書き込み（続けて渡す発言は合計）を待つ上限。
pub const WRITE_LIMIT: Duration = Duration::from_secs(5);

/// 待たずに積む口で、書かずに溜めておける行の数。超えたら、相手はもう読んでいない。
const QUEUE_LIMIT: usize = 256;

const POLL: Duration = Duration::from_millis(5);

/// 頼んだ書き込みの進み。頼んだ側が先に諦めたら、スレッドは書かない。
const WAITING: u8 = 0;
const STARTED: u8 = 1;
const GIVEN_UP: u8 = 2;

/// 書き込みスレッドの中で動かす仕事。
type Work = Box<dyn FnOnce(&mut dyn CliInput) + Send>;

struct Job {
    progress: Arc<AtomicU8>,
    /// スレッドで行うこと。結果は、頼んだ側へ自分で返す。
    run: Work,
}

/// 書き込みのスレッドへの口。閉じる（か、捨てる）と、頼んだ分を書き終えたスレッドが標準入力を閉じて終わる。
pub(crate) struct InputThread {
    jobs: Mutex<Option<SyncSender<Job>>>,
    /// 閉じる前の、最後に書く行（[`Self::write_last`]）。
    last: Arc<Mutex<Vec<String>>>,
    unknown: Arc<AtomicBool>,
    /// 待たずに積む口。あるときは `jobs` は空。
    queue: Option<Arc<Queue>>,
}

impl InputThread {
    pub(crate) fn new(mut input: Box<dyn CliInput>) -> Self {
        let (jobs, received) = mpsc::sync_channel::<Job>(1);
        let unknown = Arc::new(AtomicBool::new(false));
        let last = Arc::<Mutex<Vec<String>>>::default();
        let (rest, stuck) = (Arc::clone(&last), Arc::clone(&unknown));
        thread::spawn(move || {
            for job in received {
                let mine = job
                    .progress
                    .compare_exchange(WAITING, STARTED, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok();
                if mine {
                    (job.run)(&mut *input);
                }
            }
            let rest = std::mem::take(&mut *lock(&rest));
            // 書けなくても、このあと閉じる。
            let _ = write_all(&mut *input, &rest, &stuck);
        });
        Self {
            jobs: Mutex::new(Some(jobs)),
            last,
            unknown,
            queue: None,
        }
    }

    /// 待たずに積む口。1行に `limit` より長くかかったら、相手はもう読んでいないとみなす。
    pub(crate) fn queued(input: Box<dyn CliInput>, limit: Duration) -> Self {
        let unknown = Arc::new(AtomicBool::new(false));
        let queue = Arc::new(Queue {
            state: Mutex::new(QueueState::default()),
            changed: Condvar::new(),
            unknown: Arc::clone(&unknown),
        });
        let (writer, watcher) = (Arc::clone(&queue), Arc::clone(&queue));
        thread::spawn(move || writer.write_all(input));
        thread::spawn(move || watcher.watch(limit));
        Self {
            jobs: Mutex::new(None),
            last: Arc::default(),
            unknown,
            queue: Some(queue),
        }
    }

    /// 待たずに積む口か。
    pub(crate) fn is_queued(&self) -> bool {
        self.queue.is_some()
    }

    /// 積めない・書けない・`limit` を過ぎた、のどれかが起きたら1回だけ呼ぶ。`act` は、積む側のロックの中から
    /// 呼ばれることがあるので、待たない。
    pub(crate) fn on_broken(&self, act: impl FnOnce() + Send + 'static) {
        let Some(queue) = &self.queue else { return };
        let mut state = queue.state();
        match state.phase {
            Phase::Open => state.on_broken = Some(Box::new(act)),
            Phase::Broken => {
                drop(state);
                act();
            }
            Phase::Closing | Phase::Ended => {}
        }
    }

    /// 待たずに積む口なら、行を続けて積んで空を返す。待つ口なら、そのまま返す（呼ぶ側が [`Self::write`] で書く）。
    /// 閉じたあとの行は捨てる。
    pub(crate) fn enqueue(&self, lines: Vec<String>) -> Vec<String> {
        let Some(queue) = &self.queue else {
            return lines;
        };
        queue.push(lines.into_iter().map(|line| Queued {
            reports: false,
            run: Box::new(move |input| input.write_line(&line).is_ok()),
        }));
        Vec::new()
    }

    /// 1行を書く仕事を、待たずに積む。`run` は、書けなかったら `false` を返す。結果は `run` が頼んだ側へ伝えるので、
    /// これが書けなかったときは、[`Self::on_broken`] を呼ばない（回収は頼んだ側が始める）。
    pub(crate) fn enqueue_reporting(
        &self,
        run: impl FnOnce(&mut dyn CliInput) -> bool + Send + 'static,
    ) {
        if let Some(queue) = &self.queue {
            queue.push(std::iter::once(Queued {
                reports: true,
                run: Box::new(run),
            }));
        }
    }

    /// 書けない理由。書けるなら `None`。
    pub(crate) fn refusal(&self) -> Option<AgentError> {
        if self.unknown() {
            return Some(AgentError::InputStuck);
        }
        let queue = self.queue.as_ref()?;
        (queue.state().phase != Phase::Open).then(closed)
    }

    /// 前の書き込みが届いたか分からないままか。`true` になったら戻らない。
    pub(crate) fn unknown(&self) -> bool {
        self.unknown.load(Ordering::SeqCst)
    }

    /// 行を続けて書く。`limit` を過ぎたら待つのをやめる。
    pub(crate) fn write(&self, lines: Vec<String>, limit: Duration) -> Result<(), AgentError> {
        if self.unknown() {
            return Err(AgentError::InputStuck);
        }
        if lines.is_empty() {
            return Ok(());
        }
        let stuck = Arc::clone(&self.unknown);
        self.submit(limit, move |input| write_all(input, &lines, &stuck))?
    }

    /// すぐ閉じるときの、最後の行を預ける。待たない。[`Self::close`] のあと、先に頼まれた分を書き終えてから書く。書かないのは、
    /// 前の書き込みが届いたか分からないままのときと、相手が終わったときだけ。
    pub(crate) fn write_last(&self, lines: Vec<String>) {
        lock(&self.last).extend(lines);
    }

    /// `work` を書き込みのスレッドで行い、結果を受け取る。`work` の間に、ほかの書き込みは入らない。`limit` を
    /// 過ぎたら待つのをやめる：始まっていなければ行わず（[`AgentError::InputStuck`]）、始まっていれば届いたか
    /// 分からない（[`AgentError::DeliveryUnknown`]）。
    fn submit<T: Send + 'static>(
        &self,
        limit: Duration,
        work: impl FnOnce(&mut dyn CliInput) -> T + Send + 'static,
    ) -> Result<T, AgentError> {
        if self.unknown() {
            return Err(AgentError::InputStuck);
        }
        let deadline = Instant::now() + limit;
        let jobs = self.jobs().clone();
        let Some(jobs) = jobs else {
            return Err(closed());
        };
        let progress = Arc::new(AtomicU8::new(WAITING));
        let (done, result) = mpsc::sync_channel(1);
        let mut job = Job {
            progress: Arc::clone(&progress),
            run: Box::new(move |input| {
                // 頼んだ側が時間切れで去っていても、それでよい。
                let _ = done.send(work(input));
            }),
        };
        while let Err(refused) = jobs.try_send(job) {
            match refused {
                TrySendError::Full(back) if Instant::now() < deadline && !self.unknown() => {
                    job = back;
                    thread::sleep(POLL);
                }
                // 前の書き込みが終わらない。これはまだ渡していない。
                TrySendError::Full(_) => return Err(AgentError::InputStuck),
                TrySendError::Disconnected(_) => {
                    return Err(closed());
                }
            }
        }
        match result.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(done) => Ok(done),
            Err(_) => {
                let untouched = progress
                    .compare_exchange(WAITING, GIVEN_UP, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok();
                if untouched {
                    return Err(AgentError::InputStuck);
                }
                self.unknown.store(true, Ordering::SeqCst);
                Err(AgentError::DeliveryUnknown)
            }
        }
    }

    /// 書き終えたら標準入力を閉じるように頼む。待たない。
    pub(crate) fn close(&self) {
        self.jobs().take();
        if let Some(queue) = &self.queue {
            let mut state = queue.state();
            state.released = true;
            if state.phase == Phase::Open {
                state.phase = Phase::Closing;
            }
            queue.changed.notify_all();
        }
    }

    /// 積んだ行を捨てて、標準入力を閉じるように頼む。待たない。待つ口では [`Self::close`] と同じ。
    pub(crate) fn abandon(&self) {
        self.close();
        if let Some(queue) = &self.queue {
            drop(queue.end(Phase::Ended));
        }
    }

    fn jobs(&self) -> MutexGuard<'_, Option<SyncSender<Job>>> {
        lock(&self.jobs)
    }
}

/// 行を続けて書く。前の行で時間切れになっていれば、遅れて空いても続きは書かない。
fn write_all(
    input: &mut dyn CliInput,
    lines: &[String],
    stuck: &AtomicBool,
) -> Result<(), AgentError> {
    lines.iter().try_for_each(|line| {
        if stuck.load(Ordering::SeqCst) {
            return Err(AgentError::InputStuck);
        }
        input.write_line(line)
    })
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

impl Drop for InputThread {
    fn drop(&mut self) {
        self.close();
    }
}

fn closed() -> AgentError {
    AgentError::Io("stdin は閉じている".into())
}

/// 積んだ1行。
struct Queued {
    /// 結果を、頼んだ側へ自分で伝える。
    reports: bool,
    run: Write,
}

/// 1行を書く。書けなかったら `false`。
type Write = Box<dyn FnOnce(&mut dyn CliInput) -> bool + Send>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Phase {
    #[default]
    Open,
    /// 積んだ行を書き終えたら閉じる。
    Closing,
    /// もう書かない。捨てたか、書き終えて閉じた。
    Ended,
    /// 届いたか分からない行がある。もう書かない。
    Broken,
}

#[derive(Default)]
struct QueueState {
    waiting: VecDeque<Queued>,
    /// 書いている行を書き始めた時刻。結果を自分で伝える行では `None`：頼んだ側が時間を計っていて、見張りも計ると、
    /// ちょうど書き終えたときに「書けた」と「壊れた」の両方になり得る。
    writing: Option<Instant>,
    phase: Phase,
    /// 標準入力を閉じてよい。
    released: bool,
    on_broken: Option<Box<dyn FnOnce() + Send>>,
}

struct Queue {
    state: Mutex<QueueState>,
    changed: Condvar,
    unknown: Arc<AtomicBool>,
}

impl Queue {
    fn state(&self) -> MutexGuard<'_, QueueState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn wait<'a>(&self, state: MutexGuard<'a, QueueState>) -> MutexGuard<'a, QueueState> {
        self.changed.wait(state).unwrap_or_else(|p| p.into_inner())
    }

    fn push(&self, lines: impl Iterator<Item = Queued>) {
        let mut state = self.state();
        if state.phase != Phase::Open {
            return;
        }
        state.waiting.extend(lines);
        let full = state.waiting.len() > QUEUE_LIMIT;
        self.changed.notify_all();
        drop(state);
        if full {
            self.break_off(false);
        }
    }

    /// もう書かない。溜まった行と [`QueueState::on_broken`] を捨てる（返す）。先に終わっていれば何もしない。
    fn end(&self, phase: Phase) -> Option<Box<dyn FnOnce() + Send>> {
        self.end_locked(self.state(), phase)
    }

    fn end_locked(
        &self,
        mut state: MutexGuard<'_, QueueState>,
        phase: Phase,
    ) -> Option<Box<dyn FnOnce() + Send>> {
        if matches!(state.phase, Phase::Ended | Phase::Broken) {
            return None;
        }
        state.phase = phase;
        if phase == Phase::Broken {
            self.unknown.store(true, Ordering::SeqCst);
        }
        let dropped = std::mem::take(&mut state.waiting);
        let act = state.on_broken.take();
        self.changed.notify_all();
        // 行を捨てると、結果を待つ側が起きる。どちらもロックを放してから捨てる。
        drop(state);
        drop(dropped);
        act
    }

    /// 書けなくなった。`reports`：書けなかった行の結果は、頼んだ側が受け取る。
    fn break_off(&self, reports: bool) {
        if let Some(act) = self.end(Phase::Broken)
            && !reports
        {
            act();
        }
    }

    /// 書き込みのスレッド。`input` を持つのはここだけで、終わると標準入力が閉じる。
    fn write_all(&self, mut input: Box<dyn CliInput>) {
        loop {
            let mut state = self.state();
            while state.waiting.is_empty() && state.phase == Phase::Open {
                state = self.wait(state);
            }
            let Some(line) = state.waiting.pop_front() else {
                // 書けなくなっても、回収する側が閉じるまでは閉じない（閉じると子が自分で終わり、回収を始めたのか、
                // 先に終わっていたのかが分からなくなる）。
                while !state.released {
                    state = self.wait(state);
                }
                drop(state);
                drop(self.end(Phase::Ended));
                return;
            };
            state.writing = (!line.reports).then(Instant::now);
            self.changed.notify_all();
            drop(state);
            let written = (line.run)(&mut *input);
            self.state().writing = None;
            if !written {
                self.break_off(line.reports);
            }
        }
    }

    /// 見張りのスレッド。書き込みが戻らないのは、書き込みのスレッド自身には分からない。
    fn watch(&self, limit: Duration) {
        let mut state = self.state();
        while matches!(state.phase, Phase::Open | Phase::Closing) {
            let Some(started) = state.writing else {
                state = self.wait(state);
                continue;
            };
            let left = limit.saturating_sub(started.elapsed());
            if left.is_zero() {
                // まだ書いている、と見たのと同じロックの中で終わらせる。
                if let Some(act) = self.end_locked(state, Phase::Broken) {
                    act();
                }
                return;
            }
            // 途中で起きても、次の行に移っていれば、その行の時刻で見直す。
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, Sender, channel};

    use super::*;

    /// 許しを1つ受けるたびに1行書く。受け手が消えたら、パイプが壊れたことにする。
    struct Gated(Receiver<()>, Sender<String>);

    impl CliInput for Gated {
        fn write_line(&mut self, line: &str) -> Result<(), AgentError> {
            self.0
                .recv()
                .map_err(|_| AgentError::Io("broken pipe".into()))?;
            let _ = self.1.send(line.to_owned());
            Ok(())
        }
    }

    fn gated() -> (Arc<InputThread>, Sender<()>, Receiver<String>) {
        let (go, gate) = channel();
        let (written, lines) = channel();
        let input = InputThread::new(Box::new(Gated(gate, written)));
        (Arc::new(input), go, lines)
    }

    fn lines(text: &[&str]) -> Vec<String> {
        text.iter().map(|line| (*line).to_owned()).collect()
    }

    /// 時間切れになった書き込みは「届いたか分からない」。遅れて空いても続きの行も次の書き込みも届かず、印は
    /// 戻らない。
    #[test]
    fn a_write_that_times_out_is_unknown_and_nothing_more_is_written() {
        let (input, go, written) = gated();
        let limit = Duration::from_millis(30);
        assert_eq!(
            input.write(lines(&["a", "b"]), limit),
            Err(AgentError::DeliveryUnknown)
        );
        assert!(input.unknown());
        assert_eq!(
            input.write(lines(&["c"]), limit),
            Err(AgentError::InputStuck)
        );
        for _ in 0..3 {
            let _ = go.send(());
        }
        input.close();
        // スレッドは自分で終わる（書き先が閉じる）。
        assert_eq!(written.iter().collect::<Vec<_>>(), ["a"]);
        assert!(input.unknown());
    }

    /// 前の書き込みが2つたまっていても、最後の行は待たずに預けられ、閉じたあと、その後ろに書かれる。
    #[test]
    fn last_lines_are_written_after_everything_asked_before_the_close() {
        let (input, go, written) = gated();
        let asked: Vec<_> = ["a", "b"]
            .map(|line| {
                let writer = Arc::clone(&input);
                let asked =
                    thread::spawn(move || writer.write(lines(&[line]), Duration::from_secs(10)));
                thread::sleep(Duration::from_millis(50));
                asked
            })
            .into();
        input.write_last(lines(&["c", "d"]));
        input.close();
        for _ in 0..4 {
            go.send(()).unwrap();
        }
        assert_eq!(written.iter().collect::<Vec<_>>(), ["a", "b", "c", "d"]);
        for asked in asked {
            assert_eq!(asked.join().unwrap(), Ok(()));
        }
    }

    /// 前の書き込みの後ろで待っている間に時間切れになったものは、渡していないと分かる。
    #[test]
    fn a_write_still_waiting_behind_another_was_not_delivered() {
        let (input, go, written) = gated();
        let first = {
            let input = Arc::clone(&input);
            thread::spawn(move || input.write(lines(&["a"]), Duration::from_secs(10)))
        };
        // 1つ目が書き始めるまで待つ。
        thread::sleep(Duration::from_millis(50));
        assert_eq!(
            input.write(lines(&["b"]), Duration::from_millis(30)),
            Err(AgentError::InputStuck)
        );
        assert!(!input.unknown());
        for _ in 0..2 {
            let _ = go.send(());
        }
        assert_eq!(first.join().unwrap(), Ok(()));
        input.write(lines(&["c"]), Duration::from_secs(10)).unwrap();
        input.close();
        assert_eq!(written.iter().collect::<Vec<_>>(), ["a", "c"]);
        assert_eq!(
            input.write(lines(&["d"]), Duration::from_secs(1)),
            Err(closed())
        );
    }

    /// 書けない行の後ろは1行も書かず、持ち主に1回だけ知らせる。標準入力は、持ち主が捨てるまで閉じない。
    #[test]
    fn a_queued_line_that_fails_drops_the_rest_and_reports_once() {
        for reports in [false, true] {
            let (go, gate) = channel::<()>();
            let (written, lines) = channel();
            let input = InputThread::queued(Box::new(Gated(gate, written)), WRITE_LIMIT);
            let (broken, told) = channel();
            input.on_broken(move || broken.send(()).unwrap());
            input.enqueue(self::lines(&["a"]));
            if reports {
                input.enqueue_reporting(|_| false);
            } else {
                input.enqueue_reporting(|_| true);
            }
            input.enqueue(self::lines(&["b", "c", "d"]));
            go.send(()).unwrap();
            assert_eq!(lines.recv().unwrap(), "a");
            drop(go); // 以後は書けない。
            // 結果を自分で伝える行なら、知らせずに捨てる。
            let calls = told.iter().count();
            assert_eq!(calls, usize::from(!reports));
            assert!(input.unknown());
            assert_eq!(input.refusal(), Some(AgentError::InputStuck));
            assert_eq!(
                lines.recv_timeout(Duration::from_millis(30)),
                Err(mpsc::RecvTimeoutError::Timeout),
                "まだ閉じない"
            );
            input.abandon();
            assert_eq!(lines.iter().count(), 0);
        }
    }

    /// 戻らない書き込みは、上限で諦める。閉じる途中でも同じ。
    #[test]
    fn a_queued_line_that_never_returns_is_given_up() {
        for closing in [false, true] {
            let (_go, gate) = channel::<()>();
            let (written, _lines) = channel();
            let input =
                InputThread::queued(Box::new(Gated(gate, written)), Duration::from_millis(30));
            let (broken, told) = channel();
            input.on_broken(move || broken.send(()).unwrap());
            input.enqueue(self::lines(&["a"]));
            if closing {
                input.close();
            }
            told.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(input.unknown());
        }
    }

    /// 閉じると、積んだ行を書き終えてから標準入力を閉じる。捨てると、書かずに閉じる。閉じたあとの行は捨てる。
    #[test]
    fn closing_writes_what_is_queued_and_abandoning_does_not() {
        for (abandon, want) in [(false, vec!["a", "b"]), (true, vec!["a"])] {
            let (go, gate) = channel::<()>();
            let (written, lines) = channel();
            let input = InputThread::queued(Box::new(Gated(gate, written)), WRITE_LIMIT);
            input.enqueue(self::lines(&["a", "b"]));
            // 1行目を書き始めるまで待つ。
            thread::sleep(Duration::from_millis(50));
            if abandon {
                input.abandon();
            } else {
                input.close();
            }
            input.enqueue(self::lines(&["late"]));
            assert_eq!(input.refusal(), Some(closed()));
            for _ in 0..3 {
                let _ = go.send(());
            }
            assert_eq!(lines.iter().collect::<Vec<_>>(), want);
            assert!(!input.unknown());
        }
    }
}
