use jiff::{civil::DateTime, tz::TimeZone};

use crate::model::Ulid;
use crate::schedule::{
    ALL_WEEKDAYS, CronSchedule, MisfirePolicy, ScheduleRunRecord, ScheduleTarget, ScheduleTrigger,
    ScheduledTask, cli_run_command, crontab_entry, launchd_plist, next_run_after,
    windows_schtasks_command,
};

fn utc() -> TimeZone {
    TimeZone::UTC
}

fn ts_ms(year: i16, month: i8, day: i8, hour: i8, minute: i8) -> i64 {
    DateTime::new(year, month, day, hour, minute, 0, 0)
        .unwrap()
        .to_zoned_datetime(utc())
        .unwrap()
        .timestamp()
        .as_millisecond()
}

fn base_task(trigger: ScheduleTrigger, created_at_ms: i64) -> ScheduledTask {
    ScheduledTask {
        id: Ulid::generate(),
        name: "Daily Health".to_string(),
        enabled: true,
        target: ScheduleTarget::Request {
            saved_id: Ulid::generate(),
        },
        environment_id: None,
        trigger,
        misfire: MisfirePolicy::Skip,
        max_runs: None,
        run_count: 0,
        persist_var_changes: false,
        notify_on_failure: true,
        created_at_ms,
        last_run_at_ms: None,
        recent_runs: Vec::new(),
    }
}

#[test]
fn once_trigger_respects_future_past_and_misfire() {
    let now = ts_ms(2026, 6, 1, 10, 0);
    let future = ts_ms(2026, 6, 1, 12, 0);
    let past = ts_ms(2026, 6, 1, 9, 0);

    let t = base_task(ScheduleTrigger::Once { at_ms: future }, now);
    assert_eq!(next_run_after(&t, now, &utc()), Some(future));

    let mut missed_skip = base_task(ScheduleTrigger::Once { at_ms: past }, past - 60_000);
    missed_skip.misfire = MisfirePolicy::Skip;
    assert_eq!(next_run_after(&missed_skip, now, &utc()), None);

    let mut missed_run = base_task(ScheduleTrigger::Once { at_ms: past }, past - 60_000);
    missed_run.misfire = MisfirePolicy::RunOnce;
    assert_eq!(next_run_after(&missed_run, now, &utc()), Some(now));

    missed_run.record_run(ScheduleRunRecord {
        id: Ulid::generate(),
        started_at_ms: now,
        finished_at_ms: now + 50,
        duration_ms: 50,
        succeeded: true,
        status: Some(200),
        passed: 1,
        failed: 0,
        error: None,
        history_id: None,
    });
    assert!(!missed_run.enabled);
    assert_eq!(missed_run.run_count, 1);
    assert_eq!(next_run_after(&missed_run, now + 1000, &utc()), None);
}

#[test]
fn interval_trigger_clamps_and_handles_misfire() {
    let created = ts_ms(2026, 6, 1, 10, 0);
    let t = base_task(ScheduleTrigger::Interval { every_secs: 1 }, created);
    // Clamped to 10s minimum.
    assert_eq!(next_run_after(&t, created, &utc()), Some(created + 10_000));

    let overdue_now = created + 150_000;
    let mut skip_task = base_task(ScheduleTrigger::Interval { every_secs: 60 }, created);
    skip_task.misfire = MisfirePolicy::Skip;
    assert_eq!(
        next_run_after(&skip_task, overdue_now, &utc()),
        Some(created + 180_000)
    );

    let mut run_once_task = base_task(ScheduleTrigger::Interval { every_secs: 60 }, created);
    run_once_task.misfire = MisfirePolicy::RunOnce;
    assert_eq!(
        next_run_after(&run_once_task, overdue_now, &utc()),
        Some(overdue_now)
    );
}

