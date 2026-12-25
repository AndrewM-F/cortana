use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::Serialize;

use crate::config::Config;

mod appimage;
mod refresh;
pub use refresh::{RefreshOptions, RefreshReport, outdated, refresh};

const LABELS: [&str; 5] = [
    "ai.cortana.embedding",
    "ai.cortana.server",
    "ai.cortana.sync",
    "ai.cortana.backup",
    "ai.cortana.vault",
];

#[derive(Debug, Serialize)]
pub struct ServiceReport {
    pub platform: &'static str,
    pub supported: bool,
    pub services: Vec<ServiceStatus>,
}

#[derive(Debug, Serialize)]
pub struct ServiceStatus {
    pub name: &'static str,
    pub label: &'static str,
    pub installed: bool,
    pub loaded: bool,
    pub state: Option<String>,
    pub pid: Option<u32>,
    pub last_exit_status: Option<i32>,
}

pub(crate) type ServiceObservation = (&'static str, Option<ServiceStatus>);

fn regular_service_definition(path: &Path) -> Option<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => Some(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(false),
        _ => None,
    }
}

async fn bounded_status_output(program: &str, arguments: &[&str]) -> Option<String> {
    let bytes = crate::supervisor::bounded_command_output(
        program,
        arguments,
        Duration::from_secs(2),
        64 * 1024,
        None,
    )
    .await?;
    String::from_utf8(bytes).ok()
}

#[cfg(target_os = "linux")]
pub(crate) async fn bounded_runtime_status(local_embedding: bool) -> Vec<ServiceObservation> {
    let directory = systemd_unit_directory().ok();
    bounded_systemd_status(local_embedding, directory.as_deref()).await
}

#[cfg(any(target_os = "linux", test))]
async fn bounded_systemd_status(
    local_embedding: bool,
    directory: Option<&Path>,
) -> Vec<ServiceObservation> {
    let mut names = vec![("server", LABELS[1])];
    if local_embedding {
        names.push(("embedding", LABELS[0]));
    }
    let definitions: Vec<_> = names
        .into_iter()
        .map(|(name, label)| {
            let installed = directory.and_then(|directory| {
                regular_service_definition(&directory.join(systemd_service_unit(name)))
            });
            (name, label, installed)
        })
        .collect();
    let mut arguments = vec![
        "--user",
        "show",
        "--no-pager",
        "--property=Id,LoadState,ActiveState,SubState,MainPID,ExecMainStatus",
    ];
    arguments.extend(
        definitions
            .iter()
            .filter(|(_, _, installed)| *installed == Some(true))
            .map(|(name, _, _)| systemd_service_unit(name)),
    );
    let output = if definitions
        .iter()
        .any(|(_, _, installed)| *installed == Some(true))
    {
        bounded_status_output("systemctl", &arguments).await
    } else {
        None
    };
    let shows = output.as_deref().map(parse_systemd_show_units);
    definitions
        .into_iter()
        .map(|(name, label, installed)| {
            let status = match installed {
                None => None,
                Some(false) => Some(ServiceStatus {
                    name,
                    label,
                    installed: false,
                    loaded: false,
                    state: None,
                    pid: None,
                    last_exit_status: None,
                }),
                Some(true) => shows.as_ref().and_then(|shows| {
                    let body = shows.get(systemd_service_unit(name))?;
                    parse_bounded_systemd_status(name, label, body)
                }),
            };
            (name, status)
        })
        .collect()
}

#[cfg(any(target_os = "linux", test))]
fn parse_bounded_systemd_status(
    name: &'static str,
    label: &'static str,
    body: &str,
) -> Option<ServiceStatus> {
    let mut load_states = body
        .lines()
        .filter_map(|line| line.strip_prefix("LoadState="));
    let loaded = match load_states.next()?.trim() {
        "loaded" => true,
        "error" | "masked" | "not-found" | "bad-setting" => false,
        _ => return None,
    };
    if load_states.next().is_some() {
        return None;
    }
    let (state, pid, last_exit_status) = parse_systemd_status(body);
    Some(ServiceStatus {
        name,
        label,
        installed: true,
        loaded,
        state,
        pid,
        last_exit_status,
    })
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) async fn bounded_runtime_status(local_embedding: bool) -> Vec<ServiceObservation> {
    let (server, embedding) = tokio::join!(bounded_native_service("server", LABELS[1]), async {
        if local_embedding {
            bounded_native_service("embedding", LABELS[0]).await
        } else {
            None
        }
    },);
    let mut observations = vec![("server", server)];
    if local_embedding {
        observations.push(("embedding", embedding));
    }
    observations
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
pub(crate) async fn bounded_runtime_status(local_embedding: bool) -> Vec<ServiceObservation> {
    let mut observations = vec![("server", None)];
    if local_embedding {
        observations.push(("embedding", None));
    }
    observations
}

#[cfg(target_os = "macos")]
async fn bounded_native_service(name: &'static str, label: &'static str) -> Option<ServiceStatus> {
    let path = launch_agents_directory()
        .ok()?
        .join(format!("{label}.plist"));
    let installed = regular_service_definition(&path)?;
    let (loaded, state, pid, last_exit_status) = if installed {
        let target = format!("{}/{label}", launch_domain().ok()?);
        let output = bounded_status_output("launchctl", &["print", &target]).await?;
        let (state, pid, exit) = parse_launchctl_status(&output);
        (true, state, pid, exit)
    } else {
        (false, None, None, None)
    };
    Some(ServiceStatus {
        name,
        label,
        installed,
        loaded,
        state,
        pid,
        last_exit_status,
    })
}

#[cfg(target_os = "windows")]
async fn bounded_native_service(name: &'static str, label: &'static str) -> Option<ServiceStatus> {
    let task = windows_task_name(label).ok()?;
    let script = include_str!("service/windows_task_status.ps1").replace("__CORTANA_TASK__", task);
    let output = bounded_status_output(
        "powershell",
        &[
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &script,
        ],
    )
    .await?;
    parse_bounded_windows_task_status(name, label, &output)
}

#[cfg(any(target_os = "windows", test))]
fn parse_bounded_windows_task_status(
    name: &'static str,
    label: &'static str,
    body: &str,
) -> Option<ServiceStatus> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Observation {
        installed: bool,
        state: Option<u8>,
        last_exit_status: Option<i32>,
    }
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    value.get("state")?;
    value.get("last_exit_status")?;
    let observation: Observation = serde_json::from_value(value).ok()?;
    let state = if observation.installed {
        match observation.state? {
            0 => None,
            1 => Some("disabled".into()),
            2 => Some("queued".into()),
            3 => Some("ready".into()),
            4 => Some("running".into()),
            _ => return None,
        }
    } else {
        if observation.state.is_some() || observation.last_exit_status.is_some() {
            return None;
        }
        None
    };
    Some(ServiceStatus {
        name,
        label,
        installed: observation.installed,
        loaded: observation.installed,
        state,
        pid: None,
        last_exit_status: observation.last_exit_status,
    })
}

pub struct InstallOptions<'a> {
    pub config: &'a Path,
    pub web_dir: Option<&'a Path>,
    pub no_web: bool,
    pub working_directory: &'a Path,
    pub sync_seconds: u64,
    pub backup_seconds: u64,
    pub install_embedding: bool,
    pub install_sync: bool,
    pub install_vault: bool,
    pub vault_output: Option<&'a Path>,
    pub vault_workspaces: &'a [String],
    pub vault_seconds: u64,
}

pub fn install(config: &Config, options: InstallOptions<'_>) -> Result<()> {
    validate_vault_schedule(&options)?;
    #[cfg(target_os = "windows")]
    if cfg!(target_os = "windows") {
        return install_windows(config, options);
    }
    if cfg!(target_os = "macos") {
        return install_launchd(config, options);
    }
    if cfg!(target_os = "linux") {
        return install_systemd(config, options);
    }
    Err(anyhow::anyhow!(unsupported_service_manager()))
}

fn install_launchd(config: &Config, options: InstallOptions<'_>) -> Result<()> {
    require_macos()?;
    anyhow::ensure!(
        options.config.is_file(),
        "configuration file does not exist"
    );
    if !options.no_web {
        let web_dir = options
            .web_dir
            .context("workspace directory is required unless --no-web is used")?;
        anyhow::ensure!(
            web_dir.join("index.html").is_file(),
            "workspace build is missing: {}",
            web_dir.display()
        );
    }
    let executable = std::env::current_exe()?.canonicalize()?;
    let launch_agents = launch_agents_directory()?;
    let logs = config.data_dir.join("logs");
    std::fs::create_dir_all(&launch_agents)?;
    std::fs::create_dir_all(&logs)?;

    let common = vec![
        executable.display().to_string(),
        "--config".into(),
        options.config.display().to_string(),
    ];
    let jobs = configured_jobs(&common, options.web_dir, &JobOptions::from(&options));

    for label in LABELS {
        bootout(label)?;
        let path = launch_agents.join(format!("{label}.plist"));
        if path.exists() {
            std::fs::remove_file(path)?;
        }
    }
    for job in jobs {
        let path = launch_agents.join(format!("{}.plist", job.label));
        let body = plist(&job, options.working_directory, &logs);
        atomic_write(&path, body.as_bytes())?;
        enable(job.label)?;
        bootstrap(&path)?;
        println!("installed {}", job.label);
    }
    Ok(())
}

