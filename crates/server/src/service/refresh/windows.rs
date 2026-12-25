//! Task Scheduler keeps the definitions itself, so they are read and replaced
//! through PowerShell. Replacing keeps the task's enabled state and every
//! setting Cortana does not write, and leaves a running instance alone.

use super::*;

/// What `windows_task_definition.ps1` reports.
#[derive(Debug, serde::Deserialize)]
pub(super) struct Task {
    pub(super) installed: bool,
    #[serde(default)]
    pub(super) running: bool,
    /// Whether the task runs as the current user.
    #[serde(default)]
    pub(super) own: bool,
    #[serde(default)]
    pub(super) executable: String,
    #[serde(default)]
    pub(super) arguments: String,
    /// `logon`, `minutes` or `days`; empty for any other set of triggers.
    #[serde(default)]
    pub(super) schedule: String,
    #[serde(default)]
    pub(super) interval: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Plan {
    /// Not installed, or as this version writes it.
    Nothing,
    Skip,
    Postpone,
    Replace {
        executable: String,
        arguments: String,
        /// `None` keeps the trigger and with it the next run.
        schedule: Option<WindowsSchedule>,
        /// It runs now, so only a restart brings the new definition into use.
        restart: bool,
    },
}

pub(super) fn plan(
    label: &str,
    name: &str,
    task: &Task,
    syncing: bool,
    target: &Target,
) -> Result<Plan> {
    if !task.installed {
        return Ok(Plan::Nothing);
    }
    let (installed, seconds) = match task.schedule.as_str() {
        "logon" if !is_scheduled(name) => (WindowsSchedule::Logon, None),
        "minutes" if is_scheduled(name) => (
            WindowsSchedule::Minutes(task.interval),
            task.interval.checked_mul(60),
        ),
        "days" if is_scheduled(name) => (
            WindowsSchedule::Days(task.interval),
            task.interval.checked_mul(24 * 60 * 60),
        ),
        _ => return Ok(Plan::Skip),
    };
    let Some(command) = split_command_line(&task.arguments).filter(|_| task.own) else {
        return Ok(Plan::Skip);
    };
    let written = [vec![task.executable.clone()], command].concat();
    let Some(job) = current_job(label, &written, seconds, target) else {
        return Ok(Plan::Skip);
    };
    let (executable, arguments) = job
        .arguments
        .split_first()
        .context("Cortana service command is empty")?;
    let arguments = windows_command_line(arguments);
    let schedule = windows_schedule(job.schedule)?;
    if *executable == task.executable && arguments == task.arguments && schedule == installed {
        return Ok(Plan::Nothing);
    }
    // A running sync embeds through the embedding service.
    if (task.running && is_scheduled(name)) || (syncing && name == "embedding") {
        return Ok(Plan::Postpone);
    }
    Ok(Plan::Replace {
        executable: executable.clone(),
        arguments,
        schedule: (schedule != installed).then_some(schedule),
        restart: task.running,
    })
}

/// The arguments of a line `windows_command_line` wrote; `None` for any other text.
fn split_command_line(line: &str) -> Option<Vec<String>> {
    let mut values = Vec::new();
    let mut characters = line.chars().peekable();
    loop {
        if characters.next()? != '"' {
            return None;
        }
        let mut value = String::new();
        loop {
            let mut backslashes = 0;
            while characters.next_if_eq(&'\\').is_some() {
                backslashes += 1;
            }
            let next = characters.next()?;
            if next != '"' {
                value.extend(std::iter::repeat_n('\\', backslashes));
                value.push(next);
                continue;
            }
            value.extend(std::iter::repeat_n('\\', backslashes / 2));
            if backslashes % 2 == 0 {
                break;
            }
            value.push('"');
        }
        values.push(value);
        match characters.next() {
            None => break,
            Some(' ') => {}
            Some(_) => return None,
        }
    }
    (windows_command_line(&values) == line).then_some(values)
}

#[cfg(target_os = "windows")]
pub(super) fn refresh(target: &Target) -> Result<RefreshReport> {
    let tasks = in_parallel(managed_services(), |(name, label)| {
        read(label).map(|task| (name, label, task))
    })
    .into_iter()
    .collect::<Result<Vec<_>>>()?;
    let syncing = tasks
        .iter()
        .any(|(name, _, task)| *name == "sync" && task.running);
    let mut report = RefreshReport::default();
    let mut failures = Vec::new();
    for (name, label, task) in &tasks {
        let replaced = plan(label, name, task, syncing, target).and_then(|plan| match plan {
            Plan::Nothing => Ok(()),
            Plan::Skip => {
                report.skipped.push(name);
                Ok(())
            }
            Plan::Postpone => {
                report.postponed.push(name);
                Ok(())
            }
            Plan::Replace {
                executable,
                arguments,
                schedule,
                restart,
            } => {
                replace(label, &executable, &arguments, schedule)?;
                report.refreshed.push(name);
                if restart {
                    windows_action(name, "restart")?;
                }
                Ok(())
            }
        });
        if let Err(error) = replaced {
            failures.push(format!("{name}: {error:#}"));
        }
    }
    anyhow::ensure!(
        failures.is_empty(),
        "refresh service definitions: {}",
        failures.join("; ")
    );
    Ok(report)
}

#[cfg(target_os = "windows")]
fn read(label: &str) -> Result<Task> {
    let task = windows_task_name(label)?;
    let output = powershell(include_str!("../windows_task_definition.ps1"), task)
        .output()
        .with_context(|| format!("read Windows Task Scheduler task {task}"))?;
    anyhow::ensure!(
        output.status.success(),
        "read Windows Task Scheduler task {task} failed: {}",
        bounded_command_error(&output.stderr)
    );
    serde_json::from_slice(&output.stdout)
        .with_context(|| format!("read Windows Task Scheduler task {task}"))
}

#[cfg(target_os = "windows")]
fn replace(
    label: &str,
    executable: &str,
    arguments: &str,
    schedule: Option<WindowsSchedule>,
) -> Result<()> {
    let task = windows_task_name(label)?;
    let (schedule, interval) = match schedule {
        None => ("keep", 0),
        Some(schedule) => windows_schedule_fields(schedule),
    };
    let output = powershell(include_str!("../windows_task_update.ps1"), task)
        .env("CORTANA_TASK_EXECUTABLE", executable)
        .env("CORTANA_TASK_ARGUMENTS", arguments)
        .env("CORTANA_TASK_SCHEDULE", schedule)
        .env("CORTANA_TASK_INTERVAL", interval.to_string())
        .output()
        .with_context(|| format!("update Windows Task Scheduler task {task}"))?;
    anyhow::ensure!(
        output.status.success(),
        "update Windows Task Scheduler task {task} failed: {}",
        bounded_command_error(&output.stderr)
    );
    Ok(())
}

#[cfg(target_os = "windows")]
fn powershell(script: &str, task: &str) -> Command {
    let mut command = Command::new("powershell.exe");
    command
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("CORTANA_TASK_NAME", task.trim_start_matches('\\'));
    command
}
