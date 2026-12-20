//! Zero-dependency 5-field cron expression parser (`min hour dom month dow`) with local-tz evaluation.

use jiff::{Timestamp, civil::DateTime, tz::TimeZone};
use thiserror::Error;

/// Errors produced when parsing a 5-field cron expression.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CronError {
    #[error("cron expression must have 5 space-separated fields, got {0}")]
    FieldCount(usize),
    #[error("invalid {field} field: '{value}'")]
    InvalidField { field: &'static str, value: String },
    #[error("step value must be positive in {field} field: '{value}'")]
    ZeroStep { field: &'static str, value: String },
    #[error("value {number} out of range {min}..={max} in {field} field")]
    OutOfRange {
        field: &'static str,
        number: u8,
        min: u8,
        max: u8,
    },
    #[error("range start {start} exceeds end {end} in {field} field")]
    InvertedRange {
        field: &'static str,
        start: u8,
        end: u8,
    },
}

/// Parsed 5-field cron schedule using compact bitsets for each field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronSchedule {
    minutes: u64,
    hours: u32,
    dom: u32,
    dom_wildcard: bool,
    months: u16,
    /// Bit 0 = Sunday .. Bit 6 = Saturday (normalized so both 0 and 7 set bit 0).
    dow: u8,
    dow_wildcard: bool,
}

impl CronSchedule {
    /// Parses a standard 5-field cron expression (`minute hour day-of-month month day-of-week`).
    pub fn parse(expr: &str) -> Result<Self, CronError> {
        let fields: Vec<&str> = expr.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(CronError::FieldCount(fields.len()));
        }
        let (minutes, _) = parse_field(fields[0], "minute", 0, 59)?;
        let (hours, _) = parse_field(fields[1], "hour", 0, 23)?;
        let (dom, dom_wildcard) = parse_field(fields[2], "day-of-month", 1, 31)?;
        let (months, _) = parse_field(fields[3], "month", 1, 12)?;
        let (raw_dow, dow_wildcard) = parse_field(fields[4], "day-of-week", 0, 7)?;
        // Normalize Sunday (7) into bit 0 alongside 0.
        let mut dow = (raw_dow & 0x7F) as u8;
        if (raw_dow & (1u64 << 7)) != 0 {
            dow |= 1;
        }
        Ok(Self {
            minutes,
            hours: hours as u32,
            dom: dom as u32,
            dom_wildcard,
            months: months as u16,
            dow,
            dow_wildcard,
        })
    }

    fn matches_month(&self, month: i8) -> bool {
        (self.months & (1u16 << month as u8)) != 0
    }

    fn matches_day(&self, day: i8, dow_sun0: u8) -> bool {
        let dom_match = (self.dom & (1u32 << day as u8)) != 0;
        let dow_match = (self.dow & (1u8 << dow_sun0)) != 0;
        // POSIX cron: when both DOM and DOW are restricted, match if either matches.
        match (self.dom_wildcard, self.dow_wildcard) {
            (true, true) => true,
            (false, true) => dom_match,
            (true, false) => dow_match,
            (false, false) => dom_match || dow_match,
        }
    }

    fn matches_hour(&self, hour: i8) -> bool {
        (self.hours & (1u32 << hour as u8)) != 0
    }

    fn matches_minute(&self, minute: i8) -> bool {
        (self.minutes & (1u64 << minute as u8)) != 0
    }

    /// Computes the next Unix millisecond timestamp strictly after `now_ms` in `tz`.
    /// Searches up to 4 years ahead to cover leap-year schedules such as `0 0 29 2 *`.
    pub fn next_after(&self, now_ms: i64, tz: &TimeZone) -> Option<i64> {
        let start_ts = Timestamp::from_millisecond(now_ms).ok()?;
        let start_zdt = start_ts.to_zoned_datetime(tz.clone());
        let start_dt = start_zdt.datetime();

        // Advance to the start of the next whole minute so results are strictly > now_ms.
        let mut year = start_dt.year();
        let mut month = start_dt.month();
        let mut day = start_dt.day();
        let mut hour = start_dt.hour();
        let mut minute = start_dt.minute() + 1;
        if minute >= 60 {
            minute = 0;
            hour += 1;
            if hour >= 24 {
                hour = 0;
                let next_date = start_dt.date().tomorrow().ok()?;
                year = next_date.year();
                month = next_date.month();
                day = next_date.day();
            }
        }

        let max_year = year + 5;
        while year <= max_year {
            if !self.matches_month(month) {
                month += 1;
                day = 1;
                hour = 0;
                minute = 0;
                if month > 12 {
                    month = 1;
                    year += 1;
                }
                continue;
            }

            let days_in_month = jiff::civil::Date::new(year, month, 1).ok()?.days_in_month();
            if day > days_in_month {
                month += 1;
                day = 1;
                hour = 0;
                minute = 0;
                if month > 12 {
                    month = 1;
                    year += 1;
                }
                continue;
            }

            let date = jiff::civil::Date::new(year, month, day).ok()?;
            let dow_sun0 = date.weekday().to_sunday_zero_offset() as u8;
            if !self.matches_day(day, dow_sun0) {
                day += 1;
                hour = 0;
                minute = 0;
                continue;
            }

            if !self.matches_hour(hour) {
                hour += 1;
                minute = 0;
                if hour >= 24 {
                    hour = 0;
                    day += 1;
                }
                continue;
            }

            if !self.matches_minute(minute) {
                minute += 1;
                if minute >= 60 {
                    minute = 0;
                    hour += 1;
                    if hour >= 24 {
                        hour = 0;
                        day += 1;
                    }
                }
                continue;
            }

            let candidate = DateTime::new(year, month, day, hour, minute, 0, 0).ok()?;
            if let Ok(zdt) = candidate.to_zoned_datetime(tz.clone()) {
                let ms = zdt.timestamp().as_millisecond();
                if ms > now_ms {
                    return Some(ms);
                }
            }
            minute += 1;
            if minute >= 60 {
                minute = 0;
                hour += 1;
                if hour >= 24 {
                    hour = 0;
                    day += 1;
                }
            }
        }
        None
    }

    /// Returns up to `count` upcoming firing timestamps strictly after `now_ms`.
    pub fn next_n(&self, now_ms: i64, tz: &TimeZone, count: usize) -> Vec<i64> {
        let mut out = Vec::with_capacity(count);
        let mut cursor = now_ms;
        for _ in 0..count {
            let Some(next) = self.next_after(cursor, tz) else {
                break;
            };
            out.push(next);
            cursor = next;
        }
        out
    }
}

