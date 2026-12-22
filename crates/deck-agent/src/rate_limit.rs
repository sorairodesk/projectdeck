//! Claude の利用枠が切れたことを、stream-json の行から読む（#683）。
//!
//! 読むのは2つ。どちらも「どの枠が、いつ戻るか」（[`RateLimit`]）にする。
//!
//! - `rate_limit_event` の行：`rate_limit_info` の `status` が `rejected` のとき。`isUsingOverage` が
//!   `true`（追加の従量課金に入った）のときも、枠切れとして返す（従量課金は使わない決まり）。項目の名前と
//!   `rateLimitType` の値は、公式の Agent SDK（Python）の `RateLimitInfo` のとおり。
//! - 失敗した `result` の文：`You've hit your session limit · resets 3:45pm` の形（公式の Error
//!   reference）。session・weekly・Opus・Sonnet の4つ。支出の上限（`monthly spend limit` など）は見ない。
//!
//! 戻る時刻が読めないか、その枠ではありえない時刻（もう過ぎた、先すぎる）なら、session は5時間後、ほかは
//! 24時間後とみなす（[`RateLimitSource::Guess`]）。読み違えた時刻で、ずっと使わないままにしないため。
//!
//! 読むだけで、状態は持たない。どのアカウントの枠かは呼ぶ側が決める。

use deck_api::Timestamp;
use serde_json::Value;

const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;

/// `resetsAt` がこれより大きければミリ秒とみなす（秒なら西暦 5138 年）。公式の資料は「Unix timestamp」と
/// だけ書いていて、第三者の資料にはミリ秒の例があるので、どちらでも読む。
const MILLIS_FROM: f64 = 1e11;

/// 切れた枠の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RateLimitKind {
    /// 5時間の枠（全モデル共通）。
    Session,
    /// 週の枠（全モデル共通）。
    Weekly,
    /// Opus だけの枠。
    Opus,
    /// Sonnet だけの枠。
    Sonnet,
    /// 追加の従量課金に入った（どの枠が切れたかは分からない）。全モデル共通とみなす。
    Overage,
}

impl RateLimitKind {
    const ALL: [Self; 5] = [
        Self::Session,
        Self::Weekly,
        Self::Opus,
        Self::Sonnet,
        Self::Overage,
    ];

    /// 残すときの名前。
    pub fn name(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Weekly => "weekly",
            Self::Opus => "opus",
            Self::Sonnet => "sonnet",
            Self::Overage => "overage",
        }
    }

    /// [`Self::name`] の逆。知らない名前は `None`。
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }

    /// `model`（`opus` や完全な名前）で始める作業が、この枠に当たるか。モデルが決まっていないときは、
    /// モデルごとの枠には当たらないとみなす。
    pub fn applies_to(self, model: Option<&str>) -> bool {
        let family = match self {
            Self::Session | Self::Weekly | Self::Overage => return true,
            Self::Opus => "opus",
            Self::Sonnet => "sonnet",
        };
        model.is_some_and(|model| model.to_ascii_lowercase().contains(family))
    }

    /// 戻る時刻が読めないときに、もう一度試すまでの秒数。
    fn retry_secs(self) -> i64 {
        match self {
            Self::Session => 5 * HOUR,
            _ => DAY,
        }
    }

    /// 戻る時刻として受ける、いちばん先（秒）。窓の長さ（5時間・7日）に少しの余裕を足す。
    fn longest_secs(self) -> i64 {
        match self {
            Self::Session => 6 * HOUR,
            _ => 8 * DAY,
        }
    }
}

/// 戻る時刻をどこから読んだか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateLimitSource {
    /// `rate_limit_event` の `resetsAt`。
    Event,
    /// `result` の文。
    ResultText,
    /// 読めなかったので、枠の種類から決めた。
    Guess,
}

impl RateLimitSource {
    const ALL: [Self; 3] = [Self::Event, Self::ResultText, Self::Guess];

    /// 残すときの名前。
    pub fn name(self) -> &'static str {
        match self {
            Self::Event => "event",
            Self::ResultText => "result_text",
            Self::Guess => "guess",
        }
    }

    /// [`Self::name`] の逆。知らない名前は `None`。
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|source| source.name() == name)
    }
}

