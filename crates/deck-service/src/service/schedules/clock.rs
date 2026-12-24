//! 予定の時計。
//!
//! UTC の時刻に直さず、**その場所の時計の文字（年月日 時:分）どうしで比べる。** UTC から場所の時刻への
//! 変換はいつも1つに決まるので、夏時間で「ない」時刻も「2つある」時刻も、特別に扱わずに1回だけ動く。

use chrono::{DateTime, Datelike, Days, Duration, Local, NaiveDate, NaiveDateTime, NaiveTime};
use deck_api::{ScheduleDay, ScheduleTrigger, Timestamp};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

const FORMAT: &str = "%Y-%m-%dT%H:%M";
/// 1回にまとめた回を数える上限。
const COUNT_MAX: u32 = 999;

/// 場所の時計の、分までの時刻。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct LocalMinute(NaiveDateTime);

impl LocalMinute {
    pub(super) fn parse(text: &str) -> Option<Self> {
        NaiveDateTime::parse_from_str(text, FORMAT).ok().map(Self)
    }

    /// `self` が `other` より `hours` 時間以上先か。
    pub(super) fn ahead_of(self, other: Self, hours: i64) -> bool {
        self.0 - other.0 >= Duration::hours(hours)
    }

    /// 題に足す日付。
    pub(super) fn month_day(self) -> String {
        format!("{}/{}", self.0.month(), self.0.day())
    }

    /// 人が読む文に入れる日付と時刻。
    pub(super) fn month_day_time(self) -> String {
        format!("{} {}", self.month_day(), self.0.format("%H:%M"))
    }
}

impl std::fmt::Display for LocalMinute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0.format(FORMAT))
    }
}

impl Serialize for LocalMinute {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for LocalMinute {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text)
            .ok_or_else(|| serde::de::Error::custom(format!("時刻を読めない: {text}")))
    }
}

/// サービスの PC の時間帯での今と、その時差（`+09:00`）。
pub(super) fn local(now: Timestamp) -> (LocalMinute, String) {
    let local = DateTime::from_timestamp(now.unix_secs(), 0)
        .unwrap_or_default()
        .with_timezone(&Local);
    (
        LocalMinute(local.naive_local()),
        local.format("%:z").to_string(),
    )
}

fn time(text: &str) -> Option<NaiveTime> {
    // `9:0` のような形は受けない。画面と記録の字をそろえるため。
    (text.len() == 5)
        .then(|| NaiveTime::parse_from_str(text, "%H:%M").ok())
        .flatten()
}

/// 時刻の予定として使えるか。だめなら理由。出来事の予定はここでは見ない。
pub(super) fn check(trigger: &ScheduleTrigger) -> Result<(), String> {
    let at = match trigger {
        ScheduleTrigger::Daily { time } => time,
        ScheduleTrigger::Weekly { days, time } => {
            if days.is_empty() {
                return Err("曜日を1つ以上選ぶ".into());
            }
            time
        }
        ScheduleTrigger::Monthly { day, time } => {
            if !(1..=31).contains(day) {
                return Err("日は 1〜31 にする".into());
            }
            time
        }
        ScheduleTrigger::PrOpened | ScheduleTrigger::BranchRed { .. } => return Ok(()),
    };
    time(at)
        .map(|_| ())
        .ok_or_else(|| "時刻は 09:00 の形で書く".into())
}

/// その日に回があるか。
fn on(trigger: &ScheduleTrigger, date: NaiveDate) -> bool {
    match trigger {
        ScheduleTrigger::Daily { .. } => true,
        ScheduleTrigger::Weekly { days, .. } => days.iter().any(|day| {
            let number = match day {
                ScheduleDay::Mon => 0,
                ScheduleDay::Tue => 1,
                ScheduleDay::Wed => 2,
                ScheduleDay::Thu => 3,
                ScheduleDay::Fri => 4,
                ScheduleDay::Sat => 5,
                ScheduleDay::Sun => 6,
            };
            date.weekday().num_days_from_monday() == number
        }),
        // その月にない日は月末にする。
        ScheduleTrigger::Monthly { day, .. } => {
            let last = u32::from(date.num_days_in_month());
            date.day() == u32::from(*day).min(last)
        }
        ScheduleTrigger::PrOpened | ScheduleTrigger::BranchRed { .. } => false,
    }
}