fn configured_jobs(
    common: &[String],
    web_dir: Option<&Path>,
    options: &JobOptions<'_>,
) -> Vec<Job> {
    let mut jobs = Vec::new();
    if options.install_embedding {
        jobs.push(Job {
            label: "ai.cortana.embedding",
            arguments: [common.to_vec(), vec!["embedding-service".into()]].concat(),
            schedule: Schedule::KeepAlive,
            writable_paths: Vec::new(),
        });
    }
    let server_arguments = if options.no_web {
        [common.to_vec(), vec!["serve".into(), "--no-web".into()]].concat()
    } else {
        let web_dir = web_dir.expect("web directory required for workspace service");
        [
            common.to_vec(),
            vec![
                "serve".into(),
                "--web-dir".into(),
                web_dir.display().to_string(),
            ],
        ]
        .concat()
    };
    jobs.push(Job {
        label: "ai.cortana.server",
        arguments: server_arguments,
        schedule: Schedule::KeepAlive,
        // The server locks and rewrites its own configuration for the owner
        // credential and for principals issued over HTTP.
        writable_paths: options
            .config
            .parent()
            .map(Path::to_path_buf)
            .into_iter()
            .collect(),
    });
    if options.install_sync {
        jobs.push(Job {
            label: "ai.cortana.sync",
            arguments: [
                common.to_vec(),
                vec!["sync".into(), "--require-validation".into()],
            ]
            .concat(),
            schedule: Schedule::Interval(options.sync_seconds),
            writable_paths: Vec::new(),
        });
    }
    jobs.push(Job {
        label: "ai.cortana.backup",
        arguments: [
            common.to_vec(),
            vec!["backup".into(), "--keep".into(), "14".into()],
        ]
        .concat(),
        schedule: Schedule::Interval(options.backup_seconds),
        writable_paths: Vec::new(),
    });
    if let Some(output) = options.vault_output {
        let mut arguments = [
            common.to_vec(),
            vec!["export-vault".into(), output.display().to_string()],
        ]
        .concat();
        for workspace in options.vault_workspaces {
            arguments.extend(["--workspace".into(), workspace.clone()]);
        }
        jobs.push(Job {
            label: "ai.cortana.vault",
            arguments,
            schedule: Schedule::Interval(options.vault_seconds),
            writable_paths: output.parent().map(Path::to_path_buf).into_iter().collect(),
        });
    }
    jobs
}

struct JobOptions<'a> {
    config: &'a Path,
    sync_seconds: u64,
    backup_seconds: u64,
    install_embedding: bool,
    install_sync: bool,
    no_web: bool,
    vault_output: Option<&'a Path>,
    vault_workspaces: &'a [String],
    vault_seconds: u64,
}

impl<'a> From<&'a InstallOptions<'a>> for JobOptions<'a> {
    fn from(options: &'a InstallOptions<'a>) -> Self {
        Self {
            config: options.config,
            sync_seconds: options.sync_seconds,
            backup_seconds: options.backup_seconds,
            install_embedding: options.install_embedding,
            install_sync: options.install_sync,
            no_web: options.no_web,
            vault_output: options.vault_output.filter(|_| options.install_vault),
            vault_workspaces: options.vault_workspaces,
            vault_seconds: options.vault_seconds,
        }
    }
}

fn validate_vault_schedule(options: &InstallOptions<'_>) -> Result<()> {
    anyhow::ensure!(
        options.install_vault == options.vault_output.is_some(),
        "vault scheduling requires explicit enablement and an output directory"
    );
    if !options.install_vault {
        anyhow::ensure!(
            options.vault_workspaces.is_empty(),
            "vault workspaces require explicit vault scheduling approval"
        );
        return Ok(());
    }
    let output = options.vault_output.context("vault output is required")?;
    anyhow::ensure!(
        output.is_absolute(),
        "scheduled vault output must be absolute"
    );
    let parent = output
        .parent()
        .context("scheduled vault output must have a parent")?;
    anyhow::ensure!(
        parent.is_dir(),
        "scheduled vault output parent does not exist"
    );
    anyhow::ensure!(
        !options.vault_workspaces.is_empty(),
        "scheduled vault export requires at least one workspace"
    );
    anyhow::ensure!(
        options.vault_seconds >= 60,
        "vault schedule must be at least 60 seconds"
    );
    Ok(())
}

#[cfg(target_os = "windows")]
const WINDOWS_TASK_MAX_COMMAND_BYTES: usize = 8_191;

#[cfg(target_os = "windows")]
fn install_windows(config: &Config, options: InstallOptions<'_>) -> Result<()> {
    ensure_windows_task_scheduler()?;
    anyhow::ensure!(
        options.config.is_file(),
        "configuration file does not exist"
    );
    if !options.no_web {
        let web_dir = options
            .web_dir
            .context("workspace directory is required unless --no-web is used")?;
        anyhow::ensure!(
            web_dir.join("index.html").is_file(),
            "workspace build is missing: {}",
            web_dir.display()
        );
    }
    let executable = std::env::current_exe()?.canonicalize()?;
    std::fs::create_dir_all(config.data_dir.join("logs"))?;
    let common = vec![
        executable.display().to_string(),
        "--config".into(),
        options.config.display().to_string(),
    ];
    let jobs = configured_jobs(&common, options.web_dir, &JobOptions::from(&options));
    // Build (and so validate) every task definition before deleting any
    // installed task: a schedule Task Scheduler cannot represent must fail the
    // install while the previous tasks are still in place.
    let planned = jobs
        .iter()
        .map(|job| windows_task_plan(job).map(|plan| (job, plan)))
        .collect::<Result<Vec<_>>>()?;

    for label in LABELS {
        windows_delete_task(label)?;
    }
    for (job, plan) in planned {
        windows_create_task(plan)?;
        if matches!(job.schedule, Schedule::KeepAlive) {
            windows_run_task(job.label)?;
        }
        println!("installed {}", job.label);
    }
    Ok(())
}

#[cfg(target_os = "windows")]
struct WindowsTaskPlan<'a> {
    name: &'static str,
    executable: &'a str,
    arguments: String,
    schedule: WindowsSchedule,
}

#[cfg(target_os = "windows")]
fn windows_task_plan(job: &Job) -> Result<WindowsTaskPlan<'_>> {
    let name = windows_task_name(job.label)?;
    let (executable, arguments) = job
        .arguments
        .split_first()
        .context("Cortana service command is empty")?;
    let arguments = windows_command_line(arguments);
    anyhow::ensure!(
        windows_quote(executable).len() + 1 + arguments.len() <= WINDOWS_TASK_MAX_COMMAND_BYTES,
        "Cortana service command is too long for Windows Task Scheduler"
    );
    Ok(WindowsTaskPlan {
        name,
        executable,
        arguments,
        schedule: windows_schedule(job.schedule)?,
    })
}

#[cfg(any(target_os = "windows", test))]
#[derive(Debug, PartialEq, Eq)]
enum WindowsSchedule {
    Logon,
    Minutes(u64),
    Days(u64),
}

#[cfg(any(target_os = "windows", test))]
fn windows_schedule(schedule: Schedule) -> Result<WindowsSchedule> {
    const MINUTES_PER_DAY: u64 = 24 * 60;
    match schedule {
        Schedule::KeepAlive => Ok(WindowsSchedule::Logon),
        Schedule::Interval(seconds) => {
            let minutes = seconds.div_ceil(60).max(1);
            if minutes < MINUTES_PER_DAY {
                return Ok(WindowsSchedule::Minutes(minutes));
            }
            let days = minutes / MINUTES_PER_DAY;
            anyhow::ensure!(
                minutes % MINUTES_PER_DAY == 0 && days <= 365,
                "Windows Task Scheduler cannot run a job every {seconds} seconds; use an \
                 interval under 1440 minutes or a whole number of days up to 365"
            );
            Ok(WindowsSchedule::Days(days))
        }
    }
}

/// The schedule as the PowerShell scripts take it.
#[cfg(target_os = "windows")]
fn windows_schedule_fields(schedule: WindowsSchedule) -> (&'static str, u64) {
    match schedule {
        WindowsSchedule::Logon => ("logon", 0),
        WindowsSchedule::Minutes(minutes) => ("minutes", minutes),
        WindowsSchedule::Days(days) => ("days", days),
    }
}

