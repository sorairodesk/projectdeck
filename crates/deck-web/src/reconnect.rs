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

#[cfg(test)]
mod tests {
    use super::*;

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
