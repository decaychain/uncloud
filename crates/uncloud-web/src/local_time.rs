//! Dates in the user's time zone. The server sends and stores UTC, so its
//! text shows the wrong day around midnight.

use js_sys::Date;
use wasm_bindgen::JsValue;

fn day(date: &Date) -> String {
    format!(
        "{:04}-{:02}-{:02}",
        date.get_full_year(),
        date.get_month() + 1,
        date.get_date()
    )
}

/// `2026-12-23 20:49` for an RFC 3339 time. Anything else comes back as is.
pub fn date_time(value: &str) -> String {
    let date = Date::new(&JsValue::from_str(value));
    if date.get_time().is_nan() {
        return value.to_string();
    }
    format!(
        "{} {:02}:{:02}",
        day(&date),
        date.get_hours(),
        date.get_minutes()
    )
}
