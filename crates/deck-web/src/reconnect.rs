//! 出来事のストリームをいつ開き直すかの決まり。ブラウザなしで試験できるよう、時刻は引数で受ける。
//!
//! つなぎ直しは諦めない。回数で止めず、待ちは [`MAX_RETRY_MS`] で頭打ちにする。
//! 画面が前面に戻ったときと回線が戻ったときは、待ちを切り上げてすぐ試す。

use deck_api::Rev;

use crate::base::Connection;

/// 最初のつなぎ直しまでの待ち。
pub const MIN_RETRY_MS: i32 = 1_000;
/// つなぎ直しの待ちの上限。
pub const MAX_RETRY_MS: i32 = 30_000;
/// サービスは `ping=true` のストリームに、この間隔で `event: ping` を送る（deck-service の `PING`）。
pub const PING_MS: f64 = 15_000.0;
/// 画面が見えている間、この時間なにも届かなければ、黙って死んだ接続とみなして開き直す。
pub const STALE_MS: f64 = 40_000.0;
/// 前面に戻ったとき、最後に届いてからこの時間たっていれば、届くのを待たずに開き直す。
pub const WAKE_STALE_MS: f64 = PING_MS + 5_000.0;

/// 開き直しのきっかけになるブラウザの出来事。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wake {
    /// 画面が見えるようになった（`visibilitychange`）。
    Visible,
    /// ページが表示された（`pageshow`。戻るで開いたときを含む）。
    PageShow,
    /// 回線が戻った（`online`）。
    Online,
}

/// `failures` 回続けて失敗したあとの待ち。1秒から倍にして30秒で頭打ちにする。
pub fn retry_delay(failures: u32) -> i32 {
    let shift = failures.saturating_sub(1).min(5);
    (MIN_RETRY_MS << shift).min(MAX_RETRY_MS)
}

/// きっかけを受けて、今のストリームを捨てて開き直すか。
///
/// 回線が戻ったときは必ず開き直す。前面に戻ったときは、最後に何か届いてから
/// [`WAKE_STALE_MS`] たっていれば開き直す（裏にいる間に止められていることが多いため）。
pub fn reopen_on_wake(wake: Wake, now_ms: f64, last_seen_ms: f64) -> bool {
    match wake {
        Wake::Online => true,
        Wake::Visible | Wake::PageShow => now_ms - last_seen_ms > WAKE_STALE_MS,
    }
}

/// 黙って死んだ接続か。裏にいる間はブラウザが止めることがあるので、見えている間だけ判断する。
pub fn is_stale(now_ms: f64, last_seen_ms: f64, visible: bool) -> bool {
    visible && now_ms - last_seen_ms > STALE_MS
}

/// `until` まで、あと何秒か（切り上げ、過ぎていれば0）。つなぎ直しの待ちを画面に出すのに使う。
pub fn seconds_left(now: f64, until: f64) -> u32 {
    let ms = (until - now).max(0.0);
    // 待ちは30秒まで（`MAX_RETRY_MS`）なので、u32 に収まる。
    (ms / 1000.0).ceil() as u32
}

/// つながってから、読み直しを頼むまでの間（ミリ秒）。頼んだあと、次を頼むまでの間にも使う。つながってすぐ、
/// 切れていた間の出来事がまとめて届いたり、「続きを送れない」と届いて全体を取り直したりするので、間を置いて1回に
/// まとめる。
pub const SETTLE_MS: f64 = 500.0;

/// 出来事をきっかけにした取得を、いつ画面に頼むか（#925）。切れている間は何も頼まず、つながって落ち着いたら
/// 1回だけ頼む。
#[derive(Debug, Default)]
pub struct CatchUp {
    /// 1度でも全体を取れたか。滞りなく取れた最初の1回は、画面もほぼ同時に読むので数えない。
    started: bool,
    lost: bool,
    threads: bool,
    online_since: Option<f64>,
    asked_at: Option<f64>,
}

/// 頼む読み直し。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reread {
    /// 切れていた。失敗したままの取得をやり直す。
    pub lost: bool,
    /// スレッドの出来事が届いたか、全体を取り直したので抜けた出来事があるかもしれない。
    pub threads: bool,
}

impl CatchUp {
    /// 切れた。
    pub fn lost(&mut self) {
        self.lost = true;
        self.online_since = None;
    }

    /// 全体を取れた。取った版より前の出来事は、このあと届かない。
    pub fn fetched(&mut self) {
        self.threads |= self.started || self.lost;
        self.started = true;
    }

    /// スレッドの出来事が届いた。
    pub fn thread_event(&mut self) {
        self.threads = true;
    }

    /// ストリームを閉じて、開き直すところ。
    pub fn reopening(&mut self) {
        self.online_since = None;
    }

    /// つながった。
    pub fn online(&mut self, now_ms: f64) {
        self.online_since.get_or_insert(now_ms);
    }

    /// つながってからも、前に頼んでからも [`SETTLE_MS`] たっていて、頼むものがあれば返す。返したものは消える。
    pub fn take(&mut self, now_ms: f64) -> Option<Reread> {
        // 端末の時計が戻ったときは、待ち続けない。
        let calm = |since: f64| now_ms < since || now_ms - since >= SETTLE_MS;
        let settled = self.online_since.is_some_and(calm) && self.asked_at.is_none_or(calm);
        if !settled || !(self.lost || self.threads) {
            return None;
        }
        self.asked_at = Some(now_ms);
        Some(Reread {
            lost: std::mem::take(&mut self.lost),
            threads: std::mem::take(&mut self.threads),
        })
    }
}

