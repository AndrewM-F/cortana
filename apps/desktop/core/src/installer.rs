//! Approved installation of the local tools Cortana needs (uv, Python, the
//! embedding runtime and the connector environment) as background jobs with
//! fixed command plans. One installation runs at a time; cancelling kills its
//! process group.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use serde::Serialize;
use tokio::{io::AsyncReadExt, process::Command};

use crate::{
    cli::sanitize_log,
    settings,
    tools::{self, find_executable},
    unix_now,
};

const MAX_LOG_BYTES: u64 = 64 * 1024;
const MAX_JOBS: usize = 10;
const INSTALL_COMMAND_TIMEOUT: Duration = Duration::from_secs(10 * 60);
static NEXT_JOB: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize)]
pub struct InstallJobSnapshot {
    pub id: String,
    pub tool: String,
    pub status: &'static str,
    pub summary: String,
    pub log: String,
    pub started_at_unix_seconds: u64,
    pub completed_at_unix_seconds: Option<u64>,
    pub exit_code: Option<i32>,
    pub retryable: bool,
}

#[derive(Clone)]
struct InstallJob {
    snapshot: InstallJobSnapshot,
    cancelled: Arc<AtomicBool>,
}

/// The shell's installation jobs.
#[derive(Clone, Default)]
pub struct Installer {
    jobs: Arc<Mutex<BTreeMap<String, InstallJob>>>,
}

struct CommandSpec {
    program: PathBuf,
    args: Vec<String>,
}

struct CommandPlan {
    commands: Vec<CommandSpec>,
    summary: String,
    connector_command: Option<PathBuf>,
}

impl Installer {
    /// Start installing `tool`. The connector environment installs from
    /// `connector_workspace`, the Python project this Desktop release bundles,
    /// and records its entry point in the config at `config_path`.
    pub async fn start(
        &self,
        config_path: &Path,
        connector_workspace: Option<&Path>,
        tool: &str,
        approved: bool,
    ) -> Result<InstallJobSnapshot, String> {
        if !approved {
            return Err("installation requires explicit approval".into());
        }
        let plan = install_plan(tool, connector_workspace)?;
        let mut jobs = self
            .jobs
            .lock()
            .map_err(|_| "installer state is unavailable".to_string())?;
        if jobs.values().any(|job| job.snapshot.status == "running") {
            return Err("another installation is already running".into());
        }
        while jobs.len() >= MAX_JOBS {
            let completed = jobs
                .iter()
                .find(|(_, job)| job.snapshot.status != "running")
                .map(|(id, _)| id.clone());
            if let Some(id) = completed {
                jobs.remove(&id);
            } else {
                break;
            }
        }
        let started_at = unix_now();
        let id = format!(
            "install-{started_at}-{}",
            NEXT_JOB.fetch_add(1, Ordering::Relaxed)
        );
        let cancelled = Arc::new(AtomicBool::new(false));
        let snapshot = InstallJobSnapshot {
            id: id.clone(),
            tool: tool.into(),
            status: "running",
            summary: plan.summary.clone(),
            log: String::new(),
            started_at_unix_seconds: started_at,
            completed_at_unix_seconds: None,
            exit_code: None,
            retryable: false,
        };
        jobs.insert(
            id.clone(),
            InstallJob {
                snapshot: snapshot.clone(),
                cancelled: cancelled.clone(),
            },
        );
        drop(jobs);

        let state = self.clone();
        let connector_command = plan.connector_command.clone();
        let config = config_path.to_path_buf();
        tokio::spawn(async move {
            let result = match (run_plan(plan, cancelled.clone()).await, connector_command) {
                (Ok((Some(0), log)), Some(command)) if !cancelled.load(Ordering::SeqCst) => {
                    match settings::configure_connector_command_at(&config, &command) {
                        Ok(()) => Ok((Some(0), log)),
                        Err(error) => Err(format!("{error}; connector installation output: {log}")),
                    }
                }
                (result, _) => result,
            };
            state.complete(&config, &id, result, cancelled.load(Ordering::SeqCst));
        });
        audit(config_path, &snapshot, "started");
        Ok(snapshot)
    }

    pub fn status(&self, id: &str) -> Result<InstallJobSnapshot, String> {
        validate_job_id(id)?;
        self.jobs
            .lock()
            .map_err(|_| "installer state is unavailable".to_string())?
            .get(id)
            .map(|job| job.snapshot.clone())
            .ok_or_else(|| "installation job was not found".into())
    }

