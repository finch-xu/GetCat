//! Export builders generating OS scheduler commands (`crontab`, `launchd`, `schtasks`)
//! backed by `getcat-cli` so scheduled tasks can run even when the desktop app is closed.

use std::path::Path;

use crate::schedule::model::{ALL_WEEKDAYS, ScheduleTarget, ScheduleTrigger, ScheduledTask};

/// Quotes a string safely for POSIX shells using single quotes.
pub fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'/' | b'.' | b':' | b'=')
        })
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

/// Builds a `getcat-cli run` command line for `task`.
pub fn cli_run_command(
    task: &ScheduledTask,
    target_arg: &str,
    env_name: Option<&str>,
    data_dir: Option<&Path>,
    workspace: Option<&str>,
) -> String {
    let mut parts = vec!["getcat-cli".to_string(), "run".to_string()];
    match task.target {
        ScheduleTarget::Folder { .. } => parts.push(shell_quote(target_arg)),
        ScheduleTarget::Request { saved_id } => {
            parts.push("--request".to_string());
            let arg = if target_arg.is_empty() {
                saved_id.to_string()
            } else {
                target_arg.to_string()
            };
            parts.push(shell_quote(&arg));
        }
    }
    if let Some(env) = env_name.filter(|s| !s.trim().is_empty()) {
        parts.push("--env".to_string());
        parts.push(shell_quote(env));
    }
    if let Some(dir) = data_dir {
        parts.push("--data-dir".to_string());
        parts.push(shell_quote(&dir.to_string_lossy()));
    }
    if let Some(ws) = workspace.filter(|s| !s.trim().is_empty()) {
        parts.push("--workspace".to_string());
        parts.push(shell_quote(ws));
    }
    parts.join(" ")
}

