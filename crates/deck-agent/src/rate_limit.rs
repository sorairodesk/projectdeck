//! Claude の利用枠が切れたことを、stream-json の行から読む（#683・#1223）。
//!
//! 読むのは2つ。どちらも [`LimitSignal`] にする。
//!
//! - `rate_limit_event` の行（`rate_limit_info`）。項目の名前と `rateLimitType` の値は、公式の Agent SDK
//!   （Python）の `RateLimitInfo` のとおり。CLI は、枠の状態が変わったときにだけこの行を出す。同じプロセスで
//!   続けて断られると、2回目からは次の文だけになる（2.1.355 を偽の API につないで確かめた）。
//!   - `isUsingOverage` が `true`（追加の従量課金で通っている）なら、`status` が何でも枠切れとする。従量課金は
//!     使わない決まり。通っている間も `status` は `rejected` のまま出ることがあるので、先に見る。
//!   - `status` が `rejected` なら枠切れ。
//!   - `allowed`・`allowed_warning` は、枠が使える印。ただし `overageInUse` が `true` なら、何の印にもしない。
//! - 失敗した `result` の文：`You've hit your session limit · resets 3:45pm` の形（公式の Error reference）と、
//!   従量課金を使い切ったときの `You're out of usage credits`・`You're out of extra usage`。
//!
//! 戻る時刻が読めないか、その枠ではありえない時刻（もう過ぎた、先すぎる）なら、時刻は `None` にする。読み違えた
//! 時刻で、ずっと使わないままにしないため。いつ試し直すかは、残す側が決める。
//!
//! 読むだけで、状態は持たない。どのアカウントの枠かは呼ぶ側が決める。

use deck_api::{HostId, SessionId, Timestamp, TurnId};
use serde_json::Value;

const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;

/// `resetsAt` がこれ以上ならミリ秒とみなす（秒なら西暦 5138 年）。CLI の中の説明は秒だが、第三者の資料には
/// ミリ秒の例があるので、どちらでも読む。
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
    /// Haiku だけの枠。
    Haiku,
    /// Fable だけの枠。
    Fable,
    /// 追加の従量課金の枠か支出の上限（どの枠が切れて従量課金に入ったかは分からない）。全モデル共通とみなす。
    Overage,
}

impl RateLimitKind {
    const ALL: [Self; 7] = [
        Self::Session,
        Self::Weekly,
        Self::Opus,
        Self::Sonnet,
        Self::Haiku,
        Self::Fable,
        Self::Overage,
    ];

    /// 残すときの名前。
    pub fn name(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Weekly => "weekly",
            Self::Opus => "opus",
            Self::Sonnet => "sonnet",
            Self::Haiku => "haiku",
            Self::Fable => "fable",
            Self::Overage => "overage",
        }
    }

    /// [`Self::name`] の逆。知らない名前は `None`。
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }

    /// 1つの系統のモデルだけの枠か。
    fn one_family(self) -> bool {
        !matches!(self, Self::Session | Self::Weekly | Self::Overage)
    }

    /// `text`（モデルの名前か、枠切れの文）に系統の名前が入っていれば、その系統だけの枠。
    fn family_in(text: &str) -> Option<Self> {
        let text = text.to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|kind| kind.one_family() && text.contains(kind.name()))
    }

    /// `model`（`opus` や完全な名前）で始める作業が、この枠に当たるか。モデルが決まっていないときは、
    /// モデルごとの枠には当たらないとみなす。
    pub fn applies_to(self, model: Option<&str>) -> bool {
        !self.one_family() || model.and_then(Self::family_in) == Some(self)
    }

    /// この枠が切れていれば、`other` の枠が切れているのと同じだけ使えないか。
    pub fn covers(self, other: Self) -> bool {
        !self.one_family() || self == other
    }

    /// 戻る時刻として受ける、いちばん先（秒）。窓の長さ（5時間・7日）に少しの余裕を足す。
    fn longest_secs(self) -> i64 {
        match self {
            Self::Session => 6 * HOUR,
            _ => 8 * DAY,
        }
    }
}

/// 枠切れを何から知ったか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateLimitSource {
    /// `rate_limit_event`。
    Event,
    /// `result` の文。
    ResultText,
}

impl RateLimitSource {
    /// 残すときの名前。
    pub fn name(self) -> &'static str {
        match self {
            Self::Event => "event",
            Self::ResultText => "result_text",
        }
    }

    /// [`Self::name`] の逆。知らない名前は `None`。
    pub fn from_name(name: &str) -> Option<Self> {
        [Self::Event, Self::ResultText]
            .into_iter()
            .find(|source| source.name() == name)
    }
}

