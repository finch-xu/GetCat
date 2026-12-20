//! Domain model for scheduled HTTP requests and folder runs (`schedules.json`).

use serde::{Deserialize, Serialize};

use crate::model::Ulid;

/// Minimum repeat interval (seconds) to avoid accidental tight-loop flooding.
pub const MIN_INTERVAL_SECS: u64 = 10;
/// Maximum repeat interval (30 days in seconds).
pub const MAX_INTERVAL_SECS: u64 = 30 * 86_400;
/// Number of recent execution summaries retained per task.
pub const MAX_RECENT_RUNS: usize = 50;
/// Weekday bitmask representing Monday through Sunday (bit 0 = Mon .. bit 6 = Sun).
pub const ALL_WEEKDAYS: u8 = 0x7F;

fn default_true() -> bool {
    true
}

fn default_all_weekdays() -> u8 {
    ALL_WEEKDAYS
}

/// Target executed when a scheduled task fires.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleTarget {
    Request { saved_id: Ulid },
    Folder { folder_id: Ulid },
}

/// Recurrence or one-shot trigger definition for a scheduled task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleTrigger {
    /// Fire once at a Unix millisecond timestamp; auto-disables afterwards.
    Once { at_ms: i64 },
    /// Repeat every `every_secs` seconds (clamped to `MIN_INTERVAL_SECS..=MAX_INTERVAL_SECS`).
    Interval { every_secs: u64 },
    /// Fire at local wall-clock `hour:minute` on weekdays selected by bitmask (bit 0 = Mon .. bit 6 = Sun).
    Daily {
        hour: u8,
        minute: u8,
        #[serde(default = "default_all_weekdays")]
        weekdays: u8,
    },
    /// Standard 5-field cron expression (`min hour dom month dow`) evaluated in local timezone.
    Cron { expr: String },
}

/// Behavior when one or more scheduled ticks were missed (e.g. while sleeping or closed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MisfirePolicy {
    #[default]
    Skip,
    RunOnce,
}

/// Compact summary of one scheduled execution; full payloads live in `History`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleRunRecord {
    #[serde(default = "Ulid::generate")]
    pub id: Ulid,
    #[serde(default)]
    pub started_at_ms: i64,
    #[serde(default)]
    pub finished_at_ms: i64,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub succeeded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(default)]
    pub passed: usize,
    #[serde(default)]
    pub failed: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_id: Option<Ulid>,
}

/// Persisted scheduled task definition and recent run history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledTask {
    #[serde(default = "Ulid::generate")]
    pub id: Ulid,
    #[serde(default)]
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub target: ScheduleTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment_id: Option<Ulid>,
    pub trigger: ScheduleTrigger,
    #[serde(default)]
    pub misfire: MisfirePolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<u32>,
    #[serde(default)]
    pub run_count: u32,
    #[serde(default)]
    pub persist_var_changes: bool,
    #[serde(default = "default_true")]
    pub notify_on_failure: bool,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_runs: Vec<ScheduleRunRecord>,
}

impl ScheduledTask {
    /// Records a completed execution (newest first), updates counters, and auto-disables when
    /// a one-shot trigger fires or `max_runs` is reached.
    pub fn record_run(&mut self, record: ScheduleRunRecord) {
        self.last_run_at_ms = Some(record.finished_at_ms);
        self.run_count = self.run_count.saturating_add(1);
        self.recent_runs.insert(0, record);
        if self.recent_runs.len() > MAX_RECENT_RUNS {
            self.recent_runs.truncate(MAX_RECENT_RUNS);
        }
        let exhausted = self.max_runs.is_some_and(|max| self.run_count >= max);
        if matches!(self.trigger, ScheduleTrigger::Once { .. }) || exhausted {
            self.enabled = false;
        }
    }

    /// Returns the most recent execution record, if any.
    pub fn last_run(&self) -> Option<&ScheduleRunRecord> {
        self.recent_runs.first()
    }
}

/// Top-level wrapper persisted to `schedules.json`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ScheduleFile {
    #[serde(default)]
    pub tasks: Vec<ScheduledTask>,
}