#[cfg(target_os = "windows")]
fn windows_create_task(plan: WindowsTaskPlan<'_>) -> Result<()> {
    let task = plan.name;
    let (schedule, interval) = windows_schedule_fields(plan.schedule);
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            include_str!("service/windows_task_register.ps1"),
        ])
        .env("CORTANA_TASK_NAME", task.trim_start_matches('\\'))
        .env("CORTANA_TASK_EXECUTABLE", plan.executable)
        .env("CORTANA_TASK_ARGUMENTS", plan.arguments)
        .env("CORTANA_TASK_SCHEDULE", schedule)
        .env("CORTANA_TASK_INTERVAL", interval.to_string())
        .output()
        .with_context(|| format!("install Windows Task Scheduler task {task}"))?;
    anyhow::ensure!(
        output.status.success(),
        "install Windows Task Scheduler task {task} failed: {}",
        bounded_command_error(&output.stderr)
    );
    Ok(())
}

#[cfg(target_os = "windows")]
fn uninstall_windows() -> Result<()> {
    ensure_windows_task_scheduler()?;
    for label in LABELS {
        windows_delete_task(label)?;
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn windows_delete_task(label: &str) -> Result<()> {
    let task = windows_task_name(label)?;
    if !windows_task_exists(label) {
        return Ok(());
    }
    let args = vec![
        "/Delete".to_string(),
        "/TN".to_string(),
        task.to_string(),
        "/F".to_string(),
    ];
    let output = windows_schtasks(&args)?;
    anyhow::ensure!(
        output.status.success(),
        "delete Windows Task Scheduler task {task} failed: {}",
        bounded_command_error(&output.stderr)
    );
    Ok(())
}

#[cfg(target_os = "windows")]
fn status_windows() -> Result<ServiceReport> {
    // No unfiltered `schtasks /Query` here: listing every task on the machine
    // made each status poll slow. A missing or unreachable Task Scheduler
    // shows as "not installed" through the per-task queries below.
    // Each task is a separate `schtasks` process, so query the five
    // concurrently, as the launchd path does.
    let services = in_parallel(managed_services(), |(name, label)| {
        windows_service_status(name, label)
    });
    Ok(ServiceReport {
        platform: std::env::consts::OS,
        supported: true,
        services,
    })
}

#[cfg(target_os = "windows")]
fn windows_service_status(name: &'static str, label: &'static str) -> ServiceStatus {
    let (installed, body) = windows_task_query(label)
        .map(|body| (true, body))
        .unwrap_or((false, String::new()));
    let (state, last_exit_status) = parse_windows_task_status(&body);
    ServiceStatus {
        name,
        label,
        installed,
        loaded: installed,
        state: state.or_else(|| installed.then(|| "ready".into())),
        pid: None,
        last_exit_status,
    }
}

#[cfg(target_os = "windows")]
fn windows_action(name: &str, action: &str) -> Result<()> {
    let label = service_label(name)?;
    let task = windows_task_name(label)?;
    anyhow::ensure!(
        matches!(action, "start" | "stop" | "restart"),
        "unsupported Cortana service action: {action}"
    );
    anyhow::ensure!(
        windows_task_exists(label),
        "Cortana service is not installed: {name}"
    );
    if action == "restart" {
        let output = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                include_str!("service/windows_task_restart.ps1"),
            ])
            .env("CORTANA_TASK_NAME", task.trim_start_matches('\\'))
            .output()
            .with_context(|| format!("restart Windows Task Scheduler task {task}"))?;
        anyhow::ensure!(
            output.status.success(),
            "restart Windows Task Scheduler task {task} failed: {}",
            bounded_command_error(&output.stderr)
        );
    } else if action == "stop" {
        let args = vec!["/End".to_string(), "/TN".to_string(), task.to_string()];
        // Ending an already-idle task is harmless.
        let _ = windows_schtasks(&args);
    } else {
        windows_run_task(label)?;
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn windows_run_task(label: &str) -> Result<()> {
    let task = windows_task_name(label)?;
    let args = vec!["/Run".to_string(), "/TN".to_string(), task.to_string()];
    let output = windows_schtasks(&args)?;
    anyhow::ensure!(
        output.status.success(),
        "start Windows Task Scheduler task {task} failed: {}",
        bounded_command_error(&output.stderr)
    );
    Ok(())
}

#[cfg(target_os = "windows")]
fn ensure_windows_task_scheduler() -> Result<()> {
    let output = Command::new("schtasks.exe")
        .arg("/Query")
        .output()
        .context("run schtasks.exe")?;
    anyhow::ensure!(
        output.status.success(),
        "Windows Task Scheduler is unavailable; install Cortana services from a logged-in user session: {}",
        bounded_command_error(&output.stderr)
    );
    Ok(())
}

#[cfg(target_os = "windows")]
fn windows_schtasks(args: &[String]) -> Result<std::process::Output> {
    Command::new("schtasks.exe")
        .args(args)
        .output()
        .context("run schtasks.exe")
}

#[cfg(target_os = "windows")]
fn windows_task_query(label: &str) -> Option<String> {
    let task = windows_task_name(label).ok()?;
    let args = [
        "/Query".to_string(),
        "/TN".to_string(),
        task.to_string(),
        "/FO".to_string(),
        "LIST".to_string(),
        "/V".to_string(),
    ];
    let output = windows_schtasks(&args).ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(target_os = "windows")]
fn windows_task_exists(label: &str) -> bool {
    windows_task_query(label).is_some()
}

#[cfg(target_os = "windows")]
fn windows_task_name(label: &str) -> Result<&'static str> {
    match label {
        "ai.cortana.embedding" => Ok(r"\Cortana-embedding"),
        "ai.cortana.server" => Ok(r"\Cortana-server"),
        "ai.cortana.sync" => Ok(r"\Cortana-sync"),
        "ai.cortana.backup" => Ok(r"\Cortana-backup"),
        "ai.cortana.vault" => Ok(r"\Cortana-vault"),
        _ => Err(anyhow::anyhow!(
            "unsupported Cortana service label: {label}"
        )),
    }
}

#[cfg(any(target_os = "windows", test))]
fn windows_command_line(arguments: &[String]) -> String {
    arguments
        .iter()
        .map(|argument| windows_quote(argument))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(any(target_os = "windows", test))]
fn windows_quote(value: &str) -> String {
    let mut output = String::from("\"");
    let mut backslashes = 0usize;
    for character in value.chars() {
        if character == '\\' {
            backslashes += 1;
            continue;
        }
        if character == '"' {
            output.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
            output.push('"');
        } else {
            output.extend(std::iter::repeat_n('\\', backslashes));
            output.push(character);
        }
        backslashes = 0;
    }
    output.extend(std::iter::repeat_n('\\', backslashes * 2));
    output.push('"');
    output
}

#[cfg(target_os = "windows")]
fn parse_windows_task_status(body: &str) -> (Option<String>, Option<i32>) {
    let mut state = None;
    let mut last_exit_status = None;
    for line in body.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        match key.trim().to_ascii_lowercase().as_str() {
            "status" => state = Some(value.trim().to_ascii_lowercase()),
            "last run result" => last_exit_status = parse_windows_exit(value.trim()),
            _ => {}
        }
    }
    (state, last_exit_status)
}

#[cfg(target_os = "windows")]
fn parse_windows_exit(value: &str) -> Option<i32> {
    let value = value.trim();
    if let Some(hex) = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        u32::from_str_radix(hex, 16)
            .ok()
            .and_then(|value| i32::try_from(value).ok())
    } else {
        value.parse().ok()
    }
}

pub fn uninstall() -> Result<()> {
    #[cfg(target_os = "windows")]
    if cfg!(target_os = "windows") {
        return uninstall_windows();
    }
    if cfg!(target_os = "linux") {
        return uninstall_systemd();
    }
    require_macos()?;
    let launch_agents = launch_agents_directory()?;
    for label in LABELS {
        bootout(label)?;
        let path = launch_agents.join(format!("{label}.plist"));
        if path.exists() {
            std::fs::remove_file(&path)?;
            println!("removed {label}");
        }
    }
    Ok(())
}

pub fn status() -> Result<ServiceReport> {
    #[cfg(target_os = "windows")]
    if cfg!(target_os = "windows") {
        return status_windows();
    }
    if cfg!(target_os = "linux") {
        return status_systemd();
    }
    if !cfg!(target_os = "macos") {
        return Ok(ServiceReport {
            platform: std::env::consts::OS,
            supported: false,
            services: managed_services()
                .map(|(name, label)| ServiceStatus {
                    name,
                    label,
                    installed: false,
                    loaded: false,
                    state: None,
                    pid: None,
                    last_exit_status: None,
                })
                .collect(),
        });
    }
    let domain = launch_domain()?;
    let launch_agents = launch_agents_directory()?;
    // The Desktop polls this report: query the five jobs concurrently instead
    // of paying five sequential `launchctl` round trips.
    let services = in_parallel(managed_services(), |(name, label)| {
        let output = Command::new("launchctl")
            .args(["print", &format!("{domain}/{label}")])
            .output()?;
        let loaded = output.status.success();
        let body = String::from_utf8_lossy(&output.stdout);
        let (state, pid, last_exit_status) = if loaded {
            parse_launchctl_status(&body)
        } else {
            (None, None, None)
        };
        Ok(ServiceStatus {
            name,
            label,
            installed: launch_agents.join(format!("{label}.plist")).is_file(),
            loaded,
            state: state.or_else(|| loaded.then(|| "loaded".into())),
            pid,
            last_exit_status,
        })
    })
    .into_iter()
    .collect::<Result<Vec<_>>>()?;
    Ok(ServiceReport {
        platform: std::env::consts::OS,
        supported: true,
        services,
    })
}

