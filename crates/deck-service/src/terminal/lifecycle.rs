//! 端末をいつ閉じるか。時計は持たず、今の時刻を受け取って答える。
//!
//! | つながり | 手すき（前面がシェル） | 動いている（前面がコマンド） |
//! |---|---|---|
//! | つながっている | 打った・つないだ・手すきになったの、いちばん遅いときから [`IDLE`] | 閉じない |
//! | つながっていない | 切れた・手すきになったの、遅いほうから [`DETACHED_IDLE`] | 切れてから [`DETACHED_RUNNING`] |
//!
//! どの状態でも、開いてから [`LONGEST`] で閉じる。手すきになったときを起点に入れるのは、裏に回して
//! いる間やつないだままの間に長いコマンドが終わったとき、結果を見る前に閉じないようにするため。

use std::time::{Duration, Instant};

/// つないだまま手すきのとき、打たずにいられる時間。
pub const IDLE: Duration = Duration::from_secs(60 * 60);
/// 切れていて手すきのとき、残しておく時間。
pub const DETACHED_IDLE: Duration = Duration::from_secs(10 * 60);
/// 切れていてコマンドが動いているとき、残しておく時間。
pub const DETACHED_RUNNING: Duration = Duration::from_secs(60 * 60);
/// どの状態でも、開いてから閉じるまでの時間。
pub const LONGEST: Duration = Duration::from_secs(12 * 60 * 60);
/// つながっている画面に、閉じる前に知らせる時間。
pub const NOTICE: Duration = Duration::from_secs(2 * 60);

/// 時間で閉じるわけ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// つないだまま、手すきで打たなかった。
    Idle,
    /// 切れたまま戻らなかった。
    Detached,
    /// 開いてからの上限。
    Longest,
}

/// [`Lifecycle::check`] の答え。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// そのまま。
    Keep,
    /// この時間のあとに閉じると、つながっている画面へ知らせる。1つの期限につき1回だけ返す。
    Notice(Reason, Duration),
    /// 閉じる。
    Close(Reason),
}

/// 1つの端末の、閉じるまでの時計。
#[derive(Debug, Clone)]
pub struct Lifecycle {
    opened: Instant,
    connected: bool,
    /// 今のつながりの状態になったとき。
    linked_at: Instant,
    typed_at: Instant,
    running: bool,
    /// 最後に手すきになったとき。
    idle_at: Instant,
    /// 知らせ済みの期限。
    noticed: Option<Instant>,
}

impl Lifecycle {
    /// 開いた。まだだれもつながっていないので、切れているのと同じに扱う。
    pub fn new(now: Instant) -> Self {
        Self {
            opened: now,
            connected: false,
            linked_at: now,
            typed_at: now,
            running: false,
            idle_at: now,
            noticed: None,
        }
    }

    /// 画面がつないだ（別の画面が取ったときも）。
    pub fn connect(&mut self, now: Instant) {
        self.connected = true;
        self.linked_at = now;
        self.noticed = None;
    }

    /// 画面が切れた。もう切れていれば、前に切れたときのまま数える。
    pub fn disconnect(&mut self, now: Instant) {
        if self.connected {
            self.connected = false;
            self.linked_at = now;
        }
    }

    /// 画面から文字が届いた。
    pub fn typed(&mut self, now: Instant) {
        self.typed_at = now;
    }

    /// 前面がコマンドか（`running`）、シェルか。同じ状態を何度伝えてもよい。
    pub fn foreground(&mut self, running: bool, now: Instant) {
        if self.running && !running {
            self.idle_at = now;
        }
        self.running = running;
    }

    /// 今の状態が続いたときに、閉じる時刻とわけ。
    fn deadline(&self) -> (Instant, Reason) {
        let state = match (self.connected, self.running) {
            (true, true) => None,
            (true, false) => Some((
                self.typed_at.max(self.linked_at).max(self.idle_at) + IDLE,
                Reason::Idle,
            )),
            (false, true) => Some((self.linked_at + DETACHED_RUNNING, Reason::Detached)),
            (false, false) => Some((
                self.linked_at.max(self.idle_at) + DETACHED_IDLE,
                Reason::Detached,
            )),
        };
        let longest = (self.opened + LONGEST, Reason::Longest);
        match state {
            Some(state) if state.0 <= longest.0 => state,
            _ => longest,
        }
    }

