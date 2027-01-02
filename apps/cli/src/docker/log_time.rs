//! Docker log bounds: epoch seconds, calendar timestamps, or a duration ago.
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeDelta, Utc};

pub(super) fn parse(text: &str) -> Result<DateTime<Utc>, String> {
    if let Ok(time) = DateTime::parse_from_rfc3339(text) {
        return Ok(time.to_utc());
    }
    if let Some(local) = NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f")
        .ok()
        .or_else(|| {
            NaiveDate::parse_from_str(text, "%Y-%m-%d")
                .ok()?
                .and_hms_opt(0, 0, 0)
        })
        && let Some(time) = local.and_local_timezone(Local).single()
    {
        return Ok(time.to_utc());
    }
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    if let Ok(seconds) = whole.parse::<i64>()
        && fraction.bytes().all(|c| c.is_ascii_digit())
        && let Some(time) =
            DateTime::from_timestamp(seconds, fractional_nanos(fraction, 1_000_000_000) as u32)
    {
        return Ok(time);
    }
    duration(text)
        .and_then(|delta| Utc::now().checked_sub_signed(delta))
        .ok_or_else(|| "expected a timestamp, Unix seconds or a duration such as 1h30m".into())
}

fn fractional_nanos(digits: &str, unit: i64) -> i64 {
    let mut nanos = 0;
    for digit in digits.bytes().rev() {
        nanos = (nanos + i64::from(digit - b'0') * unit) / 10;
    }
    nanos
}

fn duration(text: &str) -> Option<TimeDelta> {
    let mut rest = text.strip_prefix(['-', '+']).unwrap_or(text);
    let mut total = 0i64;
    if rest.is_empty() {
        return None;
    }
    while !rest.is_empty() {
        let split = rest.find(|c: char| !c.is_ascii_digit() && c != '.')?;
        let (number, suffix) = rest.split_at(split);
        let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
        if (whole.is_empty() && fraction.is_empty())
            || !fraction.bytes().all(|c| c.is_ascii_digit())
        {
            return None;
        }
        let (unit, next) = [
            ("ns", 1),
            ("us", 1_000),
            ("µs", 1_000),
            ("μs", 1_000),
            ("ms", 1_000_000),
            ("s", 1_000_000_000),
            ("m", 60_000_000_000),
            ("h", 3_600_000_000_000),
        ]
        .into_iter()
        .find_map(|(name, unit)| Some((unit, suffix.strip_prefix(name)?)))?;
        let count = if whole.is_empty() {
            0
        } else {
            whole.parse::<i64>().ok()?
        };
        total = total
            .checked_add(count.checked_mul(unit)?)?
            .checked_add(fractional_nanos(fraction, unit))?;
        rest = next;
    }
    Some(TimeDelta::nanoseconds(if text.starts_with('-') {
        -total
    } else {
        total
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_time_accepts_docker_bounds() {
        assert_eq!(
            parse("123.25").unwrap(),
            parse("1970-01-01T00:02:03.250Z").unwrap()
        );
        assert_eq!(
            duration("1h20m1.5s"),
            Some(TimeDelta::milliseconds(4_801_500))
        );
        assert_eq!(duration("250ms"), Some(TimeDelta::milliseconds(250)));
        assert_eq!(duration("-.5s"), Some(TimeDelta::milliseconds(-500)));
        for invalid in ["", "1d", "1h2", "1.2.3s", "9999999999999999h"] {
            assert!(parse(invalid).is_err(), "{invalid}");
        }
    }
}