fn parse_field(
    expr: &str,
    field: &'static str,
    min: u8,
    max: u8,
) -> Result<(u64, bool), CronError> {
    let wildcard = expr == "*";
    let mut bits = 0u64;
    for part in expr.split(',') {
        if part.is_empty() {
            return Err(CronError::InvalidField {
                field,
                value: expr.to_string(),
            });
        }
        let (range_part, step) = if let Some((left, right)) = part.split_once('/') {
            let step: u8 = right.parse().map_err(|_| CronError::InvalidField {
                field,
                value: part.to_string(),
            })?;
            if step == 0 {
                return Err(CronError::ZeroStep {
                    field,
                    value: part.to_string(),
                });
            }
            (left, step)
        } else {
            (part, 1)
        };

        let (start, end) = if range_part == "*" {
            (min, max)
        } else if let Some((s, e)) = range_part.split_once('-') {
            let start = parse_num(s, field, min, max)?;
            let end = parse_num(e, field, min, max)?;
            if start > end {
                return Err(CronError::InvertedRange { field, start, end });
            }
            (start, end)
        } else {
            let n = parse_num(range_part, field, min, max)?;
            let end = if part.contains('/') { max } else { n };
            (n, end)
        };

        let mut value = start;
        while value <= end {
            bits |= 1u64 << value;
            match value.checked_add(step) {
                Some(next) => value = next,
                None => break,
            }
        }
    }
    Ok((bits, wildcard))
}

fn parse_num(raw: &str, field: &'static str, min: u8, max: u8) -> Result<u8, CronError> {
    let n: u8 = raw.parse().map_err(|_| CronError::InvalidField {
        field,
        value: raw.to_string(),
    })?;
    if n < min || n > max {
        return Err(CronError::OutOfRange {
            field,
            number: n,
            min,
            max,
        });
    }
    Ok(n)
}