    /// 今どうするか。見張りが決まった間隔で呼ぶ。
    pub fn check(&mut self, now: Instant) -> Verdict {
        let (at, reason) = self.deadline();
        let left = at.saturating_duration_since(now);
        if left.is_zero() {
            return Verdict::Close(reason);
        }
        if self.connected && left <= NOTICE && self.noticed != Some(at) {
            self.noticed = Some(at);
            return Verdict::Notice(reason, left);
        }
        Verdict::Keep
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEC: Duration = Duration::from_secs(1);
    const MIN: Duration = Duration::from_secs(60);

    /// 設計で決めた長さ。ほかの試験は定数を使うので、長さそのものはここで見る。
    #[test]
    fn the_lengths_are_the_ones_we_decided() {
        assert_eq!(
            [IDLE, DETACHED_IDLE, DETACHED_RUNNING, LONGEST, NOTICE].map(|time| time.as_secs()),
            [3600, 600, 3600, 43200, 120]
        );
    }

    /// 開いてからの時間で動かす。
    struct Run {
        start: Instant,
        life: Lifecycle,
    }

    impl Run {
        fn new() -> Self {
            let start = Instant::now();
            Self {
                start,
                life: Lifecycle::new(start),
            }
        }

        fn at(&mut self, after: Duration, act: impl FnOnce(&mut Lifecycle, Instant)) -> &mut Self {
            act(&mut self.life, self.start + after);
            self
        }

        fn check(&mut self, after: Duration) -> Verdict {
            self.life.check(self.start + after)
        }

        /// `after` の1秒前はまだ閉じず、ちょうどで `reason` で閉じる。
        fn closes_at(&mut self, after: Duration, reason: Reason) {
            let before = self.check(after - SEC);
            assert!(!matches!(before, Verdict::Close(_)), "早い: {before:?}");
            assert_eq!(self.check(after), Verdict::Close(reason));
            // 過ぎても同じ。
            assert_eq!(self.check(after + MIN), Verdict::Close(reason));
        }
    }

    #[test]
    fn a_terminal_nobody_connects_to_is_closed() {
        Run::new().closes_at(DETACHED_IDLE, Reason::Detached);
    }

    #[test]
    fn connected_and_idle_counts_from_the_last_key() {
        let mut run = Run::new();
        run.at(MIN, |l, now| l.connect(now));
        run.at(30 * MIN, |l, now| l.typed(now));
        run.closes_at(30 * MIN + IDLE, Reason::Idle);
        // 打たなければ、つないだときから。
        let mut run = Run::new();
        run.at(MIN, |l, now| l.connect(now));
        run.closes_at(MIN + IDLE, Reason::Idle);
    }

    #[test]
    fn connected_and_running_lasts_until_the_longest() {
        let mut run = Run::new();
        run.at(MIN, |l, now| l.connect(now));
        run.at(2 * MIN, |l, now| l.foreground(true, now));
        run.closes_at(LONGEST, Reason::Longest);
    }

    #[test]
    fn detached_and_idle_counts_from_the_disconnect() {
        let mut run = Run::new();
        run.at(MIN, |l, now| l.connect(now));
        run.at(20 * MIN, |l, now| l.disconnect(now));
        // もう一度切れたと言われても、数え直さない。
        run.at(25 * MIN, |l, now| l.disconnect(now));
        run.closes_at(20 * MIN + DETACHED_IDLE, Reason::Detached);
    }

    #[test]
    fn detached_and_running_lasts_an_hour() {
        let mut run = Run::new();
        run.at(MIN, |l, now| l.connect(now));
        run.at(2 * MIN, |l, now| l.foreground(true, now));
        run.at(3 * MIN, |l, now| l.disconnect(now));
        run.closes_at(3 * MIN + DETACHED_RUNNING, Reason::Detached);
    }

    /// 裏に回して12分後にビルドが終わっても、そこから10分は結果を見に戻れる。
    #[test]
    fn a_command_that_ends_while_detached_leaves_time_to_look() {
        let mut run = Run::new();
        run.at(MIN, |l, now| l.connect(now));
        run.at(2 * MIN, |l, now| l.foreground(true, now));
        run.at(3 * MIN, |l, now| l.disconnect(now));
        run.at(15 * MIN, |l, now| l.foreground(false, now));
        // 同じ状態を伝え続けても延びない。
        run.at(20 * MIN, |l, now| l.foreground(false, now));
        run.closes_at(15 * MIN + DETACHED_IDLE, Reason::Detached);
    }

    /// つないだまま70分のコマンドが終わっても、すぐには閉じない。
    #[test]
    fn a_long_command_that_ends_while_connected_does_not_close_at_once() {
        let mut run = Run::new();
        run.at(MIN, |l, now| l.connect(now));
        run.at(2 * MIN, |l, now| l.typed(now));
        run.at(2 * MIN, |l, now| l.foreground(true, now));
        run.at(72 * MIN, |l, now| l.foreground(false, now));
        assert_eq!(run.check(72 * MIN), Verdict::Keep);
        run.closes_at(72 * MIN + IDLE, Reason::Idle);
    }

    #[test]
    fn coming_back_restarts_the_clock() {
        let mut run = Run::new();
        run.at(MIN, |l, now| l.connect(now));
        run.at(2 * MIN, |l, now| l.disconnect(now));
        run.at(11 * MIN, |l, now| l.connect(now));
        assert_eq!(run.check(12 * MIN + SEC), Verdict::Keep);
        run.closes_at(11 * MIN + IDLE, Reason::Idle);
    }

    #[test]
    fn the_longest_wins_when_it_comes_first() {
        let mut run = Run::new();
        run.at(MIN, |l, now| l.connect(now));
        run.at(LONGEST - 30 * MIN, |l, now| l.typed(now));
        run.closes_at(LONGEST, Reason::Longest);
        // 切れて動いているときも同じ。
        let mut run = Run::new();
        run.at(MIN, |l, now| l.connect(now));
        run.at(2 * MIN, |l, now| l.foreground(true, now));
        run.at(LONGEST - 5 * MIN, |l, now| l.disconnect(now));
        run.closes_at(LONGEST, Reason::Longest);
    }

    #[test]
    fn notice_comes_once_per_deadline_and_only_while_connected() {
        let mut run = Run::new();
        run.at(Duration::ZERO, |l, now| l.connect(now));
        assert_eq!(run.check(IDLE - NOTICE - SEC), Verdict::Keep);
        assert_eq!(
            run.check(IDLE - NOTICE),
            Verdict::Notice(Reason::Idle, NOTICE)
        );
        assert_eq!(run.check(IDLE - MIN), Verdict::Keep);
        // 打てば期限が延び、次の期限の前にまた知らせる。
        run.at(IDLE - MIN, |l, now| l.typed(now));
        assert_eq!(run.check(IDLE), Verdict::Keep);
        assert_eq!(
            run.check(2 * IDLE - MIN - NOTICE),
            Verdict::Notice(Reason::Idle, NOTICE)
        );
        // 別の画面がつないだら、その画面にも知らせる。
        let mut run = Run::new();
        run.at(MIN, |l, now| l.connect(now));
        run.at(2 * MIN, |l, now| l.foreground(true, now));
        assert_eq!(
            run.check(LONGEST - MIN),
            Verdict::Notice(Reason::Longest, MIN)
        );
        run.at(LONGEST - MIN, |l, now| l.connect(now));
        assert_eq!(
            run.check(LONGEST - 30 * SEC),
            Verdict::Notice(Reason::Longest, 30 * SEC)
        );
        // 切れていれば知らせない。
        let mut run = Run::new();
        assert_eq!(run.check(DETACHED_IDLE - SEC), Verdict::Keep);
    }
}