#[test]
fn daily_trigger_rolls_over_and_filters_weekdays() {
    // 2026-06-01 is Monday.
    let now_morning = ts_ms(2026, 6, 1, 8, 30);
    let t = base_task(
        ScheduleTrigger::Daily {
            hour: 9,
            minute: 0,
            weekdays: ALL_WEEKDAYS,
        },
        now_morning,
    );
    assert_eq!(
        next_run_after(&t, now_morning, &utc()),
        Some(ts_ms(2026, 6, 1, 9, 0))
    );

    let now_afternoon = ts_ms(2026, 6, 1, 10, 0);
    assert_eq!(
        next_run_after(&t, now_afternoon, &utc()),
        Some(ts_ms(2026, 6, 2, 9, 0))
    );

    // Only Wednesday (bit 2).
    let wed_only = base_task(
        ScheduleTrigger::Daily {
            hour: 9,
            minute: 0,
            weekdays: 1 << 2,
        },
        now_afternoon,
    );
    assert_eq!(
        next_run_after(&wed_only, now_afternoon, &utc()),
        Some(ts_ms(2026, 6, 3, 9, 0))
    );

    // Missed today's slot with RunOnce fires immediately.
    let mut missed = base_task(
        ScheduleTrigger::Daily {
            hour: 9,
            minute: 0,
            weekdays: ALL_WEEKDAYS,
        },
        ts_ms(2026, 6, 1, 7, 0),
    );
    missed.misfire = MisfirePolicy::RunOnce;
    assert_eq!(
        next_run_after(&missed, now_afternoon, &utc()),
        Some(now_afternoon)
    );
}

#[test]
fn cron_parser_handles_steps_lists_sunday_and_leap_year() {
    let every_5 = CronSchedule::parse("*/5 * * * *").unwrap();
    let now = ts_ms(2026, 6, 1, 10, 2);
    assert_eq!(
        every_5.next_n(now, &utc(), 3),
        vec![
            ts_ms(2026, 6, 1, 10, 5),
            ts_ms(2026, 6, 1, 10, 10),
            ts_ms(2026, 6, 1, 10, 15),
        ]
    );

    // Both 0 and 7 mean Sunday (2026-06-07 is Sunday).
    let sun0 = CronSchedule::parse("30 8 * * 0").unwrap();
    let sun7 = CronSchedule::parse("30 8 * * 7").unwrap();
    assert_eq!(
        sun0.next_after(ts_ms(2026, 6, 1, 10, 0), &utc()),
        Some(ts_ms(2026, 6, 7, 8, 30))
    );
    assert_eq!(
        sun7.next_after(ts_ms(2026, 6, 1, 10, 0), &utc()),
        Some(ts_ms(2026, 6, 7, 8, 30))
    );

    // Leap day Feb 29.
    let leap = CronSchedule::parse("0 0 29 2 *").unwrap();
    assert_eq!(
        leap.next_after(ts_ms(2026, 3, 1, 0, 0), &utc()),
        Some(ts_ms(2028, 2, 29, 0, 0))
    );

    // Invalid expressions.
    assert!(CronSchedule::parse("* * *").is_err());
    assert!(CronSchedule::parse("*/0 * * * *").is_err());
    assert!(CronSchedule::parse("60 * * * *").is_err());
    assert!(CronSchedule::parse("10-5 * * * *").is_err());
}

#[test]
fn export_builders_format_commands_safely() {
    let mut task = base_task(
        ScheduleTrigger::Daily {
            hour: 9,
            minute: 30,
            weekdays: (1 << 0) | (1 << 4), // Mon & Fri
        },
        0,
    );
    let saved_id = match task.target {
        ScheduleTarget::Request { saved_id } => saved_id,
        _ => unreachable!(),
    };
    let cmd = cli_run_command(&task, &saved_id.to_string(), Some("prod"), None, None);
    assert!(cmd.contains("getcat-cli run --request"));
    assert!(cmd.contains("--env prod"));

    let cron = crontab_entry(&task, &saved_id.to_string(), Some("prod"), None, None).unwrap();
    assert!(cron.starts_with("30 9 * * 1,5 "));

    let plist = launchd_plist(&task, &saved_id.to_string(), Some("prod"), None, None);
    assert!(plist.contains("<key>StartCalendarInterval</key>"));
    assert!(plist.contains("<integer>30</integer>"));

    let sch = windows_schtasks_command(&task, &saved_id.to_string(), Some("prod"), None, None);
    assert!(sch.contains("schtasks /Create"));
    assert!(sch.contains("/ST 09:30"));

    task.trigger = ScheduleTrigger::Once { at_ms: 1234 };
    assert!(crontab_entry(&task, &saved_id.to_string(), None, None, None).is_none());
}