/// 出来事のストリームと別に取った全体の版 `fetched` を、手元（版 `current`）に入れてよいか。
///
/// つながっていない間は入れない。開き直すときは手元の版から受けるので、版だけが先に進むと、間の出来事が届かない
/// （#2372）。手元より古い版も入れない。
pub fn take_fetched(connection: &Connection, current: Option<Rev>, fetched: Rev) -> bool {
    matches!(connection, Connection::Online) && current.is_some_and(|rev| fetched >= rev)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAILED: Option<Reread> = Some(Reread {
        lost: true,
        threads: false,
    });
    const THREADS: Option<Reread> = Some(Reread {
        lost: false,
        threads: true,
    });
    const BOTH: Option<Reread> = Some(Reread {
        lost: true,
        threads: true,
    });

    /// 滞りなく始まって、つながっている。
    fn running() -> CatchUp {
        let mut catch_up = CatchUp::default();
        catch_up.reopening();
        catch_up.fetched();
        catch_up.online(0.0);
        catch_up
    }

    #[test]
    fn first_connection_asks_for_nothing() {
        assert_eq!(running().take(10_000.0), None);
    }

    #[test]
    fn a_short_cut_retries_only_what_failed() {
        let mut catch_up = running();
        catch_up.lost();
        // 切れている間は頼まない。
        assert_eq!(catch_up.take(5_000.0), None);
        catch_up.online(6_000.0);
        assert_eq!(catch_up.take(6_100.0), None);
        assert_eq!(catch_up.take(6_500.0), FAILED);
        assert_eq!(catch_up.take(8_000.0), None);
    }

    #[test]
    fn events_replayed_after_reconnecting_are_one_reread() {
        let mut catch_up = running();
        catch_up.lost();
        catch_up.online(1_000.0);
        for n in 0..300 {
            catch_up.thread_event();
            assert_eq!(catch_up.take(1_000.0 + f64::from(n)), None);
        }
        assert_eq!(catch_up.take(1_500.0), BOTH);
        assert_eq!(catch_up.take(9_000.0), None);
    }

    #[test]
    fn a_gap_right_after_reconnecting_is_one_reread() {
        let mut catch_up = running();
        catch_up.lost();
        catch_up.online(1_000.0);
        // つながってすぐ、続きを受けられないと分かって、全体を取り直した。
        catch_up.reopening();
        catch_up.fetched();
        assert_eq!(catch_up.take(3_000.0), None);
        catch_up.online(3_000.0);
        catch_up.online(3_400.0);
        assert_eq!(catch_up.take(3_500.0), BOTH);
        assert_eq!(catch_up.take(9_000.0), None);
    }

    #[test]
    fn starting_offline_may_have_missed_events() {
        let mut catch_up = CatchUp::default();
        catch_up.lost();
        catch_up.fetched();
        catch_up.online(1_000.0);
        assert_eq!(catch_up.take(2_000.0), BOTH);
    }

    #[test]
    fn one_event_is_read_at_once_and_a_burst_is_paced() {
        let mut catch_up = running();
        catch_up.thread_event();
        assert_eq!(catch_up.take(20_000.0), THREADS);
        catch_up.thread_event();
        catch_up.thread_event();
        assert_eq!(catch_up.take(20_100.0), None);
        assert_eq!(catch_up.take(20_500.0), THREADS);
        assert_eq!(catch_up.take(30_000.0), None);
    }

    #[test]
    fn a_clock_set_back_does_not_hold_the_reread() {
        let mut catch_up = running();
        catch_up.thread_event();
        assert_eq!(catch_up.take(3_600_000.0), THREADS);
        catch_up.thread_event();
        assert_eq!(catch_up.take(1_000.0), THREADS);
    }

    #[test]
    fn retry_doubles_from_one_second_and_stops_at_thirty() {
        let delays: Vec<i32> = (1..=8).map(retry_delay).collect();
        assert_eq!(
            delays,
            [1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000, 30_000]
        );
        assert_eq!(retry_delay(0), MIN_RETRY_MS);
        assert_eq!(retry_delay(u32::MAX), MAX_RETRY_MS);
    }

    #[test]
    fn online_always_reopens() {
        assert!(reopen_on_wake(Wake::Online, 1_000.0, 1_000.0));
    }

    #[test]
    fn coming_back_reopens_only_when_nothing_arrived_lately() {
        let last = 100_000.0;
        for wake in [Wake::Visible, Wake::PageShow] {
            assert!(!reopen_on_wake(wake, last + 10_000.0, last));
            assert!(reopen_on_wake(wake, last + 21_000.0, last));
        }
    }

    #[test]
    fn stale_only_while_visible() {
        let last = 0.0;
        assert!(!is_stale(39_000.0, last, true));
        assert!(is_stale(41_000.0, last, true));
        assert!(!is_stale(600_000.0, last, false));
    }

    #[test]
    fn seconds_left_rounds_up_and_stops_at_zero() {
        assert_eq!(seconds_left(0.0, 4_001.0), 5);
        assert_eq!(seconds_left(0.0, 4_000.0), 4);
        assert_eq!(seconds_left(0.0, 1.0), 1);
        assert_eq!(seconds_left(5_000.0, 4_000.0), 0);
    }

    #[test]
    fn a_fetched_state_is_taken_only_while_connected() {
        let current = Some(Rev(5));
        assert!(take_fetched(&Connection::Online, current, Rev(5)));
        assert!(take_fetched(&Connection::Online, current, Rev(9)));
        assert!(!take_fetched(&Connection::Online, current, Rev(4)));
        assert!(!take_fetched(&Connection::Online, None, Rev(9)));
        let offline = Connection::Offline("つなぎ直している".into());
        assert!(!take_fetched(&offline, current, Rev(9)));
        assert!(!take_fetched(&Connection::Connecting, current, Rev(9)));
    }
}