/// 切れた枠と、戻る時刻。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimit {
    pub kind: RateLimitKind,
    /// この時刻を過ぎたら、また使えるとみなす。
    pub until: Timestamp,
    pub source: RateLimitSource,
}

/// stream-json の1行（`line`）から、枠切れを読む。枠切れでない行は `None`。
///
/// `utc_offset_secs` は、その claude が動いている PC の時間帯（UTC との差、秒）。`result` の文の時刻は
/// その PC の時間帯で書かれるので、読むのに要る。分からなければ `None` にする（文の時刻は読まない）。
pub fn rate_limit_of(
    line: &Value,
    now: Timestamp,
    utc_offset_secs: Option<i32>,
) -> Option<RateLimit> {
    match line["type"].as_str()? {
        "rate_limit_event" => event_limit(&line["rate_limit_info"], now),
        "result" if line["is_error"].as_bool() == Some(true) => {
            result_limit(line["result"].as_str()?, now, utc_offset_secs)
        }
        _ => None,
    }
}

/// `rate_limit_info` から読む。
fn event_limit(info: &Value, now: Timestamp) -> Option<RateLimit> {
    let overage = info["isUsingOverage"].as_bool() == Some(true);
    if info["status"].as_str() != Some("rejected") && !overage {
        return None;
    }
    let kind = match info["rateLimitType"].as_str() {
        Some("five_hour") => RateLimitKind::Session,
        Some("seven_day_opus") => RateLimitKind::Opus,
        Some("seven_day_sonnet") => RateLimitKind::Sonnet,
        // 知らない週の枠は、全モデル共通とみなす（当てずに使い続けるより、次のアカウントへ回す）。
        Some(kind) if kind.starts_with("seven_day") => RateLimitKind::Weekly,
        Some("overage") => RateLimitKind::Overage,
        _ if overage => RateLimitKind::Overage,
        // 種類が分からない枠切れも、短いほうの枠とみなして回す。
        _ => RateLimitKind::Session,
    };
    let until = info["resetsAt"].as_f64().and_then(|at| {
        let secs = if at >= MILLIS_FROM { at / 1000.0 } else { at };
        // 範囲の外の値は i64 の端になり、`limit` が「ありえない時刻」として捨てる。
        Timestamp::from_unix_secs(secs as i64)
    });
    Some(limit(kind, until, RateLimitSource::Event, now))
}

/// `result` の文から読む。
fn result_limit(text: &str, now: Timestamp, utc_offset_secs: Option<i32>) -> Option<RateLimit> {
    let lower = text.to_ascii_lowercase();
    // `You've` の `'` は別の字形のことがあるので、そのあとから照らす。
    let (_, rest) = lower.split_once("hit your ")?;
    let (kind, rest) = [
        ("session limit", RateLimitKind::Session),
        ("weekly limit", RateLimitKind::Weekly),
        ("opus limit", RateLimitKind::Opus),
        ("sonnet limit", RateLimitKind::Sonnet),
    ]
    .into_iter()
    .find_map(|(name, kind)| Some((kind, rest.strip_prefix(name)?)))?;
    let line = rest.lines().next().unwrap_or("");
    let until = line
        .split_once("resets ")
        .and_then(|(_, when)| reset_time(when, now, utc_offset_secs));
    Some(limit(kind, until, RateLimitSource::ResultText, now))
}

/// 読めた時刻がその枠でありえるならそれを、でなければ種類から決めた時刻を使う。
fn limit(
    kind: RateLimitKind,
    until: Option<Timestamp>,
    source: RateLimitSource,
    now: Timestamp,
) -> RateLimit {
    let now = now.unix_secs();
    let (until, source) = until
        .filter(|at| at.unix_secs() > now && at.unix_secs() <= now + kind.longest_secs())
        .map_or_else(
            || {
                let at = Timestamp::from_unix_secs(now + kind.retry_secs());
                (at.expect("今から1日後は範囲内"), RateLimitSource::Guess)
            },
            |at| (at, source),
        );
    RateLimit {
        kind,
        until,
        source,
    }
}