pub fn start(name: &str) -> Result<()> {
    #[cfg(target_os = "windows")]
    if cfg!(target_os = "windows") {
        return windows_action(name, "start");
    }
    if cfg!(target_os = "linux") {
        return systemd_action(name, "start");
    }
    require_macos()?;
    let label = service_label(name)?;
    let path = installed_plist(label)?;
    if !launchctl_job_loaded(&launch_domain()?, label)? {
        enable(label)?;
        bootstrap(&path)?;
    }
    kickstart(label, false)
}

pub fn stop(name: &str) -> Result<()> {
    #[cfg(target_os = "windows")]
    if cfg!(target_os = "windows") {
        return windows_action(name, "stop");
    }
    if cfg!(target_os = "linux") {
        return systemd_action(name, "stop");
    }
    require_macos()?;
    let label = service_label(name)?;
    installed_plist(label)?;
    bootout(label)
}

pub fn restart(name: &str) -> Result<()> {
    #[cfg(target_os = "windows")]
    if cfg!(target_os = "windows") {
        return windows_action(name, "restart");
    }
    if cfg!(target_os = "linux") {
        return systemd_action(name, "restart");
    }
    require_macos()?;
    let label = service_label(name)?;
    let path = installed_plist(label)?;
    bootout(label)?;
    enable(label)?;
    bootstrap(&path)?;
    kickstart(label, true)
}

pub fn sync_job_installed() -> bool {
    #[cfg(target_os = "macos")]
    {
        launch_agents_directory()
            .map(|directory| directory.join("ai.cortana.sync.plist").is_file())
            .unwrap_or(false)
    }
    #[cfg(target_os = "linux")]
    {
        let Ok(path) = systemd_unit_path("sync") else {
            return false;
        };
        let Some(directory) = path.parent() else {
            return false;
        };
        path.is_file() && directory.join(systemd_timer_unit("sync")).is_file()
    }
    #[cfg(target_os = "windows")]
    {
        windows_task_exists("ai.cortana.sync")
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        false
    }
}

struct Job {
    label: &'static str,
    arguments: Vec<String>,
    schedule: Schedule,
    writable_paths: Vec<PathBuf>,
}

#[derive(Clone, Copy)]
enum Schedule {
    KeepAlive,
    Interval(u64),
}

/// `refresh` recognises an installed plist by this text: teach it the previous
/// one when it changes.
fn plist(job: &Job, working_directory: &Path, logs: &Path) -> String {
    let arguments = job
        .arguments
        .iter()
        .map(|argument| format!("      <string>{}</string>", xml_escape(argument)))
        .collect::<Vec<_>>()
        .join("\n");
    let schedule = match job.schedule {
        Schedule::KeepAlive => {
            "    <key>RunAtLoad</key>\n    <true/>\n    <key>KeepAlive</key>\n    <true/>".into()
        }
        Schedule::Interval(seconds) => format!(
            "    <key>StartInterval</key>\n    <integer>{}</integer>\n    <key>LowPriorityIO</key>\n    <true/>",
            seconds.max(60)
        ),
    };
    let stdout = logs.join(format!("{}.log", job.label));
    let stderr = logs.join(format!("{}.error.log", job.label));
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
  <dict>
    <key>Label</key>
    <string>{label}</string>
    <key>ProgramArguments</key>
    <array>
{arguments}
    </array>
    <key>WorkingDirectory</key>
    <string>{working_directory}</string>
{schedule}
    <key>ThrottleInterval</key>
    <integer>30</integer>
    <key>EnvironmentVariables</key>
    <dict>
      <key>PATH</key>
      <string>/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin</string>
    </dict>
    <key>StandardOutPath</key>
    <string>{stdout}</string>
    <key>StandardErrorPath</key>
    <string>{stderr}</string>
  </dict>
</plist>
"#,
        label = xml_escape(job.label),
        working_directory = xml_escape(&working_directory.display().to_string()),
        stdout = xml_escape(&stdout.display().to_string()),
        stderr = xml_escape(&stderr.display().to_string()),
    )
}

fn atomic_write(path: &Path, contents: &[u8]) -> Result<()> {
    let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&temporary, contents)?;
    std::fs::rename(&temporary, path)?;
    Ok(())
}

fn bootstrap(path: &Path) -> Result<()> {
    let status = Command::new("launchctl")
        .args(["bootstrap", &launch_domain()?, &path.display().to_string()])
        .status()?;
    anyhow::ensure!(
        status.success(),
        "launchctl bootstrap failed for {}",
        path.display()
    );
    Ok(())
}

fn kickstart(label: &str, restart: bool) -> Result<()> {
    let mut arguments = vec!["kickstart"];
    if restart {
        arguments.push("-k");
    }
    let target = format!("{}/{label}", launch_domain()?);
    arguments.push(&target);
    let status = Command::new("launchctl").args(arguments).status()?;
    anyhow::ensure!(status.success(), "launchctl kickstart failed for {label}");
    Ok(())
}

fn enable(label: &str) -> Result<()> {
    let status = Command::new("launchctl")
        .args(["enable", &format!("{}/{label}", launch_domain()?)])
        .status()?;
    anyhow::ensure!(status.success(), "launchctl enable failed for {label}");
    Ok(())
}