fn time_of(trigger: &ScheduleTrigger) -> Option<NaiveTime> {
    match trigger {
        ScheduleTrigger::Daily { time: at }
        | ScheduleTrigger::Weekly { time: at, .. }
        | ScheduleTrigger::Monthly { time: at, .. } => time(at),
        ScheduleTrigger::PrOpened | ScheduleTrigger::BranchRed { .. } => None,
    }
}

/// いちばん長い間隔（毎月31日 → 月末）より長い日数。
const LOOK_DAYS: u64 = 32;

/// `now` 以前でいちばん新しい回。
pub(super) fn latest(trigger: &ScheduleTrigger, now: LocalMinute) -> Option<LocalMinute> {
    let at = time_of(trigger)?;
    (0..=LOOK_DAYS)
        .filter_map(|back| now.0.date().checked_sub_days(Days::new(back)))
        .filter(|date| on(trigger, *date))
        .map(|date| LocalMinute(date.and_time(at)))
        .find(|slot| *slot <= now)
}

/// `now` より後でいちばん早い回。
pub(super) fn next(trigger: &ScheduleTrigger, now: LocalMinute) -> Option<LocalMinute> {
    let at = time_of(trigger)?;
    (0..=LOOK_DAYS)
        .filter_map(|ahead| now.0.date().checked_add_days(Days::new(ahead)))
        .filter(|date| on(trigger, *date))
        .map(|date| LocalMinute(date.and_time(at)))
        .find(|slot| *slot > now)
}