/// `resets ` のあとの文（小文字）を、`now` のあとで最初に来る時刻として読む。読めるのは
/// `3:45pm`・`mon 12:00am`・`dec 25, 3pm`（`dec 25 at 3pm`）と、そのうしろの `(asia/tokyo)`。
/// かっこの中の時間帯は claude の動く PC のものなので、`utc` のほかは `utc_offset_secs` で読む。
fn reset_time(when: &str, now: Timestamp, utc_offset_secs: Option<i32>) -> Option<Timestamp> {
    let (when, zone) = match when.split_once('(') {
        Some((when, rest)) => (when, Some(rest.split_once(')')?.0.trim())),
        None => (when, None),
    };
    let offset = match zone {
        Some("utc") => 0,
        _ => i64::from(utc_offset_secs?),
    };
    let when = when.split('·').next().unwrap_or("").replace(',', " ");
    let words: Vec<&str> = when.split_whitespace().filter(|w| *w != "at").collect();
    // その PC の時計で数えた秒（UTC の暦として読む）。
    let local = now.unix_secs() + offset;
    let today = local.div_euclid(DAY);
    let found = match words.as_slice() {
        [clock] => {
            let at = today * DAY + clock_secs(clock)?;
            if at > local { at } else { at + DAY }
        }
        [day, clock] => {
            let clock = clock_secs(clock)?;
            let day = i64::try_from(WEEKDAYS.iter().position(|d| day.starts_with(d))?).ok()?;
            let at = (today + (day - today).rem_euclid(7)) * DAY + clock;
            if at > local { at } else { at + 7 * DAY }
        }
        [month, day, clock] => {
            let clock = clock_secs(clock)?;
            let month = MONTHS.iter().position(|m| month.starts_with(m))? + 1;
            let day: u32 = day.parse().ok()?;
            let year: i32 = Timestamp::from_unix_secs(local)?
                .to_string()
                .get(..4)?
                .parse()
                .ok()?;
            // 年は書かれないので、今年と来年のうち、あとに来るほう。
            [year, year + 1].into_iter().find_map(|year| {
                let midnight = format!("{year:04}-{month:02}-{day:02}T00:00:00Z");
                let at = Timestamp::parse_rfc3339(&midnight).ok()?.unix_secs() + clock;
                (at > local).then_some(at)
            })?
        }
        _ => return None,
    };
    Timestamp::from_unix_secs(found - offset)
}

/// UNIX 時刻の0日目（1970-01-01、木曜）から並べた曜日。
const WEEKDAYS: [&str; 7] = ["thu", "fri", "sat", "sun", "mon", "tue", "wed"];
const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