/// Formats a POSIX `crontab` line for repeating tasks (`None` for one-shot or sub-minute intervals).
pub fn crontab_entry(
    task: &ScheduledTask,
    target_arg: &str,
    env_name: Option<&str>,
    data_dir: Option<&Path>,
    workspace: Option<&str>,
) -> Option<String> {
    let expr = match &task.trigger {
        ScheduleTrigger::Once { .. } => return None,
        ScheduleTrigger::Cron { expr } => expr.trim().to_string(),
        ScheduleTrigger::Daily {
            hour,
            minute,
            weekdays,
        } => {
            let mask = if *weekdays == 0 {
                ALL_WEEKDAYS
            } else {
                *weekdays
            };
            let dow = if (mask & ALL_WEEKDAYS) == ALL_WEEKDAYS {
                "*".to_string()
            } else {
                // Convert Monday=0..Sunday=6 bitmask into cron DOW (1..6, 0 for Sunday).
                let mut vals = Vec::new();
                for mon0 in 0..7u8 {
                    if (mask & (1u8 << mon0)) != 0 {
                        let cron_d = (mon0 + 1) % 7;
                        vals.push(cron_d);
                    }
                }
                vals.sort_unstable();
                vals.into_iter()
                    .map(|d| d.to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            };
            format!("{} {} * * {}", minute.min(&59), hour.min(&23), dow)
        }
        ScheduleTrigger::Interval { every_secs } => {
            let secs = *every_secs;
            if secs >= 3600 && secs.is_multiple_of(3600) {
                let hours = secs / 3600;
                format!("0 */{hours} * * *")
            } else if secs >= 60 && secs.is_multiple_of(60) {
                let mins = secs / 60;
                if mins <= 59 {
                    format!("*/{mins} * * * *")
                } else {
                    return None;
                }
            } else {
                return None;
            }
        }
    };
    let cmd = cli_run_command(task, target_arg, env_name, data_dir, workspace);
    Some(format!("{expr} {cmd}"))
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Generates a macOS `launchd` LaunchAgent XML plist for `task`.
pub fn launchd_plist(
    task: &ScheduledTask,
    target_arg: &str,
    env_name: Option<&str>,
    data_dir: Option<&Path>,
    workspace: Option<&str>,
) -> String {
    let label = format!("app.getcat.schedule.{}", task.id);
    let mut args = vec!["/usr/local/bin/getcat-cli".to_string(), "run".to_string()];
    match task.target {
        ScheduleTarget::Folder { .. } => args.push(target_arg.to_string()),
        ScheduleTarget::Request { saved_id } => {
            args.push("--request".to_string());
            args.push(if target_arg.is_empty() {
                saved_id.to_string()
            } else {
                target_arg.to_string()
            });
        }
    }
    if let Some(env) = env_name.filter(|s| !s.trim().is_empty()) {
        args.push("--env".to_string());
        args.push(env.to_string());
    }
    if let Some(dir) = data_dir {
        args.push("--data-dir".to_string());
        args.push(dir.to_string_lossy().into_owned());
    }
    if let Some(ws) = workspace.filter(|s| !s.trim().is_empty()) {
        args.push("--workspace".to_string());
        args.push(ws.to_string());
    }
    let args_xml = args
        .iter()
        .map(|a| format!("        <string>{}</string>", xml_escape(a)))
        .collect::<Vec<_>>()
        .join("\n");

    let trigger_xml = match &task.trigger {
        ScheduleTrigger::Interval { every_secs } => {
            format!("    <key>StartInterval</key>\n    <integer>{every_secs}</integer>")
        }
        ScheduleTrigger::Daily {
            hour,
            minute,
            weekdays,
        } => {
            let mask = if *weekdays == 0 {
                ALL_WEEKDAYS
            } else {
                *weekdays
            };
            if (mask & ALL_WEEKDAYS) == ALL_WEEKDAYS {
                format!(
                    "    <key>StartCalendarInterval</key>\n    <dict>\n        <key>Hour</key>\n        <integer>{hour}</integer>\n        <key>Minute</key>\n        <integer>{minute}</integer>\n    </dict>"
                )
            } else {
                let dicts = (0..7u8)
                    .filter(|mon0| (mask & (1u8 << mon0)) != 0)
                    .map(|mon0| {
                        let wd = (mon0 + 1) % 7;
                        format!(
                            "        <dict>\n            <key>Weekday</key>\n            <integer>{wd}</integer>\n            <key>Hour</key>\n            <integer>{hour}</integer>\n            <key>Minute</key>\n            <integer>{minute}</integer>\n        </dict>"
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                format!("    <key>StartCalendarInterval</key>\n    <array>\n{dicts}\n    </array>")
            }
        }
        _ => "    <key>RunAtLoad</key>\n    <false/>".to_string(),
    };

    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{label}</string>
    <key>ProgramArguments</key>
    <array>
{args_xml}
    </array>
{trigger_xml}
</dict>
</plist>
"#,
        label = xml_escape(&label),
    )
}

/// Generates a Windows `schtasks /Create` command line.
pub fn windows_schtasks_command(
    task: &ScheduledTask,
    target_arg: &str,
    env_name: Option<&str>,
    data_dir: Option<&Path>,
    workspace: Option<&str>,
) -> String {
    let name = format!("GetCat-{}", task.name.replace('"', "").trim());
    let cmd = cli_run_command(task, target_arg, env_name, data_dir, workspace);
    let tr = cmd.replace('"', "\\\"");
    let schedule_flags = match &task.trigger {
        ScheduleTrigger::Interval { every_secs } => {
            let mins = (*every_secs / 60).max(1);
            format!("/SC MINUTE /MO {mins}")
        }
        ScheduleTrigger::Daily { hour, minute, .. } => {
            format!("/SC DAILY /ST {hour:02}:{minute:02}")
        }
        ScheduleTrigger::Once { .. } => "/SC ONCE /ST 00:00".to_string(),
        ScheduleTrigger::Cron { .. } => "/SC DAILY /ST 09:00".to_string(),
    };
    format!("schtasks /Create /TN \"{name}\" {schedule_flags} /TR \"{tr}\" /F")
}