fn bootout(label: &str) -> Result<()> {
    let domain = launch_domain()?;
    let _ = Command::new("launchctl")
        .args(["bootout", &format!("{domain}/{label}")])
        .output();
    let deadline = Instant::now() + Duration::from_secs(10);
    while launchctl_job_loaded(&domain, label)? {
        anyhow::ensure!(
            Instant::now() < deadline,
            "launchctl job did not unload: {label}"
        );
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

fn launchctl_job_loaded(domain: &str, label: &str) -> Result<bool> {
    Ok(Command::new("launchctl")
        .args(["print", &format!("{domain}/{label}")])
        .output()?
        .status
        .success())
}

fn launch_domain() -> Result<String> {
    #[cfg(unix)]
    {
        // SAFETY: getuid has no preconditions and cannot fail.
        Ok(format!("gui/{}", unsafe { libc::getuid() }))
    }
    #[cfg(not(unix))]
    {
        anyhow::bail!("launchd domains exist only on macOS")
    }
}

/// Map each item on its own scoped thread and return the results in input
/// order. Service status shells out once or twice per service; running those
/// commands side by side keeps the polled report fast.
fn in_parallel<I, T, F>(items: I, map: F) -> Vec<T>
where
    I: IntoIterator,
    I::Item: Send,
    T: Send,
    F: Fn(I::Item) -> T + Sync,
{
    let map = &map;
    std::thread::scope(|scope| {
        let handles = items
            .into_iter()
            .map(|item| scope.spawn(move || map(item)))
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    })
}

fn launch_agents_directory() -> Result<PathBuf> {
    dirs::home_dir()
        .map(|home| home.join("Library/LaunchAgents"))
        .context("home directory is unavailable")
}

fn installed_plist(label: &str) -> Result<PathBuf> {
    let path = launch_agents_directory()?.join(format!("{label}.plist"));
    anyhow::ensure!(path.is_file(), "Cortana service is not installed: {label}");
    Ok(path)
}

fn managed_services() -> impl Iterator<Item = (&'static str, &'static str)> {
    [
        ("embedding", LABELS[0]),
        ("server", LABELS[1]),
        ("sync", LABELS[2]),
        ("backup", LABELS[3]),
        ("vault", LABELS[4]),
    ]
    .into_iter()
}

fn service_label(name: &str) -> Result<&'static str> {
    managed_services()
        .find_map(|(candidate, label)| (candidate == name).then_some(label))
        .with_context(|| format!("unsupported Cortana service: {name}"))
}

fn parse_launchctl_status(body: &str) -> (Option<String>, Option<u32>, Option<i32>) {
    let value = |prefix: &str| {
        body.lines()
            .find_map(|line| line.trim().strip_prefix(prefix))
            .map(str::trim)
    };
    (
        value("state = ").map(str::to_string),
        value("pid = ").and_then(|value| value.parse().ok()),
        // launchd names the codes it knows: "78: EX_CONFIG".
        value("last exit code = ").and_then(|value| value.split(':').next()?.trim().parse().ok()),
    )
}

const HUGGING_FACE_CACHE: &str = ".cache/huggingface";
const SYSTEMD_SERVICE_UNITS: [&str; 5] = [
    "cortana-embedding.service",
    "cortana.service",
    "cortana-sync.service",
    "cortana-backup.service",
    "cortana-vault.service",
];
const SYSTEMD_TIMER_UNITS: [&str; 3] = [
    "cortana-sync.timer",
    "cortana-backup.timer",
    "cortana-vault.timer",
];

fn install_systemd(config: &Config, options: InstallOptions<'_>) -> Result<()> {
    let running = std::env::current_exe()?.canonicalize()?;
    let copy = appimage::is_inside_running_appimage(&running)
        .then(appimage::ServiceProgram::locate)
        .transpose()?;
    let working_directory = systemd_working_directory(&match &copy {
        Some(copy) => appimage_working_directory(&options, copy)?,
        None => options.working_directory.to_path_buf(),
    })?;
    ensure_systemd_available()?;
    anyhow::ensure!(
        options.config.is_file(),
        "configuration file does not exist"
    );
    if !options.no_web {
        let web_dir = options
            .web_dir
            .context("workspace directory is required unless --no-web is used")?;
        anyhow::ensure!(
            web_dir.join("index.html").is_file(),
            "workspace build is missing: {}",
            web_dir.display()
        );
    }
    let unit_directory = systemd_unit_directory()?;
    let logs = config.data_dir.join("logs");
    std::fs::create_dir_all(&unit_directory)?;
    std::fs::create_dir_all(&logs)?;
    if options.install_embedding {
        create_model_cache()?;
    }
    // Before any unit changes, so a failure leaves the installed services alone.
    let executable = match &copy {
        Some(copy) => {
            copy.replace(&running, &appimage::reported_version)?;
            copy.path().to_path_buf()
        }
        None => running,
    };

    let common = vec![
        executable.display().to_string(),
        "--config".into(),
        options.config.display().to_string(),
    ];
    let jobs = configured_jobs(&common, options.web_dir, &JobOptions::from(&options));

    for unit in SYSTEMD_SERVICE_UNITS
        .iter()
        .chain(SYSTEMD_TIMER_UNITS.iter())
    {
        let _ = systemd_run(&["disable", "--now", unit]);
        let path = unit_directory.join(unit);
        if path.exists() {
            std::fs::remove_file(path)?;
        }
    }
    for job in &jobs {
        let name = systemd_job_name(job.label)
            .with_context(|| format!("unsupported Cortana service label: {}", job.label))?;
        let path = unit_directory.join(systemd_service_unit(name));
        let body = systemd_service_unit_body(config, job, name, &working_directory);
        atomic_write(&path, body.as_bytes())?;
        if matches!(name, "sync" | "backup" | "vault") {
            let seconds = match name {
                "sync" => options.sync_seconds,
                "backup" => options.backup_seconds,
                "vault" => options.vault_seconds,
                _ => unreachable!(),
            };
            let timer_path = unit_directory.join(systemd_timer_unit(name));
            let timer_body = systemd_timer_unit_body(name, seconds);
            atomic_write(&timer_path, timer_body.as_bytes())?;
        }
    }
    systemd_run(&["daemon-reload"])?;
    for job in &jobs {
        let name = systemd_job_name(job.label).expect("validated service label");
        let unit = if matches!(name, "sync" | "backup" | "vault") {
            systemd_timer_unit(name)
        } else {
            systemd_service_unit(name)
        };
        systemd_run(&["enable", "--now", unit])?;
    }
    // Left by an AppImage whose services this installation just replaced.
    if let Ok(unused) = appimage::ServiceProgram::locate()
        && unused.path() != executable
    {
        unused.remove()?;
    }
    Ok(())
}

/// Where services installed from an AppImage start. Nothing they are given may
/// be inside the image, which is gone when they run.
fn appimage_working_directory(
    options: &InstallOptions<'_>,
    copy: &appimage::ServiceProgram,
) -> Result<PathBuf> {
    if let Some(web_dir) = options.web_dir.filter(|_| !options.no_web) {
        anyhow::ensure!(
            !appimage::is_inside_running_appimage(web_dir),
            "background services cannot serve the workspace from inside an AppImage, which is \
             gone when the app quits; use --no-web or a --web-dir outside it"
        );
    }
    // Desktop runs in the image's own folder.
    Ok(
        if appimage::is_inside_running_appimage(options.working_directory) {
            copy.directory()
        } else {
            options.working_directory
        }
        .to_path_buf(),
    )
}

/// The embedding unit can write to this cache but not create it in a
/// read-only home, and the first model load downloads into it.
fn create_model_cache() -> Result<()> {
    let Some(home) = dirs::home_dir() else {
        return Ok(());
    };
    let cache = home.join(HUGGING_FACE_CACHE);
    std::fs::create_dir_all(&cache)
        .with_context(|| format!("create model cache {}", cache.display()))
}

fn uninstall_systemd() -> Result<()> {
    let unit_directory = systemd_unit_directory()?;
    for unit in SYSTEMD_SERVICE_UNITS
        .iter()
        .chain(SYSTEMD_TIMER_UNITS.iter())
    {
        let _ = systemd_run(&["disable", "--now", unit]);
        let path = unit_directory.join(unit);
        if path.exists() {
            std::fs::remove_file(path)?;
        }
    }
    if systemd_user_available() {
        systemd_run(&["daemon-reload"])?;
    }
    if let Ok(copy) = appimage::ServiceProgram::locate() {
        copy.remove()?;
    }
    Ok(())
}

fn status_systemd() -> Result<ServiceReport> {
    let units = SYSTEMD_SERVICE_UNITS
        .iter()
        .chain(SYSTEMD_TIMER_UNITS.iter())
        .copied()
        .collect::<Vec<_>>();
    // The Desktop polls this report. One `systemctl show` both reads every
    // unit and answers whether the user manager is reachable (it exits
    // non-zero when it is not), so no separate `show-environment` probe
    // process runs on each poll.
    let Some(shows) = systemd_show_units(&units) else {
        return Ok(ServiceReport {
            platform: std::env::consts::OS,
            supported: false,
            services: unsupported_services(),
        });
    };
    let unit_directory = systemd_unit_directory()?;
    let services = managed_services()
        .map(|(name, label)| systemd_service_status(name, label, &unit_directory, &shows))
        .collect::<Vec<_>>();
    Ok(ServiceReport {
        platform: std::env::consts::OS,
        supported: true,
        services,
    })
}

fn systemd_service_status(
    name: &'static str,
    label: &'static str,
    unit_directory: &Path,
    shows: &std::collections::HashMap<String, String>,
) -> ServiceStatus {
    let service_unit = systemd_service_unit(name);
    let control_unit = if matches!(name, "sync" | "backup" | "vault") {
        systemd_timer_unit(name)
    } else {
        service_unit
    };
    let installed = unit_directory.join(service_unit).is_file()
        && (!matches!(name, "sync" | "backup" | "vault")
            || unit_directory.join(systemd_timer_unit(name)).is_file());
    let control = shows.get(control_unit);
    let service = shows.get(service_unit);
    let (state, pid, _) = control
        .map(|body| parse_systemd_status(body))
        .unwrap_or((None, None, None));
    let last_exit_status = service.and_then(|body| parse_systemd_status(body).2);
    ServiceStatus {
        name,
        label,
        installed,
        loaded: control.is_some_and(|body| systemd_unit_loaded(body)),
        state: state.or_else(|| installed.then(|| "not loaded".into())),
        pid,
        last_exit_status,
    }
}

fn systemd_action(name: &str, action: &str) -> Result<()> {
    anyhow::ensure!(
        matches!(name, "embedding" | "server" | "sync" | "backup" | "vault"),
        "unsupported Cortana service: {name}"
    );
    anyhow::ensure!(
        matches!(action, "start" | "stop" | "restart"),
        "unsupported Cortana service action: {action}"
    );
    ensure_systemd_available()?;
    let unit = match name {
        "sync" | "backup" | "vault" => systemd_timer_unit(name),
        _ => systemd_service_unit(name),
    };
    anyhow::ensure!(
        systemd_unit_path(name)?.is_file(),
        "Cortana service is not installed: {name}"
    );
    systemd_run(&[action, unit])
}

fn ensure_systemd_available() -> Result<()> {
    anyhow::ensure!(
        systemd_user_available(),
        "Linux service management requires a running systemd user manager"
    );
    Ok(())
}

fn systemd_user_available() -> bool {
    Command::new("systemctl")
        .args(["--user", "show-environment"])
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn systemd_run(args: &[&str]) -> Result<()> {
    let output = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .with_context(|| format!("run systemctl --user {}", args.join(" ")))?;
    anyhow::ensure!(
        output.status.success(),
        "systemctl --user {} failed: {}",
        args.join(" "),
        bounded_command_error(&output.stderr)
    );
    Ok(())
}

/// Reads the status properties of every unit with one `systemctl show`
/// call, keyed by unit name. Units systemd cannot report are absent; `None`
/// when the user manager cannot be reached at all.
fn systemd_show_units(units: &[&str]) -> Option<std::collections::HashMap<String, String>> {
    let output = Command::new("systemctl")
        .args([
            "--user",
            "show",
            "--no-page",
            "--property=Id,LoadState,ActiveState,SubState,MainPID,ExecMainStatus",
        ])
        .args(units)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| parse_systemd_show_units(&String::from_utf8_lossy(&output.stdout)))
}

/// Splits `systemctl show` output for several units (blank-line separated
/// blocks) into a map from each block's `Id` to its body.
fn parse_systemd_show_units(body: &str) -> std::collections::HashMap<String, String> {
    body.split("\n\n")
        .filter_map(|block| {
            let id = block
                .lines()
                .find_map(|line| line.strip_prefix("Id="))?
                .trim()
                .to_string();
            (!id.is_empty()).then(|| (id, block.to_string()))
        })
        .collect()
}

fn systemd_unit_loaded(body: &str) -> bool {
    body.lines()
        .find_map(|line| line.strip_prefix("LoadState="))
        .is_some_and(|state| state.trim() == "loaded")
}

fn parse_systemd_status(body: &str) -> (Option<String>, Option<u32>, Option<i32>) {
    let mut active = None;
    let mut sub = None;
    let mut pid = None;
    let mut exit = None;
    for line in body.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key {
            "ActiveState" => active = Some(value.to_string()),
            "SubState" => sub = Some(value.to_string()),
            "MainPID" => pid = value.parse::<u32>().ok().filter(|value| *value > 0),
            "ExecMainStatus" => exit = value.parse::<i32>().ok(),
            _ => {}
        }
    }
    let state = active.map(|active| {
        if active == "active" {
            sub.unwrap_or(active)
        } else {
            active
        }
    });
    (state, pid, exit)
}

