//! 子の標準入力への書き込みを、実行ごとの専用のスレッドで行う（#773）。
//!
//! 子が標準入力を読まなくなると、パイプが一杯になって書き込みは止まる。書く側が何かのロックを持ったままだと、
//! 停止もそこで止まる。そこで [`CliInput`] はこのスレッドだけが持ち、頼む側は [`WRITE_LIMIT`] までしか待たない。
//! 過ぎたら「届いたか分からない」（[`AgentError::DeliveryUnknown`]）を返し、その実行には以後書かない。
//!
//! 監督（終了の観測、強制終了、空の確認、回収）は、このスレッドを待たない。子が死ねば書き込みは `EPIPE` で戻り、
//! スレッドは自分で終わる。

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::{AgentError, CliInput};

/// 1回の書き込み（続けて渡す発言は合計）を待つ上限。
pub const WRITE_LIMIT: Duration = Duration::from_secs(5);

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
    unknown: Arc<AtomicBool>,
}

impl InputThread {
    pub(crate) fn new(mut input: Box<dyn CliInput>) -> Self {
        let (jobs, received) = mpsc::sync_channel::<Job>(1);
        let unknown = Arc::new(AtomicBool::new(false));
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
        });
        Self {
            jobs: Mutex::new(Some(jobs)),
            unknown,
        }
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
        self.submit(limit, move |input| {
            lines.iter().try_for_each(|line| {
                // 前の行で時間切れになっていれば、遅れて空いても続きは書かない。
                if stuck.load(Ordering::SeqCst) {
                    return Err(AgentError::InputStuck);
                }
                input.write_line(line)
            })
        })?
    }

    /// `work` を書き込みのスレッドで行い、結果を受け取る。`work` の間に、ほかの書き込みは入らない。`limit` を
    /// 過ぎたら待つのをやめる：始まっていなければ行わず（[`AgentError::InputStuck`]）、始まっていれば届いたか
    /// 分からない（[`AgentError::DeliveryUnknown`]）。
    pub(crate) fn submit<T: Send + 'static>(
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
            return Err(AgentError::Io("stdin は閉じている".into()));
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
                    return Err(AgentError::Io("stdin は閉じている".into()));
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
    }

    fn jobs(&self) -> std::sync::MutexGuard<'_, Option<SyncSender<Job>>> {
        self.jobs.lock().unwrap_or_else(|p| p.into_inner())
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
            Err(AgentError::Io("stdin は閉じている".into()))
        );
    }
}
