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

/// Fails unless `value` is a string holding a UTC timestamp in exactly the form Keystone stores:
/// `YYYY-MM-DDTHH:MM:SSZ`, optionally with 1 to 9 fractional digits before the `Z`
/// (`2026-12-01T09:00:00.25Z`), on a real calendar date, with seconds 00 to 59.
///
/// Refused although jiff or Relate would take them: a missing seconds field (`T09:00Z`), a leap
/// second (`T23:59:60Z`: Relate stores it as given, jiff reads it as `:59`, so the two would
/// disagree), a space or lowercase `t`/`z`, the basic form (`20261201T090000Z`), more than 9
/// fractional digits (Relate truncates them), a signed or 5-digit year, and any offset.
pub fn check_utc(param: &str, value: Option<&Value>) -> Result<()> {
    let bad = |v: String| Error::BadTimestamp {
        param: param.to_string(),
        value: v,
    };
    match value {
        None => Err(bad("missing".into())),
        Some(Value::String(v)) if is_exact_utc(v) => Ok(()),
        Some(Value::String(v)) => Err(bad(format!("`{v}`"))),
        Some(other) => Err(bad(format!("{other:?}"))),
    }
}

/// The shape `YYYY-MM-DDTHH:MM:SS[.f{1,9}]Z`, checked byte by byte, then parsed by jiff for the
/// calendar (no 30 February, no hour 24). The seconds must be at most 59.
fn is_exact_utc(v: &str) -> bool {
    let b = v.as_bytes();
    let digits = |r: std::ops::Range<usize>| b[r].iter().all(u8::is_ascii_digit);
    if b.len() < 20 || b[b.len() - 1] != b'Z' {
        return false;
    }
    let shape = digits(0..4)
        && b[4] == b'-'
        && digits(5..7)
        && b[7] == b'-'
        && digits(8..10)
        && b[10] == b'T'
        && digits(11..13)
        && b[13] == b':'
        && digits(14..16)
        && b[16] == b':'
        && digits(17..19);
    let fraction = &b[19..b.len() - 1];
    let fraction_ok = fraction.is_empty()
        || (fraction[0] == b'.'
            && (2..=10).contains(&fraction.len())
            && fraction[1..].iter().all(u8::is_ascii_digit));
    shape && fraction_ok && &v[17..19] <= "59" && v.parse::<Timestamp>().is_ok()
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
///
/// The answer queries (`submit_answer`, `record_answer`) compute `Answer.day` themselves, in
/// Cypher, from `$answered_at` and `Meta.timezone`, so no caller passes a day. This is the same
/// computation in Rust, for reads and for tests that check the two agree.
pub fn local_day(answered_at: &str, timezone: &str) -> Result<String> {
    check_utc("answered_at", Some(&Value::String(answered_at.into())))?;
    let zone = TimeZone::get(timezone).map_err(|_| Error::BadTimezone(timezone.to_string()))?;
    let ts: Timestamp = answered_at.parse().map_err(|_| Error::BadTimestamp {
        param: "answered_at".into(),
        value: answered_at.into(),
    })?;
    Ok(zone.to_datetime(ts).date().to_string())
}
