//! Time handling. Every timestamp Keystone stores is UTC, passed in from Rust as RFC 3339 with
//! a `Z`; queries never read the clock. The student's local date for an answer is computed here
//! from the answer time and the store's timezone (`Meta.timezone`) and stored as `Answer.day`.

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use relate::Value;

use crate::{Error, Result};

/// The current time as UTC RFC 3339 with a `Z`, for the `$now` parameter.
pub fn now_utc() -> String {
    Timestamp::now().to_string()
}

/// Fails unless `value` is a string holding a UTC RFC 3339 timestamp that ends in `Z`.
pub fn check_utc(param: &str, value: Option<&Value>) -> Result<()> {
    let bad = |v: String| Error::BadTimestamp {
        param: param.to_string(),
        value: v,
    };
    match value {
        None => Err(bad("missing".into())),
        Some(Value::String(v)) if v.ends_with('Z') && v.parse::<Timestamp>().is_ok() => Ok(()),
        Some(Value::String(v)) => Err(bad(format!("`{v}`"))),
        Some(other) => Err(bad(format!("{other:?}"))),
    }
}

/// Fails unless `value` is a string holding an ISO date, `YYYY-MM-DD`.
pub fn check_day(param: &str, value: Option<&Value>) -> Result<()> {
    let bad = |v: String| Error::BadDay {
        param: param.to_string(),
        value: v,
    };
    match value {
        None => Err(bad("missing".into())),
        Some(Value::String(v)) if v.len() == 10 && v.parse::<Date>().is_ok() => Ok(()),
        Some(Value::String(v)) => Err(bad(format!("`{v}`"))),
        Some(other) => Err(bad(format!("{other:?}"))),
    }
}

/// Fails unless `name` is an IANA timezone name known to the bundled tz database.
pub fn check_timezone(name: &str) -> Result<()> {
    TimeZone::get(name)
        .map(|_| ())
        .map_err(|_| Error::BadTimezone(name.to_string()))
}

/// The student's local date (`YYYY-MM-DD`) for a UTC timestamp, in the IANA zone `timezone`.
/// This is the value passed as `$day` to `record_answer`.
pub fn local_day(answered_at: &str, timezone: &str) -> Result<String> {
    check_utc("answered_at", Some(&Value::String(answered_at.into())))?;
    let zone = TimeZone::get(timezone).map_err(|_| Error::BadTimezone(timezone.to_string()))?;
    let ts: Timestamp = answered_at.parse().map_err(|_| Error::BadTimestamp {
        param: "answered_at".into(),
        value: answered_at.into(),
    })?;
    Ok(zone.to_datetime(ts).date().to_string())
}