/// `base` より後、`slot` までの回の数。
pub(super) fn count(trigger: &ScheduleTrigger, base: LocalMinute, slot: LocalMinute) -> u32 {
    let mut found = 0;
    let mut at = base;
    while found < COUNT_MAX {
        match next(trigger, at) {
            Some(slotted) if slotted <= slot => {
                found += 1;
                at = slotted;
            }
            _ => break,
        }
    }
    found.max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> LocalMinute {
        LocalMinute::parse(text).unwrap()
    }

    fn daily(time: &str) -> ScheduleTrigger {
        ScheduleTrigger::Daily { time: time.into() }
    }

    fn weekly(days: &[ScheduleDay], time: &str) -> ScheduleTrigger {
        ScheduleTrigger::Weekly {
            days: days.to_vec(),
            time: time.into(),
        }
    }

    fn monthly(day: u8) -> ScheduleTrigger {
        ScheduleTrigger::Monthly {
            day,
            time: "09:00".into(),
        }
    }

    #[test]
    fn finds_the_latest_and_the_next_turn() {
        let cases = [
            (
                daily("09:00"),
                "2026-12-24T08:59",
                "2026-12-23T09:00",
                "2026-12-24T09:00",
            ),
            (
                daily("09:00"),
                "2026-12-24T09:00",
                "2026-12-24T09:00",
                "2026-12-25T09:00",
            ),
            // 12/24 は木曜。
            (
                weekly(&[ScheduleDay::Mon, ScheduleDay::Fri], "09:00"),
                "2026-12-24T10:00",
                "2026-12-21T09:00",
                "2026-12-25T09:00",
            ),
            (
                weekly(&[ScheduleDay::Thu], "09:00"),
                "2026-12-24T08:00",
                "2026-12-17T09:00",
                "2026-12-24T09:00",
            ),
            (
                monthly(31),
                "2027-03-01T00:00",
                "2027-02-28T09:00",
                "2027-03-31T09:00",
            ),
            (
                monthly(31),
                "2027-04-30T09:00",
                "2027-04-30T09:00",
                "2027-05-31T09:00",
            ),
            // うるう年の2月。
            (
                monthly(30),
                "2028-02-29T08:00",
                "2028-01-30T09:00",
                "2028-02-29T09:00",
            ),
            (
                monthly(1),
                "2026-12-31T23:59",
                "2026-12-01T09:00",
                "2027-01-01T09:00",
            ),
        ];
        for (trigger, now, latest_turn, next_turn) in cases {
            assert_eq!(
                latest(&trigger, at(now)),
                Some(at(latest_turn)),
                "{trigger:?} {now}"
            );
            assert_eq!(
                next(&trigger, at(now)),
                Some(at(next_turn)),
                "{trigger:?} {now}"
            );
        }
    }

    #[test]
    fn counts_the_turns_that_were_missed() {
        let base = at("2026-12-21T09:00");
        assert_eq!(count(&daily("09:00"), base, at("2026-12-24T09:00")), 3);
        assert_eq!(count(&daily("09:00"), base, at("2026-12-22T09:00")), 1);
        // 何年も止まっていても、数えるのは上限まで。
        assert_eq!(
            count(&daily("09:00"), at("2000-01-01T09:00"), base),
            COUNT_MAX
        );
    }

    /// 時計の文字の並びに `base` を進めながら当て、動いた回を返す。
    fn turns(trigger: &ScheduleTrigger, mut base: LocalMinute, clock: &[&str]) -> Vec<String> {
        let mut out = Vec::new();
        for now in clock {
            if let Some(slot) = latest(trigger, at(now)).filter(|slot| *slot > base) {
                out.push(slot.to_string());
                base = slot;
            }
        }
        out
    }

    #[test]
    fn a_clock_change_neither_loses_nor_repeats_a_turn() {
        let base = at("2027-03-13T12:00");
        // 夏時間の始まり：01:59 の次が 03:00 で、02:30 がない。
        let spring = ["2027-03-14T01:59", "2027-03-14T03:00", "2027-03-14T03:01"];
        assert_eq!(turns(&daily("02:30"), base, &spring), ["2027-03-14T02:30"]);
        // 夏時間の終わり：01:59 の次が 01:00 で、01:30 が2回ある。
        let autumn = [
            "2027-11-07T01:29",
            "2027-11-07T01:30",
            "2027-11-07T01:59",
            "2027-11-07T01:00",
            "2027-11-07T01:30",
            "2027-11-07T02:00",
        ];
        let base = at("2027-11-06T12:00");
        assert_eq!(turns(&daily("01:30"), base, &autumn), ["2027-11-07T01:30"]);
        // 時間帯を変えて時計が戻っても、同じ日の同じ時刻は二度動かない。
        let moved = [
            "2026-12-24T09:00",
            "2026-12-24T00:30",
            "2026-12-24T09:00",
            "2026-12-25T09:00",
        ];
        let base = at("2026-12-23T12:00");
        assert_eq!(
            turns(&daily("09:00"), base, &moved),
            ["2026-12-24T09:00", "2026-12-25T09:00"]
        );
    }

    #[test]
    fn refuses_times_and_days_that_do_not_exist() {
        for ok in [
            daily("00:00"),
            daily("23:59"),
            monthly(31),
            weekly(&[ScheduleDay::Sun], "09:00"),
        ] {
            assert_eq!(check(&ok), Ok(()), "{ok:?}");
        }
        for bad in [
            daily("24:00"),
            daily("9:00"),
            daily("09:60"),
            daily(""),
            daily("09：00"),
        ] {
            assert!(check(&bad).is_err(), "{bad:?}");
        }
        assert!(check(&monthly(0)).is_err());
        assert!(check(&monthly(32)).is_err());
        assert!(check(&weekly(&[], "09:00")).is_err());
    }

    #[test]
    fn a_minute_reads_back_what_it_wrote() {
        let text = serde_json::to_string(&at("2026-12-24T09:05")).unwrap();
        assert_eq!(text, "\"2026-12-24T09:05\"");
        assert_eq!(
            serde_json::from_str::<LocalMinute>(&text).unwrap(),
            at("2026-12-24T09:05")
        );
        assert!(serde_json::from_str::<LocalMinute>("\"2026-12-24\"").is_err());
        assert_eq!(at("2026-12-04T09:05").month_day(), "12/4");
    }
}