    pub fn cancel(&self, id: &str) -> Result<InstallJobSnapshot, String> {
        validate_job_id(id)?;
        let mut jobs = self
            .jobs
            .lock()
            .map_err(|_| "installer state is unavailable".to_string())?;
        let job = jobs
            .get_mut(id)
            .ok_or_else(|| "installation job was not found".to_string())?;
        if job.snapshot.status != "running" {
            return Ok(job.snapshot.clone());
        }
        job.cancelled.store(true, Ordering::SeqCst);
        job.snapshot.status = "cancelling";
        Ok(job.snapshot.clone())
    }

    fn complete(
        &self,
        config_path: &Path,
        id: &str,
        result: Result<(Option<i32>, String), String>,
        cancelled: bool,
    ) {
        let Ok(mut jobs) = self.jobs.lock() else {
            return;
        };
        let Some(job) = jobs.get_mut(id) else {
            return;
        };
        job.snapshot.completed_at_unix_seconds = Some(unix_now());
        match result {
            Ok((exit_code, log)) => {
                job.snapshot.exit_code = exit_code;
                job.snapshot.log = log;
                job.snapshot.status = if cancelled {
                    "cancelled"
                } else if exit_code == Some(0) {
                    "succeeded"
                } else {
                    "failed"
                };
            }
            Err(error) => {
                job.snapshot.log = sanitize_log(&error, MAX_LOG_BYTES as usize);
                job.snapshot.status = if cancelled { "cancelled" } else { "failed" };
            }
        }
        job.snapshot.retryable = matches!(job.snapshot.status, "failed" | "cancelled");
        audit(config_path, &job.snapshot, "completed");
    }
}

async fn run_plan(
    plan: CommandPlan,
    cancelled: Arc<AtomicBool>,
) -> Result<(Option<i32>, String), String> {
    let mut last_exit_code = None;
    let mut log = String::new();
    for command in plan.commands {
        if cancelled.load(Ordering::SeqCst) {
            return Ok((last_exit_code, sanitize_log(&log, MAX_LOG_BYTES as usize)));
        }
        let (exit_code, command_log) = run_command(&command, &cancelled).await?;
        last_exit_code = exit_code;
        if !command_log.is_empty() {
            if !log.is_empty() {
                log.push('\n');
            }
            log.push_str(&command_log);
            log = sanitize_log(&log, MAX_LOG_BYTES as usize);
        }
        if cancelled.load(Ordering::SeqCst) || exit_code != Some(0) {
            break;
        }
    }
    Ok((last_exit_code, log))
}

