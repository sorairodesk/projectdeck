//! 時刻の表示。ブラウザの時間帯で `12/2 14:30` の形にする。会話の日付の区切りに使う日付もここで決める。

use deck_api::Timestamp;
use js_sys::Date;
use wasm_bindgen::JsValue;

use crate::day_break::LocalDate;

pub fn local_time(at: Timestamp) -> String {
    let date = Date::new(&JsValue::from_f64(at.unix_secs() as f64 * 1000.0));
    format!(
        "{}/{} {}:{:02}",
        date.get_month() + 1,
        date.get_date(),
        date.get_hours(),
        date.get_minutes()
    )
}

/// 今の時刻。
pub fn now() -> Timestamp {
    let secs = (Date::now() / 1000.0) as i64;
    Timestamp::from_unix_secs(secs).unwrap_or_else(|| Timestamp::from_unix_secs(0).unwrap())
}

/// ブラウザの時間帯の、UTC からの差（秒）。日本なら 32400。
pub fn utc_offset_secs() -> i64 {
    -(Date::new_0().get_timezone_offset() as i64) * 60
}

/// ブラウザの時間帯での、その時刻の日付。夏時間のある時間帯でも、その時刻の時差で決まる。
pub fn local_date(at: Timestamp) -> LocalDate {
    let date = Date::new(&JsValue::from_f64(at.unix_secs() as f64 * 1000.0));
    LocalDate {
        year: date.get_full_year() as i32,
        month: date.get_month() + 1,
        day: date.get_date(),
        weekday: date.get_day(),
    }
}

/// ブラウザの時間帯での今年。
pub fn this_year() -> i32 {
    Date::new_0().get_full_year() as i32
}