/// 切れた枠と、戻る時刻。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimit {
    pub kind: RateLimitKind,
    /// この時刻を過ぎたら、また使えるとみなす。分からなければ `None`。
    pub until: Option<Timestamp>,
    pub source: RateLimitSource,
    /// 追加の従量課金で通っている。要求は断られていないので、ターンが失敗しても枠切れのせいではない。
    pub overage: bool,
}

/// 枠について分かったこと。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitSignal {
    /// 枠が切れた。
    Hit(RateLimit),
    /// 要求が枠の中で通った。その会話のモデルに当たる枠は、どれも切れていない。
    Allowed,
}

/// 動いているセッションから届いた、枠の知らせ（[`crate::AgentRuntime::drain_limits`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimitSeen {
    pub session: SessionId,
    /// セッションの動いている端末。既定のログインは端末ごとに違いうる。
    pub host: HostId,
    /// セッションの今のモデル。
    pub model: Option<String>,
    /// 知らせの属する、Deck の発言のターン。CLI が自分で始めたターンと、まだ分からないときは `None`。
    pub turn: Option<TurnId>,
    pub signal: LimitSignal,
}

/// stream-json の1行（`line`）から、枠の知らせを読む。関係のない行は `None`。
///
/// `model` は、その会話のモデル。`utc_offset_secs` は、その claude が動いている PC の時間帯（UTC との差、秒）。
/// `result` の文の時刻はその PC の時間帯で書かれるので、読むのに要る。分からなければ `None` にする
/// （UTC と書いてある時刻だけを読む）。
pub fn limit_signal(
    line: &Value,
    model: Option<&str>,
    now: Timestamp,
    utc_offset_secs: Option<i32>,
) -> Option<LimitSignal> {
    match line["type"].as_str()? {
        "rate_limit_event" => event_signal(&line["rate_limit_info"], model, now),
        "result" if line["is_error"].as_bool() == Some(true) => {
            result_limit(line["result"].as_str()?, now, utc_offset_secs).map(LimitSignal::Hit)
        }
        _ => None,
    }
}

/// `rate_limit_info` から読む。
fn event_signal(info: &Value, model: Option<&str>, now: Timestamp) -> Option<LimitSignal> {
    let overage = info["isUsingOverage"].as_bool() == Some(true);
    match info["status"].as_str() {
        _ if overage => {}
        Some("rejected") => {}
        Some("allowed" | "allowed_warning") => {
            let paying = info["overageInUse"].as_bool() == Some(true);
            return (!paying).then_some(LimitSignal::Allowed);
        }
        _ => return None,
    }
    let kind = match info["rateLimitType"].as_str() {
        Some("five_hour") => RateLimitKind::Session,
        Some("seven_day_opus") => RateLimitKind::Opus,
        Some("seven_day_sonnet") => RateLimitKind::Sonnet,
        // その会話のモデルの系統だけの枠。
        Some("seven_day_overage_included") => model
            .and_then(RateLimitKind::family_in)
            .unwrap_or(RateLimitKind::Weekly),
        // 知らない週の枠は、全モデル共通とみなす（当てずに使い続けるより、待つか次のアカウントへ回す）。
        Some(kind) if kind.starts_with("seven_day") => RateLimitKind::Weekly,
        Some("overage") => RateLimitKind::Overage,
        _ if overage => RateLimitKind::Overage,
        // 種類が分からない枠切れも、短いほうの枠とみなす。
        _ => RateLimitKind::Session,
    };
    let until = info["resetsAt"].as_f64().and_then(|at| {
        let secs = if at >= MILLIS_FROM { at / 1000.0 } else { at };
        // 範囲の外の値は i64 の端になり、`possible` が「ありえない時刻」として捨てる。
        Timestamp::from_unix_secs(secs as i64)
    });
    Some(LimitSignal::Hit(RateLimit {
        kind,
        until: possible(kind, until, now),
        source: RateLimitSource::Event,
        overage,
    }))
}