async fn run_command(
    command: &CommandSpec,
    cancelled: &Arc<AtomicBool>,
) -> Result<(Option<i32>, String), String> {
    let mut process = Command::new(&command.program);
    process
        .args(&command.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    process.process_group(0);
    let mut child = process
        .spawn()
        .map_err(|error| format!("start {}: {error}", command.program.display()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "installer stdout is unavailable".to_string())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "installer stderr is unavailable".to_string())?;
    let stdout_task = tokio::spawn(read_bounded(stdout));
    let stderr_task = tokio::spawn(read_bounded(stderr));
    let mut cancellation_sent = false;
    let status = match tokio::time::timeout(INSTALL_COMMAND_TIMEOUT, async {
        loop {
            if cancelled.load(Ordering::SeqCst) && !cancellation_sent {
                cancellation_sent = true;
                terminate_installer_process(&mut child).await;
            }
            if let Some(status) = child
                .try_wait()
                .map_err(|error| format!("wait for installer: {error}"))?
            {
                break Ok::<_, String>(status);
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    {
        Ok(result) => result?,
        Err(_) => {
            terminate_installer_process(&mut child).await;
            stdout_task.abort();
            stderr_task.abort();
            return Err(format!(
                "installer command timed out after {} seconds",
                INSTALL_COMMAND_TIMEOUT.as_secs()
            ));
        }
    };
    let stdout = stdout_task
        .await
        .map_err(|error| format!("collect installer output: {error}"))??;
    let stderr = stderr_task
        .await
        .map_err(|error| format!("collect installer errors: {error}"))??;
    let log = sanitize_log(
        &format!(
            "{}{}{}",
            String::from_utf8_lossy(&stdout),
            if stdout.is_empty() || stderr.is_empty() {
                ""
            } else {
                "\n"
            },
            String::from_utf8_lossy(&stderr)
        ),
        MAX_LOG_BYTES as usize,
    );
    Ok((status.code(), log))
}

async fn terminate_installer_process(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id().filter(|pid| *pid > 0 && *pid <= i32::MAX as u32) {
        // Installer commands may launch shell, curl, or package-manager
        // helpers. They are all placed in one group so cancellation cannot
        // leave a detached child modifying the user's environment.
        unsafe {
            let _ = libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
        }
    }
    let _ = child.kill().await;
}

async fn read_bounded<R: tokio::io::AsyncRead + Unpin>(reader: R) -> Result<Vec<u8>, String> {
    let mut reader = reader;
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        let read = reader
            .read(&mut chunk)
            .await
            .map_err(|error| format!("read installer log: {error}"))?;
        if read == 0 {
            break;
        }
        let remaining = MAX_LOG_BYTES.saturating_sub(bytes.len() as u64) as usize;
        bytes.extend_from_slice(&chunk[..read.min(remaining)]);
    }
    Ok(bytes)
}

fn install_plan(tool: &str, connector_workspace: Option<&Path>) -> Result<CommandPlan, String> {
    install_plan_for_os(tool, std::env::consts::OS, connector_workspace)
}

fn install_plan_for_os(
    tool: &str,
    operating_system: &str,
    connector_workspace: Option<&Path>,
) -> Result<CommandPlan, String> {
    match (tool, operating_system) {
        ("uv", "macos") => Ok(CommandPlan {
            commands: vec![CommandSpec {
                program: executable_or_name("brew"),
                args: vec!["install".into(), "uv".into()],
            }],
            summary: "Install uv from Homebrew core".into(),
            connector_command: None,
        }),
        ("uv", "windows") => Ok(CommandPlan {
            commands: vec![CommandSpec {
                program: executable_or_name("winget"),
                args: vec![
                    "install".into(),
                    "--id=astral-sh.uv".into(),
                    "-e".into(),
                    "--accept-source-agreements".into(),
                    "--accept-package-agreements".into(),
                    "--silent".into(),
                ],
            }],
            summary: "Install uv with non-interactive WinGet".into(),
            connector_command: None,
        }),
        ("uv", "linux") => Ok(CommandPlan {
            commands: vec![CommandSpec {
                program: executable_or_name("sh"),
                args: vec![
                    "-c".into(),
                    "curl --proto '=https' --tlsv1.2 -LsSf https://astral.sh/uv/install.sh | sh".into(),
                ],
            }],
            summary: "Install uv with Astral's HTTPS installer".into(),
            connector_command: None,
        }),
        ("embedding-runtime", "macos") => Ok(CommandPlan {
            commands: vec![CommandSpec {
                program: executable_or_name("brew"),
                args: vec!["install".into(), "text-embeddings-inference".into()],
            }],
            summary: "Install the local embedding runtime with Homebrew".into(),
            connector_command: None,
        }),
        ("python", _) => Ok(CommandPlan {
            commands: vec![CommandSpec {
                program: executable_or_name("uv"),
                args: vec!["python".into(), "install".into(), "3.11".into()],
            }],
            summary: "Install an isolated Python 3.11 runtime with uv".into(),
            connector_command: None,
        }),
        ("connectors", _) => connector_plan(connector_workspace),
        ("cortana", _) => Err(
            "Cortana installation is provided by the signed Desktop release and is not downloaded independently"
                .into(),
        ),
        _ => Err("that tool has no supported installer".into()),
    }
}

fn executable_or_name(name: &str) -> PathBuf {
    find_executable(name).unwrap_or_else(|| PathBuf::from(name))
}

fn connector_plan(connector_workspace: Option<&Path>) -> Result<CommandPlan, String> {
    let workspace = connector_workspace
        .ok_or_else(|| "connector installation requires the Desktop resource bundle".to_string())?;
    let uv = find_executable("uv")
        .ok_or_else(|| "install uv before installing the connector environment".to_string())?;
    let venv_dir = tools::connector_venv_dirs()
        .into_iter()
        .next()
        .ok_or_else(|| "cannot locate the current user's home directory".to_string())?;
    Ok(connector_plan_for(uv, workspace.to_path_buf(), venv_dir))
}

fn connector_plan_for(uv: PathBuf, resource_dir: PathBuf, venv_dir: PathBuf) -> CommandPlan {
    let python = tools::connector_python(&venv_dir);
    let connector = tools::connector_executable(&venv_dir);
    let package = format!("{}[ingestion]", resource_dir.display());
    CommandPlan {
        commands: vec![
            CommandSpec {
                program: uv.clone(),
                args: vec![
                    "venv".into(),
                    "--python".into(),
                    "3.11".into(),
                    "--allow-existing".into(),
                    venv_dir.display().to_string(),
                ],
            },
            CommandSpec {
                program: uv,
                args: vec![
                    "pip".into(),
                    "install".into(),
                    "--python".into(),
                    python.display().to_string(),
                    package,
                ],
            },
        ],
        summary: "Install bundled ingestion connectors with uv".into(),
        connector_command: Some(connector),
    }
}

fn validate_job_id(id: &str) -> Result<(), String> {
    if id.len() > 96
        || !id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
    {
        return Err("invalid installation job id".into());
    }
    Ok(())
}

fn audit(config_path: &Path, snapshot: &InstallJobSnapshot, phase: &str) {
    let event = serde_json::json!({
        "at_unix_seconds": unix_now(),
        "event": format!("installer.{phase}"),
        "job_id": snapshot.id,
        "tool": snapshot.tool,
        "status": snapshot.status,
        "exit_code": snapshot.exit_code,
        "log_recorded": false,
    });
    let _ = settings::append_audit_event(config_path, &event);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn installer_requires_approval_and_rejects_unknown_tools() {
        let directory = tempfile::tempdir().expect("tempdir");
        let config = directory.path().join("config.toml");
        let installer = Installer::default();
        let error = |result: Result<InstallJobSnapshot, String>| result.expect_err("rejected");
        assert_eq!(
            error(installer.start(&config, None, "uv", false).await),
            "installation requires explicit approval"
        );
        assert_eq!(
            error(installer.start(&config, None, "anything", true).await),
            "that tool has no supported installer"
        );
        assert_eq!(
            error(installer.start(&config, None, "connectors", true).await),
            "connector installation requires the Desktop resource bundle"
        );
        assert!(!config.exists(), "nothing was recorded");
    }

    #[test]
    fn job_ids_are_narrowly_validated() {
        assert!(validate_job_id("install-123-1").is_ok());
        assert!(validate_job_id("../other").is_err());
    }

    #[test]
    fn connector_plan_is_a_fixed_two_command_sequence() {
        let uv = PathBuf::from("/usr/local/bin/uv");
        let resource = PathBuf::from("/bundle/cortana-connectors");
        let venv = PathBuf::from("/home/example/.local/share/cortana/venv");
        let plan = connector_plan_for(uv.clone(), resource.clone(), venv.clone());
        assert_eq!(plan.commands.len(), 2);
        assert_eq!(
            plan.connector_command,
            Some(tools::connector_executable(&venv))
        );
        assert_eq!(plan.commands[0].program, uv);
        assert_eq!(plan.commands[1].program, plan.commands[0].program);
        assert_eq!(
            plan.commands[0].args,
            vec![
                "venv".to_string(),
                "--python".to_string(),
                "3.11".to_string(),
                "--allow-existing".to_string(),
                venv.display().to_string()
            ]
        );
        assert_eq!(
            plan.commands[1].args[0..4],
            [
                "pip".to_string(),
                "install".to_string(),
                "--python".to_string(),
                tools::connector_python(&venv).display().to_string(),
            ]
        );
        assert_eq!(
            plan.commands[1].args[4],
            format!("{}[ingestion]", resource.display())
        );
    }

    #[test]
    fn windows_uv_plan_accepts_agreements_without_interactive_prompts() {
        let plan = install_plan_for_os("uv", "windows", None).expect("Windows uv plan");
        assert_eq!(
            plan.commands[0].args,
            vec![
                "install",
                "--id=astral-sh.uv",
                "-e",
                "--accept-source-agreements",
                "--accept-package-agreements",
                "--silent",
            ]
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn embedding_runtime_plan_uses_only_the_fixed_homebrew_formula() {
        let plan = install_plan("embedding-runtime", None).expect("plan");
        assert_eq!(plan.commands.len(), 1);
        assert_eq!(
            plan.commands[0].args,
            ["install", "text-embeddings-inference"]
        );
        assert!(plan.connector_command.is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fixed_job_runner_captures_output_and_honors_cancellation() {
        let completed = run_plan(
            CommandPlan {
                commands: vec![CommandSpec {
                    program: "sh".into(),
                    args: vec!["-c".into(), "printf ready".into()],
                }],
                summary: "test".into(),
                connector_command: None,
            },
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .expect("completed job");
        assert_eq!(completed.0, Some(0));
        assert_eq!(completed.1, "ready");

        let cancelled = Arc::new(AtomicBool::new(false));
        let cancellation = cancelled.clone();
        let task = tokio::spawn(async move {
            run_plan(
                CommandPlan {
                    commands: vec![CommandSpec {
                        program: "sh".into(),
                        args: vec!["-c".into(), "sleep 5 & wait".into()],
                    }],
                    summary: "test".into(),
                    connector_command: None,
                },
                cancellation,
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancelled.store(true, Ordering::SeqCst);
        let result = task.await.expect("cancel task").expect("cancelled job");
        assert_ne!(result.0, Some(0));
    }
}