/// `3:45pm`・`11pm` を、0時からの秒に直す。
fn clock_secs(text: &str) -> Option<i64> {
    let (time, afternoon) = match text.strip_suffix("am") {
        Some(time) => (time, false),
        None => (text.strip_suffix("pm")?, true),
    };
    let (hour, minute) = time.split_once(':').unwrap_or((time, "0"));
    let hour: i64 = hour.parse().ok()?;
    let minute: i64 = minute.parse().ok()?;
    if !(1..=12).contains(&hour) || !(0..60).contains(&minute) {
        return None;
    }
    Some(((hour % 12) + if afternoon { 12 } else { 0 }) * HOUR + minute * 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const JST: Option<i32> = Some(9 * 3600);

    fn at(text: &str) -> Timestamp {
        Timestamp::parse_rfc3339(text).unwrap()
    }

    /// 2026-12-22（火）13:00 JST。
    fn now() -> Timestamp {
        at("2026-12-22T04:00:00Z")
    }

    fn event(info: Value) -> Option<RateLimit> {
        let line = json!({"type": "rate_limit_event", "rate_limit_info": info});
        rate_limit_of(&line, now(), None)
    }

    fn result(text: &str, offset: Option<i32>) -> Option<RateLimit> {
        let line =
            json!({"type": "result", "subtype": "success", "is_error": true, "result": text});
        rate_limit_of(&line, now(), offset)
    }

    fn found(kind: RateLimitKind, until: &str, source: RateLimitSource) -> Option<RateLimit> {
        Some(RateLimit {
            kind,
            until: at(until),
            source,
        })
    }

    #[test]
    fn a_rejected_event_gives_the_kind_and_the_reset_time() {
        use RateLimitKind::*;
        let reset = at("2026-12-22T06:45:00Z").unix_secs();
        for (name, kind) in [
            ("five_hour", Session),
            ("seven_day", Weekly),
            ("seven_day_opus", Opus),
            ("seven_day_sonnet", Sonnet),
            ("overage", Overage),
            // 知らない種類も枠切れとして返す。
            ("seven_day_other", Weekly),
            ("something_new", Session),
        ] {
            // 秒でもミリ秒でも読む。
            for resets_at in [reset, reset * 1000] {
                let info =
                    json!({"status": "rejected", "rateLimitType": name, "resetsAt": resets_at});
                assert_eq!(
                    event(info),
                    found(kind, "2026-12-22T06:45:00Z", RateLimitSource::Event),
                    "{name} {resets_at}"
                );
            }
        }
    }

    #[test]
    fn allowed_events_are_not_limits_unless_they_spend_extra_money() {
        let reset = at("2026-12-22T06:45:00Z").unix_secs();
        for status in ["allowed", "allowed_warning"] {
            let info = json!({"status": status, "rateLimitType": "five_hour", "resetsAt": reset,
                              "overageStatus": "rejected", "isUsingOverage": false});
            assert_eq!(event(info), None, "{status}");
        }
        assert_eq!(event(json!({})), None);
        assert_eq!(event(Value::Null), None);
        let line = json!({"type": "rate_limit_event"});
        assert_eq!(rate_limit_of(&line, now(), JST), None);

        let info = json!({"status": "allowed", "rateLimitType": "five_hour", "resetsAt": reset,
                          "isUsingOverage": true});
        assert_eq!(
            event(info),
            found(
                RateLimitKind::Session,
                "2026-12-22T06:45:00Z",
                RateLimitSource::Event
            )
        );
        // どの枠か分からない従量課金は、すぐには試し直さない。
        assert_eq!(
            event(json!({"status": "allowed", "isUsingOverage": true})),
            found(
                RateLimitKind::Overage,
                "2026-12-23T04:00:00Z",
                RateLimitSource::Guess
            )
        );
    }

    #[test]
    fn an_unusable_reset_time_falls_back_to_the_window() {
        let past = now().unix_secs() - 1;
        for (name, resets_at, until) in [
            ("five_hour", Value::Null, "2026-12-22T09:00:00Z"),
            ("five_hour", json!("soon"), "2026-12-22T09:00:00Z"),
            ("five_hour", json!(past), "2026-12-22T09:00:00Z"),
            // 5時間の枠が10時間先に戻ることはない。
            ("five_hour", json!(past + 36_000), "2026-12-22T09:00:00Z"),
            ("seven_day", json!(0), "2026-12-23T04:00:00Z"),
            ("seven_day", json!(-1e300), "2026-12-23T04:00:00Z"),
            ("seven_day", json!(1e300), "2026-12-23T04:00:00Z"),
            ("seven_day", json!(past + 30 * DAY), "2026-12-23T04:00:00Z"),
            ("seven_day_opus", Value::Null, "2026-12-23T04:00:00Z"),
        ] {
            let info = json!({"status": "rejected", "rateLimitType": name, "resetsAt": resets_at});
            let limit = event(info).unwrap();
            assert_eq!(limit.until, at(until), "{name} {resets_at}");
            assert_eq!(limit.source, RateLimitSource::Guess, "{name} {resets_at}");
        }
    }

    #[test]
    fn the_result_text_gives_the_kind_and_the_local_reset_time() {
        use RateLimitKind::*;
        for (text, kind, until) in [
            // 13:00 のあとの 15:45（JST）。
            (
                "You've hit your session limit · resets 3:45pm",
                Session,
                "2026-12-22T06:45:00Z",
            ),
            (
                "You’ve hit your session limit · resets 5pm (Asia/Tokyo)",
                Session,
                "2026-12-22T08:00:00Z",
            ),
            (
                "You've hit your session limit · resets 8am (UTC)",
                Session,
                "2026-12-22T08:00:00Z",
            ),
            // 週の枠は、曜日か日付か、近ければ時刻だけ。
            (
                "You've hit your weekly limit · resets Mon 12:00am",
                Weekly,
                "2026-12-27T15:00:00Z",
            ),
            // 火曜の昼に見た「火曜の10時」は、来週。
            (
                "You've hit your weekly limit · resets Tue 10am",
                Weekly,
                "2026-12-29T01:00:00Z",
            ),
            (
                "You've hit your weekly limit · resets Tue 2pm",
                Weekly,
                "2026-12-22T05:00:00Z",
            ),
            (
                "You've hit your weekly limit · resets 10am (Asia/Tokyo) · /upgrade",
                Weekly,
                "2026-12-23T01:00:00Z",
            ),
            (
                "You've hit your Opus limit · resets Dec 25, 3pm (Asia/Tokyo)",
                Opus,
                "2026-12-25T06:00:00Z",
            ),
            (
                "You've hit your Sonnet limit · resets Dec 25 at 12:30pm\nmore",
                Sonnet,
                "2026-12-25T03:30:00Z",
            ),
        ] {
            assert_eq!(
                result(text, JST),
                found(kind, until, RateLimitSource::ResultText),
                "{text}"
            );
        }
        // 年をまたぐ日付。
        let line = json!({"type": "result", "is_error": true,
                          "result": "You've hit your weekly limit · resets Jan 2, 9am"});
        let limit = rate_limit_of(&line, at("2026-12-30T00:00:00Z"), JST).unwrap();
        assert_eq!(limit.until, at("2027-01-02T00:00:00Z"));
    }

    #[test]
    fn a_result_without_a_readable_time_falls_back_to_the_window() {
        for (text, offset, until) in [
            ("You've hit your session limit", JST, "2026-12-22T09:00:00Z"),
            (
                "You've hit your session limit · resets later",
                JST,
                "2026-12-22T09:00:00Z",
            ),
            (
                "You've hit your session limit · resets 25pm",
                JST,
                "2026-12-22T09:00:00Z",
            ),
            // その PC の時間帯が分からない。
            (
                "You've hit your session limit · resets 3:45pm",
                None,
                "2026-12-22T09:00:00Z",
            ),
            // 過ぎた時刻は翌日になり、5時間の枠ではありえない。
            (
                "You've hit your session limit · resets 12:59pm",
                JST,
                "2026-12-22T09:00:00Z",
            ),
            (
                "You've hit your weekly limit · resets Feb 30, 3pm",
                JST,
                "2026-12-23T04:00:00Z",
            ),
            ("You've hit your Opus limit", JST, "2026-12-23T04:00:00Z"),
        ] {
            let limit = result(text, offset).unwrap();
            assert_eq!(limit.until, at(until), "{text}");
            assert_eq!(limit.source, RateLimitSource::Guess, "{text}");
        }
    }

    #[test]
    fn other_lines_are_not_limits() {
        for text in [
            "",
            "You've used 85% of your session limit · resets 3:45pm",
            "You've hit your monthly spend limit",
            "Request rejected (429)",
        ] {
            assert_eq!(result(text, JST), None, "{text}");
        }
        // 成功した返事の中の引用と、ほかの行。
        let text = "You've hit your session limit · resets 3:45pm";
        for line in [
            json!({"type": "result", "is_error": false, "result": text}),
            json!({"type": "result", "result": text}),
            json!({"type": "result", "is_error": true}),
            json!({"type": "assistant", "is_error": true, "result": text}),
            json!({}),
            json!([1]),
        ] {
            assert_eq!(rate_limit_of(&line, now(), JST), None, "{line}");
        }
    }

    #[test]
    fn model_limits_only_apply_to_that_model() {
        use RateLimitKind::*;
        for kind in [Session, Weekly, Overage] {
            assert!(kind.applies_to(None) && kind.applies_to(Some("sonnet")));
        }
        assert!(Opus.applies_to(Some("opus")) && Opus.applies_to(Some("claude-Opus-x")));
        assert!(!Opus.applies_to(Some("sonnet")) && !Opus.applies_to(None));
        assert!(Sonnet.applies_to(Some("sonnet")) && !Sonnet.applies_to(Some("opus")));
    }

    #[test]
    fn names_read_back() {
        for kind in RateLimitKind::ALL {
            assert_eq!(RateLimitKind::from_name(kind.name()), Some(kind));
        }
        for source in RateLimitSource::ALL {
            assert_eq!(RateLimitSource::from_name(source.name()), Some(source));
        }
        assert_eq!(RateLimitKind::from_name("later"), None);
    }
}
