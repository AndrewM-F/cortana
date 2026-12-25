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
use tokio::{io::AsyncReadExt, process::Command, sync::Notify};

use crate::{
    cli::{drain, sanitize_log},
    native_runtime::{self, Backend, ReportKind},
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
    pub cancellable: bool,
}

#[derive(Clone)]
struct InstallJob {
    snapshot: InstallJobSnapshot,
    cancelled: Arc<Cancellation>,
}

/// A job's cancellation request: a flag for the step boundaries plus a wakeup
/// for the command currently running, so cancelling acts at once instead of
/// on the next poll.
#[derive(Default)]
pub(crate) struct Cancellation {
    requested: AtomicBool,
    notify: Notify,
}

impl Cancellation {
    pub(crate) fn cancel(&self) {
        self.requested.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.requested.load(Ordering::SeqCst)
    }

    /// Resolve once cancellation is requested.
    pub(crate) async fn cancelled(&self) {
        let notified = self.notify.notified();
        tokio::pin!(notified);
        // Register before checking the flag so a cancel between the check and
        // the await is not missed.
        notified.as_mut().enable();
        if self.is_cancelled() {
            return;
        }
        notified.await;
    }
}

/// A job that is still running or still stopping holds the single
/// installation slot and must not be evicted from the job list.
fn is_active(status: &str) -> bool {
    matches!(status, "running" | "cancelling")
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
        let (snapshot, cancelled) = self.reserve(tool, plan.summary.clone(), true)?;
        let id = snapshot.id.clone();

        let state = self.clone();
        let connector_command = plan.connector_command.clone();
        let config = config_path.to_path_buf();
        tokio::spawn(async move {
            let result = match (run_plan(plan, cancelled.clone()).await, connector_command) {
                (Ok((Some(0), log)), Some(command)) => {
                    match settings::configure_connector_command_at(&config, &command) {
                        Ok(()) => Ok((Some(0), log)),
                        Err(error) => Err(format!("{error}; connector installation output: {log}")),
                    }
                }
                (result, _) => result,
            };
            state.complete(&config, &id, result, cancelled.is_cancelled());
        });
        audit(config_path, &snapshot, "started");
        Ok(snapshot)
    }

    pub async fn start_bootstrap(
        &self,
        cli: &crate::cli::CortanaCli,
        config_path: &Path,
        workspace: Option<&Path>,
        accepted_digest: &str,
        approved: bool,
    ) -> Result<InstallJobSnapshot, String> {
        if !approved {
            return Err("installation requires explicit approval".into());
        }
        let plan = crate::bootstrap::prepare(cli, config_path, workspace).await?;
        if accepted_digest != plan.plan_digest {
            return Err("bootstrap installation requires approval for this exact plan".into());
        }
        let (snapshot, cancelled) =
            self.reserve("python-bootstrap", "Set up bundled Python".into(), true)?;
        let state = self.clone();
        let id = snapshot.id.clone();
        let cli = cli.clone();
        let config = config_path.to_path_buf();
        let workspace = workspace.map(Path::to_path_buf);
        let accepted = accepted_digest.to_owned();
        tokio::spawn(async move {
            let result =
                crate::bootstrap::install(&cli, &plan, workspace.as_deref(), &accepted, &cancelled)
                    .await
                    .map(|summary| (Some(0), summary));
            state.complete(&config, &id, result, cancelled.is_cancelled());
        });
        audit(config_path, &snapshot, "started");
        Ok(snapshot)
    }

    pub(crate) async fn start_environment(
        &self,
        cli: &crate::cli::CortanaCli,
        config_path: &Path,
        workspace: Option<&Path>,
        backend: crate::environment::Backend,
        accepted_digest: &str,
        approved: bool,
    ) -> Result<InstallJobSnapshot, String> {
        if !approved {
            return Err("installation requires explicit approval".into());
        }
        let plan = crate::environment::prepare(cli, config_path, workspace, backend).await?;
        if accepted_digest != plan.plan_digest {
            return Err(
                "model environment installation requires approval for this exact plan".into(),
            );
        }
        let (snapshot, cancelled) = self.reserve(
            &format!("model-runtime-{}", backend.name()),
            "Set up local model runtime".into(),
            true,
        )?;
        let state = self.clone();
        let id = snapshot.id.clone();
        let cli = cli.clone();
        let config = config_path.to_path_buf();
        let accepted = accepted_digest.to_owned();
        tokio::spawn(async move {
            let result = crate::environment::install(&cli, &plan, &accepted, &cancelled)
                .await
                .map(|summary| (Some(0), summary));
            state.complete(&config, &id, result, cancelled.is_cancelled());
        });
        audit(config_path, &snapshot, "started");
        Ok(snapshot)
    }

    pub(crate) async fn start_native_runtime(
        &self,
        cli: &crate::cli::CortanaCli,
        config_path: &Path,
        workspace: Option<&Path>,
        backend: Backend,
        accepted: &str,
        approved: bool,
    ) -> Result<InstallJobSnapshot, String> {
        if !approved {
            return Err("installation requires explicit approval".into());
        }
        let plan = native_runtime::load(cli, config_path, backend, ReportKind::Install).await?;
        if !plan.approved(accepted) {
            return Err("native runtime installation requires approval for this exact plan".into());
        }
        if !plan.value["installation"].is_null() {
            return Err("A native runtime is already installed for this package. Check its status before continuing.".into());
        }
        let archive = plan.bundled_archive(workspace)?;
        let (snapshot, cancelled) =
            self.reserve("native-runtime", "Set up local native runtime".into(), true)?;
        let state = self.clone();
        let id = snapshot.id.clone();
        let cli = cli.clone();
        let config = config_path.to_path_buf();
        let accepted = accepted.to_owned();
        tokio::spawn(async move {
            let result = native_runtime::install(&cli, &plan, archive, &accepted, &cancelled)
                .await
                .map(|summary| (Some(0), summary));
            state.complete(&config, &id, result, cancelled.is_cancelled());
        });
        audit(config_path, &snapshot, "started");
        Ok(snapshot)
    }

    pub(crate) async fn start_native_runtime_removal(
        &self,
        cli: &crate::cli::CortanaCli,
        config_path: &Path,
        backend: Backend,
        accepted: &str,
        approved: bool,
    ) -> Result<InstallJobSnapshot, String> {
        if !approved {
            return Err("runtime removal requires explicit approval".into());
        }
        let plan = native_runtime::load(cli, config_path, backend, ReportKind::Uninstall).await?;
        if !plan.approved(accepted) || plan.value["installation"].is_null() {
            return Err(
                "native runtime removal requires approval for this installed package".into(),
            );
        }
        let (snapshot, _) = self.reserve(
            "native-runtime-removal",
            "Remove local native runtime".into(),
            false,
        )?;
        let state = self.clone();
        let id = snapshot.id.clone();
        let cli = cli.clone();
        let config = config_path.to_path_buf();
        let accepted = accepted.to_owned();
        tokio::spawn(async move {
            let result = native_runtime::uninstall(&cli, &plan, &accepted)
                .await
                .map(|summary| (Some(0), summary));
            state.complete(&config, &id, result, false);
        });
        audit(config_path, &snapshot, "started");
        Ok(snapshot)
    }

    pub(crate) async fn start_environment_removal(
        &self,
        cli: &crate::cli::CortanaCli,
        config_path: &Path,
        environment: &str,
        accepted_digest: &str,
        approved: bool,
    ) -> Result<InstallJobSnapshot, String> {
        if !approved {
            return Err("runtime removal requires explicit approval".into());
        }
        let plan = crate::environment_removal::prepare(cli, config_path, environment).await?;
        if accepted_digest != plan.plan_digest {
            return Err("runtime removal requires approval for this exact plan".into());
        }
        let (snapshot, _) = self.reserve(
            "model-runtime-removal",
            "Remove local model runtime".into(),
            false,
        )?;
        let state = self.clone();
        let id = snapshot.id.clone();
        let cli = cli.clone();
        let config = config_path.to_path_buf();
        tokio::spawn(async move {
            let result = crate::environment_removal::remove(&cli, &plan)
                .await
                .map(|summary| (Some(0), summary));
            state.complete(&config, &id, result, false);
        });
        audit(config_path, &snapshot, "started");
        Ok(snapshot)
    }

    pub(crate) fn start_model_verification(
        &self,
        cli: &crate::cli::CortanaCli,
        config_path: &Path,
        selection: crate::model_verification::Selection,
        approved: bool,
    ) -> Result<InstallJobSnapshot, String> {
        let plan = crate::model_verification::prepare(config_path, selection, approved)?;
        let (snapshot, cancelled) = self.reserve(
            "model-verification",
            "Verify downloaded model files".into(),
            true,
        )?;
        let state = self.clone();
        let id = snapshot.id.clone();
        let cli = cli.clone();
        let config = config_path.to_path_buf();
        tokio::spawn(async move {
            let result = crate::model_verification::verify(&cli, &plan, &cancelled)
                .await
                .map(|summary| (Some(0), summary));
            state.complete(&config, &id, result, cancelled.is_cancelled());
        });
        audit(config_path, &snapshot, "started");
        Ok(snapshot)
    }

    pub(crate) fn start_model_download(
        &self,
        cli: &crate::cli::CortanaCli,
        config_path: &Path,
        selection: crate::model_verification::Selection,
        approved: bool,
    ) -> Result<InstallJobSnapshot, String> {
        let plan = crate::model_download::prepare(config_path, selection, approved)?;
        let (snapshot, cancelled) = self.reserve(
            "model-download",
            "Download and verify model files".into(),
            true,
        )?;
        let state = self.clone();
        let id = snapshot.id.clone();
        let cli = cli.clone();
        let config = config_path.to_path_buf();
        tokio::spawn(async move {
            let result = crate::model_download::download(&cli, &plan, &cancelled)
                .await
                .map(|summary| (Some(0), summary));
            state.complete(&config, &id, result, cancelled.is_cancelled());
        });
        audit(config_path, &snapshot, "started");
        Ok(snapshot)
    }

    fn reserve(
        &self,
        tool: &str,
        summary: String,
        cancellable: bool,
    ) -> Result<(InstallJobSnapshot, Arc<Cancellation>), String> {
        let mut jobs = self
            .jobs
            .lock()
            .map_err(|_| "installer state is unavailable".to_string())?;
        if jobs.values().any(|job| is_active(job.snapshot.status)) {
            return Err("another installation is already running".into());
        }
        while jobs.len() >= MAX_JOBS {
            let completed = jobs
                .iter()
                .find(|(_, job)| !is_active(job.snapshot.status))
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
        let cancelled = Arc::new(Cancellation::default());
        let snapshot = InstallJobSnapshot {
            id: id.clone(),
            tool: tool.into(),
            status: "running",
            summary,
            log: String::new(),
            started_at_unix_seconds: started_at,
            completed_at_unix_seconds: None,
            exit_code: None,
            retryable: false,
            cancellable,
        };
        jobs.insert(
            id.clone(),
            InstallJob {
                snapshot: snapshot.clone(),
                cancelled: cancelled.clone(),
            },
        );
        drop(jobs);
        Ok((snapshot, cancelled))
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
        if !job.snapshot.cancellable {
            return Err("Runtime removal cannot be cancelled once it starts.".into());
        }
        job.cancelled.cancel();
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
                // The installation may finish just as it is cancelled: it is
                // on this computer then, so say so.
                job.snapshot.status = if exit_code == Some(0) {
                    "succeeded"
                } else if cancelled {
                    "cancelled"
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

/// Run a plan's commands in order. The exit code is 0 only when all of them
/// finished; a plan cancelled with commands left has none.
async fn run_plan(
    plan: CommandPlan,
    cancelled: Arc<Cancellation>,
) -> Result<(Option<i32>, String), String> {
    let mut last_exit_code = None;
    let mut log = String::new();
    for command in plan.commands {
        if cancelled.is_cancelled() {
            return Ok((None, log));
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
        if exit_code != Some(0) {
            break;
        }
    }
    Ok((last_exit_code, log))
}

async fn run_command(
    command: &CommandSpec,
    cancelled: &Cancellation,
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
    #[cfg(windows)]
    {
        // Never flash a console window from a GUI app.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        process.creation_flags(CREATE_NO_WINDOW | cortana_process_job::SUSPENDED_CREATION_FLAG);
    }
    #[cfg(windows)]
    let job = cortana_process_job::JobObject::new()
        .map_err(|error| format!("create installer process job: {error}"))?;
    let mut child = process
        .spawn()
        .map_err(|error| format!("start {}: {error}", command.program.display()))?;
    #[cfg(windows)]
    {
        let assignment = child
            .raw_handle()
            .ok_or_else(|| std::io::Error::other("installer process handle unavailable"))
            .and_then(|handle| {
                // The child owns this live handle throughout this synchronous call;
                // the borrow ends before any subsequent await or child mutation.
                let process = unsafe { std::os::windows::io::BorrowedHandle::borrow_raw(handle) };
                job.assign_and_resume_suspended(process, child.id().unwrap_or_default())
            });
        if let Err(error) = assignment {
            let _ = job.terminate_members();
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Err(format!("assign installer process job: {error}"));
        }
    }
    let process_group = child.id();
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
    let status = match tokio::time::timeout(INSTALL_COMMAND_TIMEOUT, async {
        tokio::select! {
            status = child.wait() => return status,
            () = cancelled.cancelled() => {}
        }
        terminate_installer_process(&mut child).await;
        child.wait().await
    })
    .await
    {
        Ok(result) => result.map_err(|error| format!("wait for installer: {error}"))?,
        Err(_) => {
            terminate_installer_process(&mut child).await;
            #[cfg(windows)]
            let cleanup = terminate_installer_job(&job).await;
            stdout_task.abort();
            stderr_task.abort();
            #[cfg(windows)]
            cleanup?;
            return Err(format!(
                "installer command timed out after {} seconds",
                INSTALL_COMMAND_TIMEOUT.as_secs()
            ));
        }
    };
    // A helper the command backgrounded and that outlived it must not keep
    // modifying the user's environment or hold the output pipes open.
    kill_process_group(process_group);
    #[cfg(windows)]
    if let Err(error) = terminate_installer_job(&job).await {
        stdout_task.abort();
        stderr_task.abort();
        return Err(error);
    }
    // Output may trail the exit briefly; a helper that escaped the group and
    // still holds a pipe must not hold the job open.
    let (stdout, stderr) = drain(stdout_task, stderr_task).await;
    let stdout = stdout.transpose()?.unwrap_or_default();
    let stderr = stderr.transpose()?.unwrap_or_default();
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

#[cfg(windows)]
async fn terminate_installer_job(job: &cortana_process_job::JobObject) -> Result<(), String> {
    job.terminate_members()
        .map_err(|error| format!("terminate installer process job: {error}"))?;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if job
                .active_processes()
                .map_err(|error| format!("inspect installer process job: {error}"))?
                == 0
            {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .map_err(|_| "installer process job cleanup timed out".to_string())?
}

/// Kill whatever is left in the command's process group. The group id is the
/// command's pid; while any member survives, that id cannot be reused.
fn kill_process_group(process_group: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = process_group.filter(|pid| *pid > 0 && *pid <= i32::MAX as u32) {
        // SAFETY: kill(2) with a negative pid signals that process group.
        unsafe {
            let _ = libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = process_group;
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
    async fn bootstrap_requires_approval_before_reading_settings_or_starting_a_command() {
        let directory = tempfile::tempdir().unwrap();
        let installer = Installer::default();
        let error = installer
            .start_bootstrap(
                &crate::cli::CortanaCli::new(directory.path().join("missing-cli")),
                &directory.path().join("missing-config"),
                None,
                "unapproved",
                false,
            )
            .await
            .unwrap_err();
        assert_eq!(error, "installation requires explicit approval");
        assert!(installer.jobs.lock().unwrap().is_empty());
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }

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
    fn runtime_removal_cannot_be_cancelled_and_holds_the_shared_job_queue() {
        let installer = Installer::default();
        let (snapshot, cancellation) = installer
            .reserve(
                "model-runtime-removal",
                "Remove local model runtime".into(),
                false,
            )
            .unwrap();
        assert!(!snapshot.cancellable);
        assert!(installer.cancel(&snapshot.id).is_err());
        assert!(!cancellation.is_cancelled());
        assert_eq!(installer.status(&snapshot.id).unwrap().status, "running");
        assert!(
            installer
                .reserve("python-bootstrap", "Set up bundled Python".into(), true)
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_cancelling_job_still_holds_the_installation_slot() {
        let directory = tempfile::tempdir().expect("tempdir");
        let config = directory.path().join("config.toml");
        let installer = Installer::default();
        let job = |id: &str, status: &'static str| InstallJob {
            snapshot: InstallJobSnapshot {
                id: id.into(),
                tool: "python".into(),
                status,
                summary: String::new(),
                log: String::new(),
                started_at_unix_seconds: 0,
                completed_at_unix_seconds: None,
                exit_code: None,
                retryable: false,
                cancellable: true,
            },
            cancelled: Arc::new(Cancellation::default()),
        };
        {
            let mut jobs = installer.jobs.lock().expect("jobs");
            // The oldest entry is the one still stopping; eviction must skip it.
            jobs.insert("install-0-0".into(), job("install-0-0", "cancelling"));
            for index in 1..MAX_JOBS {
                let id = format!("install-0-{index}");
                jobs.insert(id.clone(), job(&id, "succeeded"));
            }
        }
        assert_eq!(
            installer
                .start(&config, None, "python", true)
                .await
                .expect_err("busy while cancelling"),
            "another installation is already running"
        );
        assert_eq!(
            installer.status("install-0-0").expect("kept").status,
            "cancelling"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_backgrounded_helper_does_not_hold_a_finished_command() {
        let started = std::time::Instant::now();
        let (exit_code, log) = run_plan(
            CommandPlan {
                commands: vec![CommandSpec {
                    program: "sh".into(),
                    args: vec!["-c".into(), "sleep 30 & printf ready".into()],
                }],
                summary: "test".into(),
                connector_command: None,
            },
            Arc::new(Cancellation::default()),
        )
        .await
        .expect("completed job");
        assert_eq!(exit_code, Some(0));
        assert_eq!(log, "ready");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the helper holding the output pipe must be reaped with its group"
        );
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
            Arc::new(Cancellation::default()),
        )
        .await
        .expect("completed job");
        assert_eq!(completed.0, Some(0));
        assert_eq!(completed.1, "ready");

        let cancelled = Arc::new(Cancellation::default());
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
        cancelled.cancel();
        let result = task.await.expect("cancel task").expect("cancelled job");
        assert_ne!(result.0, Some(0));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_plan_cancelled_between_commands_is_not_a_finished_one() {
        let directory = tempfile::tempdir().expect("tempdir");
        let started = directory.path().join("started");
        let command = |script: String| CommandSpec {
            program: "sh".into(),
            args: vec!["-c".into(), script],
        };
        let first = directory.path().join("first");
        let cancelled = Arc::new(Cancellation::default());
        let plan = run_plan(
            CommandPlan {
                commands: vec![
                    command(format!("touch '{}'", first.display())),
                    command(format!("touch '{}'", started.display())),
                ],
                summary: "test".into(),
                connector_command: None,
            },
            cancelled.clone(),
        );
        // Cancelled when the first command has finished, before its result is
        // seen: this test's runtime does nothing else while it waits here.
        let result = {
            tokio::pin!(plan);
            tokio::select! {
                biased;
                _ = &mut plan => panic!("the first command has only been started"),
                () = std::future::ready(()) => {}
            }
            while !first.exists() {
                std::thread::sleep(Duration::from_millis(1));
            }
            std::thread::sleep(Duration::from_millis(50));
            cancelled.cancel();
            plan.await.expect("cancelled plan")
        };
        assert_ne!(result.0, Some(0));
        assert!(!started.exists());
    }

    #[test]
    fn an_installation_that_finished_as_it_was_cancelled_is_shown_as_installed() {
        let directory = tempfile::tempdir().expect("tempdir");
        let config = directory.path().join("config.toml");
        for (result, status) in [
            (Ok((Some(0), "installed".to_string())), "succeeded"),
            (Ok((None, String::new())), "cancelled"),
            (Ok((Some(1), String::new())), "cancelled"),
            (Err("stopped".to_string()), "cancelled"),
        ] {
            let installer = Installer::default();
            let (snapshot, cancelled) = installer
                .reserve("uv", "Install uv".into(), true)
                .expect("reserve");
            installer.cancel(&snapshot.id).expect("cancel");
            installer.complete(&config, &snapshot.id, result, cancelled.is_cancelled());
            assert_eq!(
                installer.status(&snapshot.id).expect("status").status,
                status
            );
        }
    }

    #[cfg(windows)]
    fn windows_descendant_command(marker: &Path, started: Option<&Path>) -> CommandSpec {
        use base64::Engine;
        let script = format!(
            "Start-Sleep -Milliseconds 1500; Set-Content -LiteralPath '{}' -Value escaped",
            marker.display().to_string().replace('\'', "''")
        );
        let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        let mut script = format!(
            "$start = New-Object System.Diagnostics.ProcessStartInfo; $start.FileName = 'powershell.exe'; $start.Arguments = '-NoProfile -NonInteractive -EncodedCommand {encoded}'; $start.UseShellExecute = $false; $start.CreateNoWindow = $true; $child = [System.Diagnostics.Process]::Start($start); Write-Output ('ready:' + $child.Id)"
        );
        if let Some(started) = started {
            script.push_str(&format!(
                "; Set-Content -LiteralPath '{}' -Value $child.Id; Start-Sleep -Seconds 30",
                started.display().to_string().replace('\'', "''")
            ));
        }
        CommandSpec {
            program: "powershell.exe".into(),
            args: vec![
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-Command".into(),
                script,
            ],
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_completed_installer_terminates_background_helpers() {
        let directory = tempfile::tempdir().expect("tempdir");
        let marker = directory.path().join("escaped.txt");
        let result = run_command(
            &windows_descendant_command(&marker, None),
            &Cancellation::default(),
        )
        .await
        .expect("installer command");
        assert_eq!(result.0, Some(0));
        assert!(result.1.contains("ready:"), "helper was spawned");
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(
            !marker.exists(),
            "background helper escaped completed installer"
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_cancelled_installer_terminates_descendants() {
        let directory = tempfile::tempdir().expect("tempdir");
        let marker = directory.path().join("escaped.txt");
        let started = directory.path().join("started.pid");
        let command = windows_descendant_command(&marker, Some(&started));
        let cancellation = Arc::new(Cancellation::default());
        let child_cancellation = cancellation.clone();
        let task = tokio::spawn(async move { run_command(&command, &child_cancellation).await });
        let spawned = tokio::time::timeout(Duration::from_secs(15), async {
            while !started.is_file() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .is_ok();
        cancellation.cancel();
        let result = tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .expect("cancel settled")
            .expect("installer task")
            .expect("installer command");
        assert!(spawned, "parent reached descendant startup");
        assert_ne!(result.0, Some(0));
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(!marker.exists(), "helper escaped cancelled installer");
    }
}