/// `result` の文から読む。
fn result_limit(text: &str, now: Timestamp, utc_offset_secs: Option<i32>) -> Option<RateLimit> {
    // `You've` の `'` は別の字形のことがある。
    let text = text.trim_start().to_ascii_lowercase().replace('’', "'");
    let line = text.lines().next()?;
    let (kind, rest) = if let Some(rest) = line.strip_prefix("you've hit your ") {
        // 枠の名前は `limit` の前にある（`limit` だけで、名前のないこともある）。
        let (name, rest) = rest.split_once("limit")?;
        (named_limit(name), rest)
    } else {
        let rest = ["you're out of usage credits", "you're out of extra usage"]
            .into_iter()
            .find_map(|head| line.strip_prefix(head))?;
        (RateLimitKind::Overage, rest)
    };
    let until = rest
        .split_once("resets ")
        .and_then(|(_, when)| reset_time(when, now, utc_offset_secs));
    Some(RateLimit {
        kind,
        until: possible(kind, until, now),
        source: RateLimitSource::ResultText,
        overage: false,
    })
}

/// 文に書かれた枠の名前（小文字）から、種類を決める。名前がないか知らないものは、短いほうの全モデルの枠と
/// みなす。
fn named_limit(name: &str) -> RateLimitKind {
    if let Some(family) = RateLimitKind::family_in(name) {
        family
    } else if name.contains("spend") || name.contains("monthly") {
        RateLimitKind::Overage
    } else if name.contains("weekly") {
        RateLimitKind::Weekly
    } else {
        RateLimitKind::Session
    }
}

