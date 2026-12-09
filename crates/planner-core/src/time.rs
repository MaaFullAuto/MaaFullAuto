//! Business calendar is independent of the host timezone.
use chrono::{DateTime, Duration, NaiveDate, Timelike, Utc};
use chrono_tz::{Asia::Shanghai, Tz};
pub fn shanghai(instant: DateTime<Utc>) -> DateTime<Tz> {
    instant.with_timezone(&Shanghai)
}
pub fn game_day(instant: DateTime<Utc>) -> NaiveDate {
    let local = shanghai(instant);
    if local.hour() < 4 {
        local.date_naive() - Duration::days(1)
    } else {
        local.date_naive()
    }
}
