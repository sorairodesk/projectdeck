//! 時刻の表示。ブラウザの時間帯で `12/2 14:30` の形にする。

use deck_api::Timestamp;
use js_sys::Date;
use wasm_bindgen::JsValue;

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