/// その枠でありえる戻る時刻だけを残す。
fn possible(kind: RateLimitKind, until: Option<Timestamp>, now: Timestamp) -> Option<Timestamp> {
    let now = now.unix_secs();
    until.filter(|at| at.unix_secs() > now && at.unix_secs() <= now + kind.longest_secs())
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

    fn signal(info: Value) -> Option<LimitSignal> {
        let line = json!({"type": "rate_limit_event", "rate_limit_info": info});
        limit_signal(&line, Some("claude-opus-x"), now(), None)
    }

    fn hit(signal: Option<LimitSignal>) -> Option<RateLimit> {
        match signal? {
            LimitSignal::Hit(limit) => Some(limit),
            LimitSignal::Allowed => panic!("枠切れでない"),
        }
    }

    fn event(info: Value) -> Option<RateLimit> {
        hit(signal(info))
    }

    fn result(text: &str, offset: Option<i32>) -> Option<RateLimit> {
        let line =
            json!({"type": "result", "subtype": "success", "is_error": true, "result": text});
        hit(limit_signal(&line, None, now(), offset))
    }

    /// 戻る時刻（`until`）は RFC 3339。空なら分からない。
    fn found(kind: RateLimitKind, until: &str, source: RateLimitSource) -> Option<RateLimit> {
        Some(RateLimit {
            kind,
            until: (!until.is_empty()).then(|| at(until)),
            source,
            overage: false,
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
            // 会話のモデル（Opus）の系統だけの枠。
            ("seven_day_overage_included", Opus),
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
    fn the_shared_weekly_limit_follows_the_model_of_the_session() {
        use RateLimitKind::*;
        let line = json!({"type": "rate_limit_event", "rate_limit_info":
            {"status": "rejected", "rateLimitType": "seven_day_overage_included"}});
        for (model, kind) in [
            (Some("claude-sonnet-x"), Sonnet),
            (Some("claude-fable-x"), Fable),
            (Some("haiku"), Haiku),
            // 系統が分からなければ、全モデルを止める。
            (Some("something"), Weekly),
            (None, Weekly),
        ] {
            assert_eq!(
                hit(limit_signal(&line, model, now(), None)),
                found(kind, "", RateLimitSource::Event),
                "{model:?}"
            );
        }
    }

    #[test]
    fn allowed_events_say_the_limits_are_over_unless_they_spend_extra_money() {
        let reset = at("2026-12-22T06:45:00Z").unix_secs();
        for status in ["allowed", "allowed_warning"] {
            let info = json!({"status": status, "rateLimitType": "five_hour", "resetsAt": reset,
                              "overageStatus": "rejected", "isUsingOverage": false});
            assert_eq!(signal(info), Some(LimitSignal::Allowed), "{status}");
            // 従量課金に入っている間の行では、枠が戻ったことにしない。
            assert_eq!(
                signal(json!({"status": status, "overageInUse": true})),
                None
            );
        }
        for info in [json!({}), Value::Null, json!({"status": "later"})] {
            assert_eq!(signal(info), None);
        }
        let line = json!({"type": "rate_limit_event"});
        assert_eq!(limit_signal(&line, None, now(), JST), None);

        // 従量課金で通っている間は、`status` が何でも枠切れとし、そのしるしを付ける。
        for status in ["allowed", "rejected"] {
            let info = json!({"status": status, "rateLimitType": "five_hour", "resetsAt": reset,
                              "isUsingOverage": true});
            let limit = event(info).unwrap();
            assert!(limit.overage, "{status}");
            assert_eq!(limit.kind, RateLimitKind::Session);
            assert_eq!(limit.until, Some(at("2026-12-22T06:45:00Z")));
        }
        let unknown = event(json!({"status": "allowed", "isUsingOverage": true})).unwrap();
        assert_eq!(
            (unknown.kind, unknown.until),
            (RateLimitKind::Overage, None)
        );
    }

    #[test]
    fn an_unusable_reset_time_is_unknown() {
        let past = now().unix_secs() - 1;
        for (name, resets_at) in [
            ("five_hour", Value::Null),
            ("five_hour", json!("soon")),
            ("five_hour", json!(past)),
            // 5時間の枠が10時間先に戻ることはない。
            ("five_hour", json!(past + 36_000)),
            ("seven_day", json!(0)),
            ("seven_day", json!(-1e300)),
            ("seven_day", json!(1e300)),
            ("seven_day", json!(past + 30 * DAY)),
        ] {
            let info = json!({"status": "rejected", "rateLimitType": name, "resetsAt": resets_at});
            assert_eq!(event(info).unwrap().until, None, "{name} {resets_at}");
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
        let limit = hit(limit_signal(&line, None, at("2026-12-30T00:00:00Z"), JST)).unwrap();
        assert_eq!(limit.until, Some(at("2027-01-02T00:00:00Z")));
    }

    #[test]
    fn a_result_without_a_readable_time_still_gives_the_kind() {
        use RateLimitKind::*;
        for (text, offset, kind) in [
            ("You've hit your session limit", JST, Session),
            ("You've hit your session limit · resets later", JST, Session),
            ("You've hit your session limit · resets 25pm", JST, Session),
            // その PC の時間帯が分からない。
            (
                "You've hit your session limit · resets 3:45pm (Asia/Tokyo)",
                None,
                Session,
            ),
            // 過ぎた時刻は翌日になり、5時間の枠ではありえない。
            (
                "You've hit your session limit · resets 12:59pm",
                JST,
                Session,
            ),
            (
                "You've hit your weekly limit · resets Feb 30, 3pm",
                JST,
                Weekly,
            ),
            ("You've hit your Opus limit", JST, Opus),
            ("You've hit your weekly Fable limit", JST, Fable),
            // 種類の語がないか、知らない語。
            ("You've hit your limit", JST, Session),
            ("You've hit your usage limit · resets 3:45", JST, Session),
            ("You've hit your 5-hour limit", JST, Session),
            // 従量課金を使い切った、支出の上限に当たった。
            (
                "You've hit your monthly spend limit · /usage-credits to raise it",
                JST,
                Overage,
            ),
            ("You've hit your org's monthly usage limit", JST, Overage),
            (
                "You’re out of usage credits. Run /usage-credits to keep using Opus",
                JST,
                Overage,
            ),
            ("You're out of extra usage · resets 3pm", None, Overage),
        ] {
            assert_eq!(
                result(text, offset),
                found(kind, "", RateLimitSource::ResultText),
                "{text}"
            );
        }
    }

    #[test]
    fn other_lines_are_not_limits() {
        for text in [
            "",
            "You've used 85% of your session limit · resets 3:45pm",
            "You've hit your stride",
            "Request rejected (429)",
            // 文の途中の引用。
            "API Error: You've hit your session limit",
            "You've hit your\nsession limit",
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
            assert_eq!(limit_signal(&line, None, now(), JST), None, "{line}");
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
        assert!(Weekly.covers(Opus) && Session.covers(Weekly) && Opus.covers(Opus));
        assert!(!Opus.covers(Session) && !Opus.covers(Sonnet));
    }

    #[test]
    fn names_read_back() {
        for kind in RateLimitKind::ALL {
            assert_eq!(RateLimitKind::from_name(kind.name()), Some(kind));
        }
        for source in [RateLimitSource::Event, RateLimitSource::ResultText] {
            assert_eq!(RateLimitSource::from_name(source.name()), Some(source));
        }
        assert_eq!(RateLimitKind::from_name("later"), None);
    }
}
