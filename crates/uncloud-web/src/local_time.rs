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

/// Day `date` of the month `months` from now. JavaScript carries days outside
/// the month over, so zero is the last day of the month before.
fn in_month(months: i32, date: i32) -> String {
    let now = Date::new_0();
    day(&Date::new_with_year_month_day(
        now.get_full_year(),
        now.get_month() as i32 + months,
        date,
    ))
}

pub fn today() -> String {
    day(&Date::new_0())
}

pub fn days_ago(days: i32) -> String {
    in_month(0, Date::new_0().get_date() as i32 - days)
}

/// First and last day of the month `offset` months from now.
pub fn month(offset: i32) -> (String, String) {
    (in_month(offset, 1), in_month(offset + 1, 0))
}

/// First and last day of the year `offset` years from now.
pub fn year(offset: i32) -> (String, String) {
    let year = Date::new_0().get_full_year() as i32 + offset;
    (format!("{year:04}-01-01"), format!("{year:04}-12-31"))
}