fn systemd_unit_directory() -> Result<PathBuf> {
    let root = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| dirs::home_dir().map(|home| home.join(".config")))
        .context("home directory is unavailable")?;
    Ok(root.join("systemd/user"))
}

fn systemd_unit_path(name: &str) -> Result<PathBuf> {
    Ok(systemd_unit_directory()?.join(systemd_service_unit(name)))
}

fn systemd_service_unit(name: &str) -> &'static str {
    match name {
        "embedding" => "cortana-embedding.service",
        "server" => "cortana.service",
        "sync" => "cortana-sync.service",
        "backup" => "cortana-backup.service",
        "vault" => "cortana-vault.service",
        _ => "cortana-invalid.service",
    }
}

fn systemd_timer_unit(name: &str) -> &'static str {
    match name {
        "sync" => "cortana-sync.timer",
        "backup" => "cortana-backup.timer",
        "vault" => "cortana-vault.timer",
        _ => "cortana-invalid.timer",
    }
}

fn systemd_job_name(label: &str) -> Option<&'static str> {
    match label {
        "ai.cortana.embedding" => Some("embedding"),
        "ai.cortana.server" => Some("server"),
        "ai.cortana.sync" => Some("sync"),
        "ai.cortana.backup" => Some("backup"),
        "ai.cortana.vault" => Some("vault"),
        _ => None,
    }
}

fn systemd_service_unit_body(
    config: &Config,
    job: &Job,
    name: &str,
    working_directory: &str,
) -> String {
    let arguments = job
        .arguments
        .iter()
        .map(|argument| systemd_quote(argument))
        .collect::<Vec<_>>()
        .join(" ");
    let home_cache = dirs::home_dir()
        .map(|home| home.join(HUGGING_FACE_CACHE))
        // "-" lets a unit start when the path does not exist; without it
        // systemd fails the whole service while setting up its namespace.
        .map(|path| format!(" {}", systemd_quote(&format!("-{}", path.display()))))
        .unwrap_or_default();
    let additional_writable_paths = job
        .writable_paths
        .iter()
        .map(|path| format!(" {}", systemd_quote(&path.display().to_string())))
        .chain(
            if name == "sync" {
                refreshed_token_directories(config)
            } else {
                Default::default()
            }
            .iter()
            // Optional, so a removed folder does not stop every other source.
            .map(|path| format!(" {}", systemd_quote(&format!("-{}", path.display())))),
        )
        .collect::<String>();
    let writable_paths = format!(
        "{}{home_cache}{additional_writable_paths}",
        systemd_quote(&config.data_dir.display().to_string())
    );
    systemd_service_template(name, &arguments, working_directory, &writable_paths)
}

/// The unit around values that are already written as systemd reads them.
/// `refresh` recognises an installed unit by this text: keep the previous
/// template there when it changes.
fn systemd_service_template(
    name: &str,
    command: &str,
    working_directory: &str,
    writable_paths: &str,
) -> String {
    let description = match name {
        "embedding" => "Cortana local embedding supervisor",
        "server" => "Cortana second-brain API",
        "sync" => "Cortana knowledge source synchronization",
        "backup" => "Cortana verified backup",
        "vault" => "Cortana derived Obsidian vault export",
        _ => "Cortana service",
    };
    let service_type = if matches!(name, "sync" | "backup" | "vault") {
        "oneshot"
    } else {
        "simple"
    };
    let after = if name == "server" {
        "network-online.target cortana-embedding.service"
    } else if name == "sync" {
        "cortana-embedding.service"
    } else {
        "network-online.target"
    };
    let restart = if service_type == "simple" {
        "Restart=on-failure\nRestartSec=5\n"
    } else {
        ""
    };
    let install = if service_type == "simple" {
        "\n[Install]\nWantedBy=default.target\n"
    } else {
        ""
    };
    format!(
        "[Unit]\nDescription={description}\nAfter={after}\n\n[Service]\nType={service_type}\nExecStart={command}\nWorkingDirectory={working_directory}\n{restart}UMask=0077\nNoNewPrivileges=true\nPrivateTmp=true\nProtectSystem=strict\nProtectHome=read-only\nReadWritePaths={writable_paths}\nRestrictAddressFamilies=AF_UNIX AF_INET AF_INET6\n{install}"
    )
}

/// Folders of the token files that connectors replace when a sync refreshes an
/// expired access token. Other sources only read their credentials, and their
/// `token_env` can hold the credential itself, which must not reach a unit file.
fn refreshed_token_directories(config: &Config) -> std::collections::BTreeSet<PathBuf> {
    config
        .sources
        .iter()
        .filter_map(|source| {
            let from_environment = match source.kind.as_str() {
                "google-drive" | "gmail" | "google-calendar" => source.token_env.as_deref(),
                "discord" => None,
                _ => return None,
            };
            source.token.clone().or_else(|| {
                let value = config.environment_value(from_environment?)?;
                Some(PathBuf::from(value.trim()))
            })
        })
        .filter(|path| path.is_absolute())
        .filter_map(|path| path.parent().map(Path::to_path_buf))
        .collect()
}

fn systemd_working_directory(path: &Path) -> Result<String> {
    let path = path
        .to_str()
        .context("systemd working directory must be UTF-8")?;
    anyhow::ensure!(
        path.starts_with('/') && !path.contains(['\n', '\r', '\0']),
        "systemd working directory must be an absolute single-line path"
    );
    // WorkingDirectory takes the whole path without shell-style quoting.
    let mut value = path.replace('%', "%%");
    if path.ends_with('\\') || path.trim_ascii_end() != path {
        // Preserve the final character through unit-file trimming and line continuation.
        value.push_str("/.");
    }
    Ok(value)
}

fn systemd_timer_unit_body(name: &str, seconds: u64) -> String {
    let description = match name {
        "sync" => "Synchronize Cortana knowledge sources",
        "vault" => "Export Cortana derived Obsidian vault",
        _ => "Back up Cortana",
    };
    let service = systemd_service_unit(name);
    // The first run counts from the timer's own start, at login or at install.
    // Counted from boot, a repeated install would leave no next run at all.
    // `refresh` recognises an installed timer by this text: add the previous
    // one to `systemd_timer_versions` when it changes.
    format!(
        "[Unit]\nDescription={description}\n\n[Timer]\nOnActiveSec=5m\nOnUnitActiveSec={}s\nPersistent=true\nRandomizedDelaySec=30\nUnit={service}\n\n[Install]\nWantedBy=timers.target\n",
        seconds.max(60)
    )
}

fn systemd_quote(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$")
        .replace('\n', "\\n")
        .replace('\r', "\\r");
    format!("\"{escaped}\"")
}

fn bounded_command_error(bytes: &[u8]) -> String {
    let end = bytes.len().min(2048);
    let value = String::from_utf8_lossy(&bytes[..end])
        .chars()
        .filter(|character| !character.is_control() || *character == '\n' || *character == '\t')
        .collect::<String>();
    let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if value.is_empty() {
        "no diagnostic output".into()
    } else {
        value
    }
}

