//! おやすみモード（#412）の画面のうち、ブラウザなしで試せる部分。
//!
//! 寝る前に上のバーの月のボタンから ON にし、終わる時刻（既定は次の朝の [`DEFAULT_CLOCK`]）を選ぶ。
//! ON の間は、どの画面でも本文の上に「おやすみモード中」の帯を出す。終わる時刻は端末の時間帯で計算し、
//! サービスへは時刻（UTC）で渡す（サービスは時間帯を持たない。`deck_api::OvernightMode`）。
//! サービスが受け付ける終わる時刻は、今から [`MAX_OVERNIGHT_HOURS`] 時間まで。

use deck_api::{MAX_OVERNIGHT_HOURS, OvernightMode, Timestamp};

/// 終わる時刻の既定（端末の時間帯の時刻）。
pub const DEFAULT_CLOCK: &str = "08:00";

/// 時刻の入力の値（`HH:MM`）を、時と分にする。読めなければ `None`。
pub fn parse_clock(value: &str) -> Option<(i64, i64)> {
    let (h, m) = value.trim().split_once(':')?;
    let (h, m): (i64, i64) = (h.parse().ok()?, m.get(..2)?.parse().ok()?);
    ((0..24).contains(&h) && (0..60).contains(&m)).then_some((h, m))
}

/// `now` より後で、いちばん近い `h:m`（`offset` は時間帯の UTC からの差、秒）。いつも今から24時間以内。
pub fn next_at(now: Timestamp, offset: i64, h: i64, m: i64) -> Option<Timestamp> {
    let local = now.unix_secs() + offset;
    let midnight = local - local.rem_euclid(86_400);
    let mut at = midnight + h * 3600 + m * 60;
    if at <= local {
        at += 86_400;
    }
    Timestamp::from_unix_secs(at - offset)
}

/// 時刻の入力の値（`HH:MM`）を、`now` より後のいちばん近いその時刻にする。読めなければ `None`。
pub fn until_from_clock(value: &str, now: Timestamp, offset: i64) -> Option<Timestamp> {
    let (h, m) = parse_clock(value)?;
    next_at(now, offset, h, m)
}

/// その時刻の、時刻の入力の値（`HH:MM`）。
pub fn clock_value(at: Timestamp, offset: i64) -> String {
    let secs = (at.unix_secs() + offset).rem_euclid(86_400);
    format!("{:02}:{:02}", secs / 3600, secs % 3600 / 60)
}

/// 終わる時刻の言い方。今日なら「今日 8:00」、明日なら「明日 8:00」。
pub fn until_label(until: Timestamp, now: Timestamp, offset: i64) -> String {
    let local = until.unix_secs() + offset;
    let days = local.div_euclid(86_400) - (now.unix_secs() + offset).div_euclid(86_400);
    let secs = local.rem_euclid(86_400);
    let time = format!("{}:{:02}", secs / 3600, secs % 3600 / 60);
    match days {
        0 => format!("今日 {time}"),
        1 => format!("明日 {time}"),
        _ => time,
    }
}

/// ON か（終わる時刻を過ぎたものは、サービスに聞き直す前でも OFF とみなす）。ON なら終わる時刻。
pub fn active_until(mode: &OvernightMode, now: Timestamp) -> Option<Timestamp> {
    mode.active
        .filter(|span| span.contains(now))
        .map(|span| span.until)
}

/// サービスが受け付ける終わる時刻か（今より後で、今から24時間まで）。
pub fn accepts(until: Timestamp, now: Timestamp) -> bool {
    let ahead = until.unix_secs() - now.unix_secs();
    ahead > 0 && ahead <= MAX_OVERNIGHT_HOURS * 3600
}

#[cfg(test)]
mod tests {
    use deck_api::OvernightSpan;

    use super::*;

    /// 日本の時間帯。
    const JST: i64 = 9 * 3600;

    /// 2026-12-13 の日本時間 `h:m`。
    fn jst(h: i64, m: i64) -> Timestamp {
        // 2026-12-13 00:00 JST = 2026-12-12 15:00 UTC。
        let midnight = 1_797_087_600;
        Timestamp::from_unix_secs(midnight + h * 3600 + m * 60).unwrap()
    }

    #[test]
    fn clocks_read_only_real_times() {
        assert_eq!(parse_clock("08:00"), Some((8, 0)));
        assert_eq!(parse_clock("23:59"), Some((23, 59)));
        // 秒の付いた値（ブラウザによっては付く）。
        assert_eq!(parse_clock("07:30:00"), Some((7, 30)));
        assert_eq!(parse_clock("24:00"), None);
        assert_eq!(parse_clock("8"), None);
        assert_eq!(parse_clock(""), None);
    }

    #[test]
    fn the_next_morning_is_within_a_day() {
        // 夜の 23:30 に 8:00 を選ぶと、次の朝。
        let night = jst(23, 30);
        let until = until_from_clock(DEFAULT_CLOCK, night, JST).unwrap();
        assert_eq!(until.unix_secs() - night.unix_secs(), 8 * 3600 + 30 * 60);
        assert_eq!(until_label(until, night, JST), "明日 8:00");
        assert_eq!(clock_value(until, JST), "08:00");
        assert!(accepts(until, night));
        // 0 時を過ぎてから選ぶと、その日の朝。
        let late = jst(1, 0);
        let until = until_from_clock(DEFAULT_CLOCK, late, JST).unwrap();
        assert_eq!(until.unix_secs() - late.unix_secs(), 7 * 3600);
        assert_eq!(until_label(until, late, JST), "今日 8:00");
        // ちょうどその時刻なら、次の日（24時間後）。
        let now = jst(8, 0);
        let until = until_from_clock(DEFAULT_CLOCK, now, JST).unwrap();
        assert_eq!(until.unix_secs() - now.unix_secs(), 86_400);
        assert!(accepts(until, now));
        assert!(!accepts(now, now));
    }

    #[test]
    fn a_passed_night_reads_as_off() {
        let mode = OvernightMode {
            active: Some(OvernightSpan {
                since: jst(0, 0),
                until: jst(8, 0),
            }),
            last: None,
        };
        assert_eq!(active_until(&mode, jst(3, 0)), Some(jst(8, 0)));
        assert_eq!(active_until(&mode, jst(8, 0)), None);
        assert_eq!(active_until(&OvernightMode::default(), jst(3, 0)), None);
    }
}
