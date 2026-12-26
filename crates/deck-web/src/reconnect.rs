//! 出来事のストリームをいつ開き直すかの決まり。ブラウザなしで試験できるよう、時刻は引数で受ける。
//!
//! つなぎ直しは諦めない。回数で止めず、待ちは [`MAX_RETRY_MS`] で頭打ちにする。
//! 画面が前面に戻ったときと回線が戻ったときは、待ちを切り上げてすぐ試す。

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

/// つながってから、読み直しを頼むまでの間（ミリ秒）。つながってすぐ「続きを送れない」と届くと、全体を取り直して
/// もう一度つなぐ。この間を置いて、読み直しを1回にまとめる。
pub const SETTLE_MS: f64 = 500.0;

/// つながり直したあとに頼む読み直し（#925）。切れている間は何も頼まず、つながって落ち着いたら1回だけ頼む。
#[derive(Debug, Default)]
pub struct CatchUp {
    /// 1度でも全体を取れたか。最初の1回は、画面もこれから読むので数えない。
    started: bool,
    lost: bool,
    resynced: bool,
    online_since: Option<f64>,
}

/// 頼む読み直し。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reread {
    /// 切れていた。失敗したままの取得をやり直す。
    pub lost: bool,
    /// 出来事の続きを受けられず、全体を取り直した。出来事で読み直すものは、抜けた分があるので読み直す。
    pub resynced: bool,
}

impl CatchUp {
    /// 切れた。
    pub fn lost(&mut self) {
        self.lost = true;
        self.online_since = None;
    }

    /// 全体を取れた。
    pub fn fetched(&mut self) {
        self.resynced |= self.started;
        self.started = true;
    }

    /// ストリームを閉じて、開き直すところ。
    pub fn reopening(&mut self) {
        self.online_since = None;
    }

    /// つながった。
    pub fn online(&mut self, now_ms: f64) {
        self.online_since.get_or_insert(now_ms);
    }

    /// つながって [`SETTLE_MS`] たっていて、頼む読み直しがあれば返す。1度返したら、次に切れるまで返さない。
    pub fn take(&mut self, now_ms: f64) -> Option<Reread> {
        let settled = self
            .online_since
            .is_some_and(|since| now_ms - since >= SETTLE_MS);
        if !settled || !(self.lost || self.resynced) {
            return None;
        }
        Some(Reread {
            lost: std::mem::take(&mut self.lost),
            resynced: std::mem::take(&mut self.resynced),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_connection_asks_for_nothing() {
        let mut catch_up = CatchUp::default();
        catch_up.reopening();
        catch_up.fetched();
        catch_up.online(0.0);
        assert_eq!(catch_up.take(10_000.0), None);
    }

    #[test]
    fn a_short_cut_retries_only_what_failed() {
        let mut catch_up = CatchUp::default();
        catch_up.fetched();
        catch_up.online(0.0);
        catch_up.lost();
        // 切れている間は頼まない。
        assert_eq!(catch_up.take(5_000.0), None);
        catch_up.online(6_000.0);
        assert_eq!(catch_up.take(6_100.0), None);
        let reread = Reread {
            lost: true,
            resynced: false,
        };
        assert_eq!(catch_up.take(6_500.0), Some(reread));
        assert_eq!(catch_up.take(7_000.0), None);
    }

    #[test]
    fn a_gap_right_after_reconnecting_is_one_reread() {
        let mut catch_up = CatchUp::default();
        catch_up.fetched();
        catch_up.online(0.0);
        catch_up.lost();
        catch_up.online(1_000.0);
        // つながってすぐ、続きを受けられないと分かって、全体を取り直した。
        catch_up.reopening();
        catch_up.fetched();
        assert_eq!(catch_up.take(3_000.0), None);
        catch_up.online(3_000.0);
        catch_up.online(3_400.0);
        let both = Reread {
            lost: true,
            resynced: true,
        };
        assert_eq!(catch_up.take(3_500.0), Some(both));
        assert_eq!(catch_up.take(9_000.0), None);
    }

    #[test]
    fn starting_offline_retries_after_the_first_connection() {
        let mut catch_up = CatchUp::default();
        catch_up.lost();
        catch_up.fetched();
        catch_up.online(1_000.0);
        let reread = Reread {
            lost: true,
            resynced: false,
        };
        assert_eq!(catch_up.take(2_000.0), Some(reread));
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
}