fn unsupported_services() -> Vec<ServiceStatus> {
    managed_services()
        .map(|(name, label)| ServiceStatus {
            name,
            label,
            installed: false,
            loaded: false,
            state: None,
            pid: None,
            last_exit_status: None,
        })
        .collect()
}

fn unsupported_service_manager() -> &'static str {
    "service management supports macOS launchd, Linux systemd user services, and Windows Task Scheduler"
}

fn require_macos() -> Result<()> {
    anyhow::ensure!(
        cfg!(target_os = "macos"),
        "service management supports macOS launchd, Linux systemd user services, and Windows Task Scheduler"
    );
    Ok(())
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_systemctl_show_call_is_split_per_unit() {
        let body = "Id=cortana.service\nLoadState=loaded\nActiveState=active\nSubState=running\nMainPID=42\nExecMainStatus=0\n\nId=cortana-sync.timer\nLoadState=not-found\nActiveState=inactive\nSubState=dead\nMainPID=0\nExecMainStatus=0\n";
        let shows = parse_systemd_show_units(body);
        assert_eq!(shows.len(), 2);
        let server = &shows["cortana.service"];
        assert!(systemd_unit_loaded(server));
        assert_eq!(
            parse_systemd_status(server),
            (Some("running".into()), Some(42), Some(0))
        );
        assert!(!systemd_unit_loaded(&shows["cortana-sync.timer"]));
    }

    #[test]
    fn windows_schedules_use_representable_task_scheduler_units() {
        let schedule = |seconds| windows_schedule(Schedule::Interval(seconds));
        assert_eq!(schedule(1).unwrap(), WindowsSchedule::Minutes(1));
        assert_eq!(schedule(300).unwrap(), WindowsSchedule::Minutes(5));
        assert_eq!(schedule(61).unwrap(), WindowsSchedule::Minutes(2));
        assert_eq!(
            schedule(1_439 * 60).unwrap(),
            WindowsSchedule::Minutes(1439)
        );
        assert_eq!(schedule(86_400).unwrap(), WindowsSchedule::Days(1));
        assert_eq!(schedule(7 * 86_400).unwrap(), WindowsSchedule::Days(7));
        assert_eq!(schedule(365 * 86_400).unwrap(), WindowsSchedule::Days(365));
        assert!(schedule(86_400 + 60).is_err());
        assert!(schedule(366 * 86_400).is_err());
        assert_eq!(
            windows_schedule(Schedule::KeepAlive).unwrap(),
            WindowsSchedule::Logon
        );
    }

    #[test]
    fn generated_plist_escapes_paths_and_has_bounded_interval() {
        let body = plist(
            &Job {
                label: "ai.cortana.sync",
                arguments: vec!["cortana".into(), "a&b".into()],
                schedule: Schedule::Interval(1),
                writable_paths: Vec::new(),
            },
            Path::new("/tmp/a&b"),
            Path::new("/tmp/logs"),
        );
        assert!(body.contains("<string>a&amp;b</string>"));
        assert!(body.contains("<integer>60</integer>"));
        assert!(body.contains("<key>LowPriorityIO</key>"));

        #[cfg(target_os = "macos")]
        {
            use std::io::Write;
            use std::process::Stdio;

            let mut child = Command::new("plutil")
                .args(["-lint", "-"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .expect("start plutil");
            child
                .stdin
                .take()
                .expect("plutil stdin")
                .write_all(body.as_bytes())
                .expect("write plist");
            assert!(child.wait().expect("plutil").success());
        }
    }

    #[test]
    fn recurring_sync_job_requires_explicit_opt_in() {
        let common = vec!["cortana".into(), "--config".into(), "config.toml".into()];
        let safe = configured_jobs(
            &common,
            Some(Path::new("/tmp/web")),
            &JobOptions {
                config: Path::new("/tmp/config.toml"),
                sync_seconds: 900,
                backup_seconds: 86_400,
                install_embedding: true,
                install_sync: false,
                no_web: false,
                vault_output: None,
                vault_workspaces: &[],
                vault_seconds: 86_400,
            },
        );
        assert!(
            safe.iter().all(|job| job.label != "ai.cortana.sync"),
            "safe installation must be query-only by default"
        );
        let scheduled = configured_jobs(
            &common,
            Some(Path::new("/tmp/web")),
            &JobOptions {
                config: Path::new("/tmp/config.toml"),
                sync_seconds: 900,
                backup_seconds: 86_400,
                install_embedding: true,
                install_sync: true,
                no_web: false,
                vault_output: None,
                vault_workspaces: &[],
                vault_seconds: 86_400,
            },
        );
        let sync_job = scheduled
            .iter()
            .find(|job| job.label == "ai.cortana.sync")
            .expect("explicit opt-in must install the recurring sync job");
        assert_eq!(
            sync_job.arguments,
            [
                "cortana",
                "--config",
                "config.toml",
                "sync",
                "--require-validation"
            ],
            "every scheduled sync run must re-check source validation"
        );
    }

    #[test]
    fn no_web_install_uses_api_only_server_arguments() {
        let common = vec!["cortana".into(), "--config".into(), "config.toml".into()];
        let jobs = configured_jobs(
            &common,
            None,
            &JobOptions {
                config: Path::new("/tmp/config.toml"),
                sync_seconds: 900,
                backup_seconds: 86_400,
                install_embedding: true,
                install_sync: false,
                no_web: true,
                vault_output: None,
                vault_workspaces: &[],
                vault_seconds: 86_400,
            },
        );
        let server = jobs
            .iter()
            .find(|job| job.label == "ai.cortana.server")
            .expect("server job");
        assert_eq!(
            server.arguments,
            ["cortana", "--config", "config.toml", "serve", "--no-web"]
        );
    }

    #[test]
    fn vault_schedule_is_explicit_scoped_and_writable_only_at_its_parent() {
        let common = vec!["cortana".into(), "--config".into(), "config.toml".into()];
        let workspaces = ["work".into(), "research".into()];
        let jobs = configured_jobs(
            &common,
            None,
            &JobOptions {
                config: Path::new("/tmp/config.toml"),
                sync_seconds: 900,
                backup_seconds: 86_400,
                install_embedding: false,
                install_sync: false,
                no_web: true,
                vault_output: Some(Path::new("/tmp/Derived Vault")),
                vault_workspaces: &workspaces,
                vault_seconds: 3_600,
            },
        );
        let vault = jobs
            .iter()
            .find(|job| job.label == "ai.cortana.vault")
            .expect("explicit vault job");
        assert_eq!(
            vault.arguments,
            [
                "cortana",
                "--config",
                "config.toml",
                "export-vault",
                "/tmp/Derived Vault",
                "--workspace",
                "work",
                "--workspace",
                "research",
            ]
        );
        assert_eq!(vault.writable_paths, [PathBuf::from("/tmp")]);
        assert!(matches!(vault.schedule, Schedule::Interval(3_600)));
        let working_directory =
            systemd_working_directory(Path::new("/tmp/Derived Vault%")).unwrap();
        let unit =
            systemd_service_unit_body(&Config::default(), vault, "vault", &working_directory);
        assert!(unit.contains("Type=oneshot"));
        assert!(unit.contains("WorkingDirectory=/tmp/Derived Vault%%\n"));
        assert!(unit.contains("ReadWritePaths="));
        assert!(unit.contains(" \"/tmp\""));
    }

    #[test]
    fn service_names_are_fixed_and_launchctl_status_is_structured() {
        assert_eq!(service_label("server").unwrap(), "ai.cortana.server");
        assert_eq!(service_label("vault").unwrap(), "ai.cortana.vault");
        assert!(service_label("../server").is_err());
        assert_eq!(
            parse_launchctl_status("state = running\n\tpid = 123\n\tlast exit code = 0\n"),
            (Some("running".into()), Some(123), Some(0))
        );
        assert_eq!(
            parse_launchctl_status("state = not running\n\tlast exit code = 78: EX_CONFIG\n"),
            (Some("not running".into()), None, Some(78))
        );
        assert_eq!(
            parse_launchctl_status("state = running\n\tlast exit code = (never exited)\n").2,
            None
        );
    }

    fn systemd_writable_paths(config: &Path) -> Vec<(&'static str, String)> {
        let common = vec!["cortana".into()];
        let options = JobOptions {
            config,
            sync_seconds: 900,
            backup_seconds: 86_400,
            install_embedding: true,
            install_sync: true,
            no_web: true,
            vault_output: None,
            vault_workspaces: &[],
            vault_seconds: 86_400,
        };
        configured_jobs(&common, None, &options)
            .iter()
            .map(|job| {
                let name = systemd_job_name(job.label).unwrap();
                let unit = systemd_service_unit_body(&Config::default(), job, name, "/tmp");
                let paths = unit
                    .lines()
                    .find_map(|line| line.strip_prefix("ReadWritePaths="))
                    .unwrap();
                (name, paths.to_owned())
            })
            .collect()
    }

    #[test]
    fn only_the_systemd_server_can_write_its_configuration() {
        let config = Path::new("/home/synthetic user/.config/cortana/config.toml");
        for (name, writable) in systemd_writable_paths(config) {
            assert_eq!(
                writable.contains("\"/home/synthetic user/.config/cortana\""),
                name == "server",
                "{name}: {writable}"
            );
        }
    }

    #[test]
    fn only_the_systemd_sync_can_write_the_tokens_its_connectors_refresh() {
        let mut config: Config = toml::from_str(
            r#"
[[sources]]
name = "drive"
kind = "google-drive"
token = "/home/synthetic user/.config/cortana/google-token.json"

[[sources]]
name = "calendar"
kind = "google-calendar"
token = "/home/synthetic user/.config/cortana/calendar-token.json"

[[sources]]
name = "mail"
kind = "gmail"
token_env = "SYNTHETIC_GMAIL_TOKEN"

[[sources]]
name = "chat"
kind = "discord"
token = "/home/synthetic/discord/token.json"

[[sources]]
name = "team"
kind = "slack"
token_env = "SYNTHETIC_SLACK_TOKEN"
"#,
        )
        .unwrap();
        for (name, value) in [
            ("SYNTHETIC_GMAIL_TOKEN", "/home/synthetic/gmail/token.json"),
            ("SYNTHETIC_SLACK_TOKEN", "/not-a-path-but-a-secret"),
        ] {
            config.environment.insert(name.into(), value.into());
        }
        let paths = |label, name| {
            let job = Job {
                label,
                arguments: Vec::new(),
                schedule: Schedule::Interval(900),
                writable_paths: Vec::new(),
            };
            systemd_service_unit_body(&config, &job, name, "/tmp")
        };
        let sync = paths("ai.cortana.sync", "sync");
        for directory in [
            "\"-/home/synthetic user/.config/cortana\"",
            "\"-/home/synthetic/gmail\"",
            "\"-/home/synthetic/discord\"",
        ] {
            assert_eq!(sync.matches(directory).count(), 1, "{directory}: {sync}");
        }
        assert!(!sync.contains("\"-/\""), "{sync}");
        assert!(!sync.contains("not-a-path"), "{sync}");
        assert!(!paths("ai.cortana.backup", "backup").contains("synthetic"));
    }

    #[test]
    fn a_reinstalled_systemd_timer_still_has_a_first_run() {
        // Five minutes after boot is in the past on a running computer, and systemd
        // drops a past one-time trigger of a timer that has run before.
        for name in ["sync", "backup", "vault"] {
            let timer = systemd_timer_unit_body(name, 900);
            assert!(timer.contains("\nOnActiveSec=5m\n"), "{timer}");
            assert!(!timer.contains("OnBootSec"), "{timer}");
        }
    }

    #[test]
    fn an_absent_model_cache_does_not_stop_a_systemd_unit() {
        let Some(home) = dirs::home_dir() else {
            return;
        };
        let optional = systemd_quote(&format!("-{}", home.join(HUGGING_FACE_CACHE).display()));
        for (name, writable) in systemd_writable_paths(Path::new("/tmp/config.toml")) {
            assert!(writable.contains(&optional), "{name}: {writable}");
        }
    }

    #[test]
    fn windows_task_status_protocol_distinguishes_missing_tasks_from_unknown_results() {
        let parse = |body| parse_bounded_windows_task_status("server", "ai.cortana.server", body);
        let running = parse(r#"{"installed":true,"state":4,"last_exit_status":267009}"#).unwrap();
        assert!(running.installed && running.loaded);
        assert_eq!(running.state.as_deref(), Some("running"));
        assert_eq!(running.pid, None);
        let missing = parse(r#"{"installed":false,"state":null,"last_exit_status":null}"#).unwrap();
        assert!(!missing.installed && !missing.loaded);
        for unknown in [
            "ERROR: Access is denied",
            r#"{"installed":true,"state":99,"last_exit_status":0}"#,
            r#"{"installed":false,"state":4,"last_exit_status":0}"#,
            r#"{"installed":false}"#,
        ] {
            assert!(parse(unknown).is_none());
        }
    }

    #[test]
    fn bounded_systemd_status_keeps_unknown_load_states_unverified() {
        for load in [
            "",
            "LoadState=",
            "LoadState=synthetic-unknown",
            "LoadState=stub",
            "LoadState=merged",
            "LoadState=loaded\nLoadState=masked",
        ] {
            let body = format!(
                "Id=cortana.service\n{load}\nActiveState=active\nSubState=running\nMainPID=123\nExecMainStatus=0\n"
            );
            let blocks = parse_systemd_show_units(&body);
            assert!(
                parse_bounded_systemd_status("server", LABELS[1], &blocks["cortana.service"])
                    .is_none(),
                "unknown load state must remain unavailable: {load:?}"
            );
        }
    }

    #[test]
    fn bounded_systemd_status_recognizes_loaded_and_known_load_failures() {
        for load in ["loaded", "error", "masked", "not-found", "bad-setting"] {
            let body = format!(
                "Id=cortana.service\nLoadState={load}\nActiveState=active\nSubState=running\nMainPID=123\nExecMainStatus=0\n"
            );
            let status = parse_bounded_systemd_status("server", LABELS[1], &body).unwrap();
            assert_eq!(status.loaded, load == "loaded");
        }
    }

    #[tokio::test]
    async fn bounded_systemd_probe_reports_missing_definitions_without_a_service_manager() {
        let directory = tempfile::tempdir().unwrap();
        for local_embedding in [false, true] {
            let observations =
                bounded_systemd_status(local_embedding, Some(directory.path())).await;
            assert_eq!(observations.len(), if local_embedding { 2 } else { 1 });
            for (_, status) in observations {
                let status = status.expect("a missing owned definition is a known result");
                assert!(!status.installed && !status.loaded);
            }
            assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn bounded_service_definition_checks_do_not_follow_links_or_accept_directories() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("synthetic-service");
        assert_eq!(regular_service_definition(&path), Some(false));
        std::fs::write(&path, b"synthetic definition").unwrap();
        assert_eq!(regular_service_definition(&path), Some(true));
        assert_eq!(std::fs::read(&path).unwrap(), b"synthetic definition");
        let link = directory.path().join("linked-definition");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert_eq!(regular_service_definition(&link), None);
        assert_eq!(regular_service_definition(directory.path()), None);
    }

    #[test]
    fn systemd_units_and_status_are_fixed_and_structured() {
        assert_eq!(
            systemd_service_unit("embedding"),
            "cortana-embedding.service"
        );
        assert_eq!(systemd_service_unit("server"), "cortana.service");
        assert_eq!(systemd_timer_unit("sync"), "cortana-sync.timer");
        assert_eq!(systemd_job_name("ai.cortana.backup"), Some("backup"));
        assert_eq!(systemd_job_name("arbitrary"), None);
        assert_eq!(
            parse_systemd_status(
                "ActiveState=active\nSubState=running\nMainPID=123\nExecMainStatus=0\n"
            ),
            (Some("running".into()), Some(123), Some(0))
        );
        assert_eq!(
            parse_systemd_status(
                "ActiveState=failed\nSubState=failed\nMainPID=0\nExecMainStatus=1\n"
            ),
            (Some("failed".into()), None, Some(1))
        );
    }

    #[test]
    fn systemd_timer_and_argument_rendering_escape_paths_and_bound_intervals() {
        assert!(systemd_timer_unit_body("sync", 1).contains("OnUnitActiveSec=60s"));
        assert!(systemd_timer_unit_body("backup", 86_400).contains("OnUnitActiveSec=86400s"));
        assert_eq!(systemd_quote("/tmp/a b%$\"c"), "\"/tmp/a b%%$$\\\"c\"");
        assert_eq!(
            systemd_working_directory(Path::new("/tmp/a ")).unwrap(),
            "/tmp/a /."
        );
        assert_eq!(
            systemd_working_directory(Path::new("/tmp/b\\")).unwrap(),
            "/tmp/b\\/."
        );
        assert!(systemd_working_directory(Path::new("/tmp/a\nDirective=bad")).is_err());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_task_status_parses_state_and_hex_exit_codes() {
        assert_eq!(
            parse_windows_task_status("Status: Running\nLast Run Result: 0x0\n"),
            (Some("running".into()), Some(0))
        );
        assert_eq!(
            parse_windows_task_status("Status: Ready\nLast Run Result: 0x41301\n"),
            (Some("ready".into()), Some(267_009))
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_command_line_quotes_paths_and_embedded_quotes() {
        assert_eq!(
            windows_command_line(&[
                r"C:\Program Files\Cortana\cortana.exe".into(),
                "--config".into(),
                r#"C:\Users\A "B"\config.toml"#.into(),
            ]),
            r#""C:\Program Files\Cortana\cortana.exe" "--config" "C:\Users\A \"B\"\config.toml""#
        );
    }
}
