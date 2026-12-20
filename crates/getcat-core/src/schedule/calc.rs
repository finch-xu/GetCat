//! Next-run calculation for all schedule trigger kinds using local wall-clock time via `jiff`.

use jiff::{Timestamp, civil::DateTime, tz::TimeZone};

use crate::schedule::cron::CronSchedule;
use crate::schedule::model::{
    ALL_WEEKDAYS, MAX_INTERVAL_SECS, MIN_INTERVAL_SECS, MisfirePolicy, ScheduleTrigger,
    ScheduledTask,
};

/// Computes the next Unix millisecond firing time for `task` relative to `now_ms` in `tz`.
///
/// Returns `None` when the task is disabled, has reached `max_runs`, has an invalid cron
/// expression, or is a past one-shot task with `MisfirePolicy::Skip`.
pub fn next_run_after(task: &ScheduledTask, now_ms: i64, tz: &TimeZone) -> Option<i64> {
    if !task.enabled {
        return None;
    }
    if task.max_runs.is_some_and(|max| task.run_count >= max) {
        return None;
    }

    match &task.trigger {
        ScheduleTrigger::Once { at_ms } => {
            if task.last_run_at_ms.is_some() {
                return None;
            }
            if *at_ms > now_ms {
                Some(*at_ms)
            } else if task.misfire == MisfirePolicy::RunOnce {
                Some(now_ms)
            } else {
                None
            }
        }
        ScheduleTrigger::Interval { every_secs } => {
            let step_ms = (*every_secs).clamp(MIN_INTERVAL_SECS, MAX_INTERVAL_SECS) as i64 * 1000;
            let base = task.last_run_at_ms.unwrap_or(task.created_at_ms);
            let candidate = base.saturating_add(step_ms);
            if candidate > now_ms {
                return Some(candidate);
            }
            if task.misfire == MisfirePolicy::RunOnce {
                Some(now_ms)
            } else {
                let behind = now_ms - base;
                let ticks = behind.div_euclid(step_ms) + 1;
                Some(base.saturating_add(ticks.saturating_mul(step_ms)))
            }
        }
        ScheduleTrigger::Daily {
            hour,
            minute,
            weekdays,
        } => {
            let hour = (*hour).min(23) as i8;
            let minute = (*minute).min(59) as i8;
            let mask = if *weekdays == 0 {
                ALL_WEEKDAYS
            } else {
                *weekdays
            };
            let now_ts = Timestamp::from_millisecond(now_ms).ok()?;
            let now_date = now_ts.to_zoned_datetime(tz.clone()).date();
            let last_ref = task.last_run_at_ms.unwrap_or(task.created_at_ms);

            // Check if today's slot was missed since the last run (or creation) when RunOnce is set.
            if task.misfire == MisfirePolicy::RunOnce {
                let today_bit = 1u8 << (now_date.weekday().to_monday_zero_offset() as u8);
                if (mask & today_bit) != 0
                    && let Ok(dt) = DateTime::new(
                        now_date.year(),
                        now_date.month(),
                        now_date.day(),
                        hour,
                        minute,
                        0,
                        0,
                    )
                    && let Ok(zdt) = dt.to_zoned_datetime(tz.clone())
                {
                    let slot_ms = zdt.timestamp().as_millisecond();
                    if slot_ms <= now_ms && slot_ms > last_ref {
                        return Some(now_ms);
                    }
                }
            }

            let mut date = now_date;
            for _ in 0..8 {
                let bit = 1u8 << (date.weekday().to_monday_zero_offset() as u8);
                if (mask & bit) != 0
                    && let Ok(dt) =
                        DateTime::new(date.year(), date.month(), date.day(), hour, minute, 0, 0)
                    && let Ok(zdt) = dt.to_zoned_datetime(tz.clone())
                {
                    let ms = zdt.timestamp().as_millisecond();
                    if ms > now_ms {
                        return Some(ms);
                    }
                }
                date = date.tomorrow().ok()?;
            }
            None
        }
        ScheduleTrigger::Cron { expr } => {
            let schedule = CronSchedule::parse(expr).ok()?;
            schedule.next_after(now_ms, tz)
        }
    }
}
