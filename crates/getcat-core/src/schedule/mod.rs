//! Headless scheduled-task model, cron parser, next-run calculator, and OS scheduler export.

pub mod calc;
pub mod cron;
pub mod export;
pub mod model;

#[cfg(test)]
mod tests;

pub use calc::next_run_after;
pub use cron::{CronError, CronSchedule};
pub use export::{
    cli_run_command, crontab_entry, launchd_plist, shell_quote, windows_schtasks_command,
};
pub use model::{
    ALL_WEEKDAYS, MAX_INTERVAL_SECS, MAX_RECENT_RUNS, MIN_INTERVAL_SECS, MisfirePolicy,
    ScheduleFile, ScheduleRunRecord, ScheduleTarget, ScheduleTrigger, ScheduledTask,
};
