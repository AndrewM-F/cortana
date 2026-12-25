use super::*;
use cortana::connectors::SourceStop;
#[cfg(all(windows, not(test)))]
use cortana_process_job::JobObject;

pub(super) fn cleanup_connector_spools(data_dir: &std::path::Path) -> Result<usize> {
    let staging = prepare_connector_staging(data_dir, false)?;
    if !staging.is_dir() {
        return Ok(0);
    }
    let mut removed = 0;
    for entry in std::fs::read_dir(&staging)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if entry.file_type()?.is_file()
            && name.starts_with("connector-")
            && (name.ends_with(".jsonl") || name.ends_with(".stderr"))
        {
            std::fs::remove_file(entry.path())?;
            removed += 1;
        }
    }
    if removed > 0 {
        tracing::info!(removed, "removed stale connector spools");
    }
    Ok(removed)
}

pub(super) fn validate_connector_spool(
    spool: &std::path::Path,
    source: &SourceConfig,
    control: &SourceControl<'_>,
) -> Result<SyncScope> {
    let maximum_spool_bytes = maximum_connector_spool_bytes(&control.limits);
    let spool_bytes = std::fs::metadata(spool)?.len();
    anyhow::ensure!(
        spool_bytes <= maximum_spool_bytes,
        SourceStop::BudgetExceeded(format!(
            "source {} spool exceeds the {} byte safety bound",
            source.name, maximum_spool_bytes
        ))
    );
    let reader = std::io::BufReader::new(std::fs::File::open(spool)?);
    let mut documents = 0_usize;
    let mut content_bytes = 0_u64;
    let mut source_ids = BTreeSet::new();
    for line in reader.lines() {
        control.check(&source.name)?;
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let document: Document = serde_json::from_str(&line)
            .with_context(|| format!("connector {} emitted invalid Document JSONL", source.name))?;
        documents = documents.saturating_add(1);
        content_bytes =
            content_bytes.saturating_add(u64::try_from(document.content.len()).unwrap_or(u64::MAX));
        anyhow::ensure!(
            documents <= control.limits.max_documents,
            SourceStop::BudgetExceeded(format!(
                "source {} exceeds the {} document budget",
                source.name, control.limits.max_documents
            ))
        );
        anyhow::ensure!(
            content_bytes <= control.limits.max_bytes,
            SourceStop::BudgetExceeded(format!(
                "source {} exceeds the {} byte budget",
                source.name, control.limits.max_bytes
            ))
        );
        anyhow::ensure!(
            !document.source_id.trim().is_empty(),
            "connector {} emitted an empty source identity",
            source.name
        );
        // All rows are normalized to the configured source before storage.
        anyhow::ensure!(
            source_ids.insert(document.source_id),
            "connector {} emitted a duplicate source identity",
            source.name
        );
    }
    tracing::info!(
        source = source.name,
        documents,
        content_bytes,
        "connector source passed ingestion preflight"
    );
    Ok(SyncScope {
        seen: Vec::new(),
        documents,
        bytes: content_bytes,
        secret_paths_skipped: 0,
    })
}

// Owns staging and the running child until a successful result is handed off.
// Drop also runs when an async task is aborted, where async cleanup is unavailable.
struct ConnectorProcessGuard {
    child: Option<tokio::process::Child>,
    #[cfg(all(any(unix, windows), not(test)))]
    gate: Option<tokio::process::ChildStdin>,
    spool: PathBuf,
    diagnostics: PathBuf,
    #[cfg(all(unix, not(test)))]
    status_file: PathBuf,
    #[cfg(unix)]
    group_id: Option<u32>,
    #[cfg(unix)]
    group_marker: Option<PathBuf>,
    #[cfg(all(windows, not(test)))]
    job: Option<JobObject>,
    completed: bool,
}

/// Terminates a connector's Job Object and waits (up to 5 s) for it to
/// empty, polling with an async sleep so the wait never blocks a runtime
/// worker thread.
#[cfg(all(windows, not(test)))]
async fn terminate_job(job: &JobObject) -> bool {
    if job.terminate_members().is_err() {
        return false;
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        match job.active_processes() {
            Ok(0) => return true,
            Err(_) => return false,
            Ok(_) if tokio::time::Instant::now() >= deadline => return false,
            Ok(_) => tokio::time::sleep(Duration::from_millis(10)).await,
        }
    }
}

impl Drop for ConnectorProcessGuard {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        if let Some(mut child) = self.child.take() {
            #[cfg(unix)]
            self.kill_owned_group();
            let _ = child.start_kill();
            drop(child);
        }
        let _ = std::fs::remove_file(&self.spool);
        let _ = std::fs::remove_file(&self.diagnostics);
        #[cfg(all(unix, not(test)))]
        let _ = std::fs::remove_file(&self.status_file);
    }
}

impl ConnectorProcessGuard {
    #[cfg(all(unix, not(test)))]
    async fn release_gate(&mut self) -> Result<()> {
        let gate = self
            .gate
            .as_mut()
            .context("connector supervisor has no startup gate")?;
        gate.write_all(&[1])
            .await
            .context("release connector startup gate")?;
        Ok(())
    }

    #[cfg(all(windows, not(test)))]
    async fn assign_job_before_releasing_gate(&mut self) -> Result<()> {
        let child = self
            .child
            .as_ref()
            .context("connector supervisor is missing")?;
        let process = child
            .raw_handle()
            .context("connector supervisor exited before Job Object assignment")?;
        // The retained child owns this handle until synchronous assignment returns.
        let process = unsafe { std::os::windows::io::BorrowedHandle::borrow_raw(process) };
        let job = self.job.as_ref().context("connector has no Job Object")?;
        let gate = self
            .gate
            .as_mut()
            .context("connector supervisor has no startup gate")?;
        let release = job
            .assign_before_release(process, async {
                gate.write_all(&[1])
                    .await
                    .context("release connector startup gate")
            })
            .context("assign connector supervisor to its Job Object")?;
        release.await
    }

    #[cfg(unix)]
    fn register_group(&mut self, registry: Option<&Path>, pid: Option<u32>) -> Result<()> {
        let Some(registry) = registry else {
            return Ok(());
        };
        let Some(pid) = pid.filter(|pid| *pid > 0 && *pid <= i32::MAX as u32) else {
            anyhow::bail!("connector process has no valid process-group ID");
        };
        let _lock = lock_connector_group_registry(registry)?;
        anyhow::ensure!(
            !registry.join(".closed").exists(),
            "connector process registry is shutting down"
        );
        let marker = registry.join(pid.to_string());
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&marker)
            .with_context(|| format!("register connector process group {pid}"))?;
        self.group_marker = Some(marker);
        writeln!(file, "{pid}")?;
        Ok(())
    }

    #[cfg(unix)]
    fn kill_owned_group(&mut self) -> bool {
        if let Some(marker) = self.group_marker.take() {
            let Some(registry) = marker.parent() else {
                return false;
            };
            for _ in 0..10 {
                match lock_connector_group_registry(registry) {
                    Ok(_lock) => {
                        if marker.exists() {
                            kill_connector_group(self.group_id);
                            let _ = std::fs::remove_file(marker);
                        }
                        return true;
                    }
                    Err(_) if !marker.exists() => return true,
                    Err(_) => std::thread::sleep(Duration::from_millis(10)),
                }
            }
            self.group_marker = Some(marker);
            false
        } else {
            kill_connector_group(self.group_id);
            true
        }
    }

    #[cfg(all(unix, not(test)))]
    async fn finish(&mut self) {
        // The supervisor keeps the group leader alive until this point, so
        // process-group identity cannot be reused before cleanup completes.
        let group_cleaned = self.kill_owned_group();
        if !group_cleaned {
            // Closing the pipe asks the gated supervisor to finish its own
            // bounded cleanup before we wait for it.
            self.gate.take();
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.wait().await;
        }
        self.gate.take();
        let _ = std::fs::remove_file(&self.status_file);
        self.completed = true;
    }

    async fn terminate(&mut self) {
        #[cfg(unix)]
        let group_cleaned = self.kill_owned_group();
        #[cfg(all(windows, not(test)))]
        let group_cleaned = match self.job.as_ref() {
            Some(job) => terminate_job(job).await,
            None => false,
        };
        #[cfg(any(all(windows, test), all(not(unix), not(windows))))]
        let group_cleaned = false;

        #[cfg(all(windows, not(test)))]
        if !group_cleaned {
            // Closing the kill-on-close handle is the bounded fallback if the
            // explicit TerminateJobObject call failed.
            self.job.take();
        }

        if !group_cleaned {
            // If registry locking failed, closing the liveness pipe lets the
            // supervisor perform its own bounded process-group cleanup.
            #[cfg(all(unix, not(test)))]
            self.gate.take();
            #[cfg(all(unix, test))]
            kill_connector_group(self.group_id);
        }

        if let Some(mut child) = self.child.take() {
            #[cfg(any(all(windows, test), all(not(unix), not(windows))))]
            let _ = child.start_kill();
            let _ = child.wait().await;
        }

        #[cfg(all(unix, not(test)))]
        self.gate.take();
        #[cfg(unix)]
        {
            // The marker was removed before signaling (or the supervisor
            // took over after gate closure). Drop must not signal this ID
            // again after the supervisor is reaped.
            self.group_id = None;
            self.group_marker = None;
        }
    }

    #[cfg(all(windows, not(test)))]
    async fn finish(&mut self) {
        // Closing a kill-on-close job also stops descendants left behind by a
        // connector that exited normally.
        self.job.take();
        if let Some(mut child) = self.child.take() {
            let _ = child.wait().await;
        }
        self.gate.take();
        self.completed = true;
    }

    #[cfg(all(unix, test))]
    fn complete(&mut self) {
        let _ = self.kill_owned_group();
        self.completed = true;
    }
}

#[cfg(all(windows, test))]
#[tokio::test]
async fn terminate_direct_windows_test_connector_reaps_child() {
    let directory = tempfile::tempdir().unwrap();
    let spool = directory.path().join("connector.synthetic.jsonl");
    let diagnostics = directory.path().join("connector.synthetic.stderr");
    std::fs::write(&spool, b"").unwrap();
    std::fs::write(&diagnostics, b"").unwrap();
    let child = ProcessCommand::new("cmd.exe")
        .args(["/D", "/C", "set /P cortana_synthetic=waiting"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut guard = ConnectorProcessGuard {
        child: Some(child),
        spool: spool.clone(),
        diagnostics: diagnostics.clone(),
        completed: false,
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(guard.child.as_mut().unwrap().try_wait().unwrap().is_none());
    tokio::time::timeout(Duration::from_secs(2), guard.terminate())
        .await
        .expect("direct test connector must be killed and reaped");
    assert!(guard.child.is_none());
    drop(guard);
    assert!(!spool.exists());
    assert!(!diagnostics.exists());
}

#[cfg(unix)]
fn kill_connector_group(pid: Option<u32>) {
    if let Some(pid) = pid.filter(|pid| *pid > 0 && *pid <= i32::MAX as u32) {
        // SAFETY: connector children are launched into a process group whose
        // leader is this PID; the group contains no sibling connector work.
        unsafe {
            let _ = libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
}

pub(super) async fn run_connector_to_spool(
    config: &Config,
    source: &SourceConfig,
    control: &SourceControl<'_>,
    document_cap: Option<usize>,
    no_cache: bool,
) -> Result<(PathBuf, PathBuf)> {
    let command = configured_connector_command(config, source, document_cap, no_cache)?;
    run_spooled_command(config, source, control, command).await
}

pub(super) async fn run_spooled_command(
    config: &Config,
    source: &SourceConfig,
    control: &SourceControl<'_>,
    mut command: Vec<String>,
) -> Result<(PathBuf, PathBuf)> {
    anyhow::ensure!(
        !command.is_empty(),
        "connector command for {} is empty",
        source.name
    );
    let timeout = Duration::from_secs(config.connectors.timeout_seconds.max(1))
        .min(control.remaining(&source.name)?);
    let started = std::time::Instant::now();
    let staging = prepare_connector_staging(&config.data_dir, true)?;
    let identifier = uuid::Uuid::new_v4();
    let spool = staging.join(format!("connector-{identifier}.jsonl"));
    let diagnostics = staging.join(format!("connector-{identifier}.stderr"));
    #[cfg(all(unix, not(test)))]
    let status_file = Some(staging.join(format!("connector-{identifier}.status")));
    #[cfg(all(unix, test))]
    let status_file: Option<PathBuf> = None;
    #[cfg(all(windows, not(test)))]
    let windows_supervisor = std::env::current_exe().context("locate connector supervisor")?;
    #[cfg(all(windows, not(test)))]
    let windows_job = JobObject::new().context("create connector Job Object")?;
    let stdout = private_file(&spool)?;
    let stderr = match private_file(&diagnostics) {
        Ok(file) => file,
        Err(error) => {
            drop(stdout);
            let _ = std::fs::remove_file(&spool);
            return Err(error);
        }
    };
    #[cfg(all(unix, not(test)))]
    match private_file(status_file.as_ref().expect("production status file")) {
        Ok(file) => drop(file),
        Err(error) => {
            drop(stdout);
            drop(stderr);
            let _ = std::fs::remove_file(&spool);
            let _ = std::fs::remove_file(&diagnostics);
            return Err(error);
        }
    }
    #[cfg(unix)]
    let registry = std::env::var_os(CONNECTOR_GROUPS_ENV)
        .map(PathBuf::from)
        .or_else(|| {
            config
                .environment
                .get(CONNECTOR_GROUPS_ENV)
                .map(PathBuf::from)
        });
    let executable = command.remove(0);
    #[cfg(all(unix, not(test)))]
    let mut process = {
        let supervisor = std::env::current_exe().context("locate connector supervisor")?;
        ProcessCommand::new(supervisor)
    };
    #[cfg(all(unix, test))]
    let mut process = ProcessCommand::new(&executable);
    #[cfg(all(windows, not(test)))]
    let mut process = ProcessCommand::new(windows_supervisor);
    #[cfg(all(windows, test))]
    let mut process = ProcessCommand::new(&executable);
    #[cfg(all(not(unix), not(windows)))]
    let mut process = ProcessCommand::new(&executable);
    #[cfg(all(unix, not(test)))]
    process
        .arg(CONNECTOR_SUPERVISOR_ARG)
        .arg(status_file.as_ref().expect("production status file"))
        .arg(&executable)
        .args(&command)
        .envs(&config.environment)
        .stdin(Stdio::piped())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .kill_on_drop(true);
    #[cfg(all(unix, test))]
    process
        .args(&command)
        .envs(&config.environment)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .kill_on_drop(true);
    #[cfg(all(windows, not(test)))]
    process
        .arg(CONNECTOR_SUPERVISOR_ARG)
        .arg(&executable)
        .args(&command)
        .envs(&config.environment)
        .env_remove(DESKTOP_STARTUP_GATE_ENV)
        .stdin(Stdio::piped())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .kill_on_drop(true);
    #[cfg(all(windows, test))]
    process
        .args(&command)
        .envs(&config.environment)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .kill_on_drop(true);
    #[cfg(all(not(unix), not(windows)))]
    process
        .args(&command)
        .envs(&config.environment)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .kill_on_drop(true);
    #[cfg(unix)]
    // This descriptor belongs to the desktop CLI, not to connector
    // supervisors or external connector programs.
    process.env_remove(PARENT_LIVENESS_FD_ENV);
    #[cfg(unix)]
    if let Some(registry) = registry.as_deref() {
        process.env(CONNECTOR_GROUPS_ENV, registry);
    }
    #[cfg(unix)]
    // Every connector owns a separate group. This lets task cancellation stop
    // one connector without signaling siblings or the Desktop wrapper group.
    process.process_group(0);
    if let Err(error) = control.check(&source.name) {
        drop(process);
        let _ = std::fs::remove_file(&spool);
        let _ = std::fs::remove_file(&diagnostics);
        #[cfg(unix)]
        if let Some(path) = &status_file {
            let _ = std::fs::remove_file(path);
        }
        return Err(error);
    }
    let child = process
        .spawn()
        .with_context(|| format!("failed to run connector command {executable}"));
    drop(process);
    let child = match child {
        Ok(child) => child,
        Err(error) => {
            let _ = std::fs::remove_file(&spool);
            let _ = std::fs::remove_file(&diagnostics);
            #[cfg(unix)]
            if let Some(path) = &status_file {
                let _ = std::fs::remove_file(path);
            }
            return Err(error);
        }
    };
    #[cfg(all(any(unix, windows), not(test)))]
    let mut child = child;
    let mut guard = ConnectorProcessGuard {
        #[cfg(unix)]
        group_id: child.id(),
        #[cfg(all(any(unix, windows), not(test)))]
        gate: child.stdin.take(),
        child: Some(child),
        spool: spool.clone(),
        diagnostics: diagnostics.clone(),
        #[cfg(all(unix, not(test)))]
        status_file: status_file
            .as_ref()
            .expect("production status file")
            .clone(),
        #[cfg(unix)]
        group_marker: None,
        #[cfg(all(windows, not(test)))]
        job: Some(windows_job),
        completed: false,
    };
    #[cfg(unix)]
    guard.register_group(registry.as_deref(), guard.group_id)?;
    #[cfg(all(windows, not(test)))]
    guard.assign_job_before_releasing_gate().await?;
    #[cfg(all(unix, not(test)))]
    guard.release_gate().await?;
    let maximum_spool_bytes = maximum_connector_spool_bytes(&control.limits);
    const MAXIMUM_DIAGNOSTIC_BYTES: u64 = 16 * 1024 * 1024;
    let status_success = loop {
        if control.cancellation.is_requested() {
            guard.terminate().await;
            let _ = std::fs::remove_file(&spool);
            let _ = std::fs::remove_file(&diagnostics);
            anyhow::bail!(SourceStop::Cancelled(format!(
                "connector {} cancelled before reconciliation",
                source.name
            )));
        }
        let spool_bytes = std::fs::metadata(&spool).map_or(0, |metadata| metadata.len());
        let diagnostic_bytes = std::fs::metadata(&diagnostics).map_or(0, |metadata| metadata.len());
        if spool_bytes > maximum_spool_bytes || diagnostic_bytes > MAXIMUM_DIAGNOSTIC_BYTES {
            guard.terminate().await;
            let _ = std::fs::remove_file(&spool);
            let _ = std::fs::remove_file(&diagnostics);
            anyhow::bail!(SourceStop::BudgetExceeded(format!(
                "connector {} exceeded its live output safety bound",
                source.name
            )));
        }
        #[cfg(all(unix, not(test)))]
        if let Ok(value) =
            std::fs::read_to_string(status_file.as_ref().expect("production status file"))
            && let Ok(code) = value.trim().parse::<i32>()
        {
            guard.finish().await;
            break code == 0;
        }
        match guard.child.as_mut().expect("connector child").try_wait() {
            Ok(Some(status)) => {
                #[cfg(all(unix, not(test)))]
                {
                    guard.finish().await;
                    anyhow::bail!("connector supervisor exited before reporting status: {status}");
                }
                #[cfg(any(not(unix), test))]
                {
                    #[cfg(all(unix, test))]
                    guard.complete();
                    #[cfg(all(windows, not(test)))]
                    guard.finish().await;
                    break status.success();
                }
            }
            Ok(None) => {}
            Err(error) => {
                guard.terminate().await;
                let _ = std::fs::remove_file(&spool);
                let _ = std::fs::remove_file(&diagnostics);
                return Err(error).context("failed to poll connector process");
            }
        }
        if started.elapsed() >= timeout {
            guard.terminate().await;
            let _ = std::fs::remove_file(&spool);
            let _ = std::fs::remove_file(&diagnostics);
            anyhow::bail!(SourceStop::BudgetExceeded(format!(
                "connector {} timed out after {} seconds",
                source.name,
                timeout.as_secs()
            )));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    if !status_success {
        // Only the first 16,384 characters are reported; never load an
        // arbitrarily large diagnostics file to find them.
        let message = std::fs::File::open(&diagnostics)
            .and_then(|file| {
                let mut bytes = Vec::new();
                std::io::Read::read_to_end(&mut std::io::Read::take(file, 64 * 1024), &mut bytes)?;
                Ok(String::from_utf8_lossy(&bytes).into_owned())
            })
            .unwrap_or_default();
        let _ = std::fs::remove_file(&spool);
        let _ = std::fs::remove_file(&diagnostics);
        let message = message.trim().chars().take(16_384).collect::<String>();
        let failure = format!("connector {} failed: {message}", source.name);
        if connector_ran_out(&message) {
            anyhow::bail!(SourceStop::BudgetExceeded(failure));
        }
        anyhow::bail!(failure);
    }
    #[cfg(any(not(unix), test))]
    {
        guard.completed = true;
    }
    Ok((spool, diagnostics))
}

/// Whether a failed connector gave up at one of its own limits. A connector is
/// a separate program, so its message is all there is to go by: only its last
/// line, which states the error, and only the phrases connectors use. The bare
/// word "budget" may be the name of a repository or a channel.
pub(super) fn connector_ran_out(message: &str) -> bool {
    const PHRASES: [&str; 8] = [
        "budget exceeded",
        "budget exhausted",
        "budget of ",
        "byte budget",
        "time budget",
        "wait budget",
        "safety bound",
        "timed out after ",
    ];
    let line = message
        .lines()
        .next_back()
        .unwrap_or_default()
        .to_lowercase();
    PHRASES.iter().any(|phrase| line.contains(phrase))
}

fn prepare_connector_staging(data_dir: &std::path::Path, create: bool) -> Result<PathBuf> {
    reject_symlink_path(data_dir)?;
    let staging = data_dir.join("staging");
    reject_symlink_path(&staging)?;
    if create {
        std::fs::create_dir_all(&staging)?;
    }
    for path in [data_dir, staging.as_path()] {
        let metadata = match std::fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && !create => continue,
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("inspect connector staging directory {}", path.display())
                });
            }
        };
        anyhow::ensure!(
            metadata.is_dir(),
            "connector staging path is not a directory: {}",
            path.display()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            anyhow::ensure!(
                metadata.uid() == unsafe { libc::geteuid() },
                "connector staging path is not owned by the current user: {}",
                path.display()
            );
            if create {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
            }
        }
    }
    Ok(staging)
}

pub(super) fn reject_symlink_path(path: &std::path::Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => anyhow::ensure!(
            !metadata.file_type().is_symlink(),
            "refusing to use symlinked connector staging path {}",
            path.display()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

/// Write a private file the user asked for. A file that is replaced stays
/// whole until the new one is complete on disk, so a full disk or an error
/// half way never costs the old copy.
pub(super) fn publish_private_file(
    path: &std::path::Path,
    replace: bool,
    what: &str,
    write: impl FnOnce(&mut dyn Write) -> Result<()>,
) -> Result<()> {
    let existing = match std::fs::symlink_metadata(path) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    if replace && existing.as_ref().is_some_and(|old| old.is_file()) {
        let directory = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(std::path::Path::new("."));
        // Created readable by its owner only, and removed if anything fails.
        let mut file = tempfile::Builder::new()
            .prefix(".cortana-export-")
            .tempfile_in(directory)
            .with_context(|| format!("failed to create {what} {}", path.display()))?;
        write_and_sync(file.as_file_mut(), write)
            .with_context(|| format!("failed to write {what} {}", path.display()))?;
        file.persist(path)
            .with_context(|| format!("failed to replace {what} {}", path.display()))?;
        return Ok(());
    }

    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    // With `replace`, what exists here is a device or a pipe: write into it.
    if existing.is_none() || !replace {
        options.create_new(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    configure_no_follow(&mut options);
    let mut file = options
        .open(path)
        .with_context(|| format!("failed to create {what} {}", path.display()))?;
    let written = if existing.is_none() {
        write_and_sync(&mut file, write)
    } else {
        write(&mut file)
    };
    if written.is_err() && existing.is_none() {
        drop(file);
        let _ = std::fs::remove_file(path);
    }
    written.with_context(|| format!("failed to write {what} {}", path.display()))
}

fn write_and_sync(
    file: &mut std::fs::File,
    write: impl FnOnce(&mut dyn Write) -> Result<()>,
) -> Result<()> {
    let mut writer = std::io::BufWriter::new(&mut *file);
    write(&mut writer)?;
    writer.flush()?;
    drop(writer);
    file.sync_all()?;
    Ok(())
}

fn maximum_connector_spool_bytes(limits: &SourceLimits) -> u64 {
    limits.max_bytes.saturating_add(
        u64::try_from(limits.max_documents)
            .unwrap_or(u64::MAX)
            .saturating_mul(64 * 1024),
    )
}

pub(super) fn private_file(path: &std::path::Path) -> Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    configure_no_follow(&mut options);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .with_context(|| format!("failed to create private spool {}", path.display()))
}

#[cfg(unix)]
pub(super) fn configure_no_follow(options: &mut std::fs::OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;
    options.custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
}

#[cfg(not(unix))]
pub(super) fn configure_no_follow(_options: &mut std::fs::OpenOptions) {}

pub(super) fn configured_connector_command(
    config: &Config,
    source: &SourceConfig,
    max_documents: Option<usize>,
    no_cache: bool,
) -> Result<Vec<String>> {
    let command = if source.kind == "external" {
        // Arbitrary external commands keep the plain contract: one JSON
        // object per line on stdout, no connector-specific flags appended.
        anyhow::ensure!(
            !source.command.is_empty(),
            "external source {} requires command",
            source.name
        );
        source.command.clone()
    } else {
        let mut command = config.connectors.command.clone();
        command.extend([
            "--project".into(),
            source.project.clone(),
            "--cache-dir".into(),
            config
                .data_dir
                .join("connector-cache")
                .join(&source.name)
                .display()
                .to_string(),
        ]);
        if let Some(max_documents) = max_documents {
            // Root-level connector options and must precede the subcommand for
            // argparse to accept them. Validation disables persistent caches
            // because a read-only probe must not mutate a partial snapshot;
            // bounded sync passes the same cap without --no-cache so real
            // ingestion still reads and extends the derived caches.
            if no_cache {
                command.push("--no-cache".into());
            }
            command.extend(["--max-documents".into(), max_documents.to_string()]);
        }
        command.push(source.kind.clone());
        connector_arguments(&mut command, source)?;
        if let Some(max_documents) = max_documents {
            // Drive also needs an explicit subcommand cap because it downloads
            // a whole listing page before yielding JSONL; without this, a
            // bounded run can fetch 1,000 files and hit the wall-clock or live
            // output safety bound before the first permitted document is
            // consumed.
            if source.kind == "google-drive" {
                command.extend(["--max-documents".into(), max_documents.to_string()]);
            }
        }
        command
    };
    anyhow::ensure!(
        !command.is_empty(),
        "connector command for {} is empty",
        source.name
    );
    Ok(command)
}

/// The label a permission-mapped Drive file gets when its sharing could not
/// be mapped. No principal holds it unless an administrator grants it.
pub(super) const DRIVE_RESTRICTED_ACL: &str = "google-drive:restricted";

pub(super) fn normalize_documents(documents: &mut [Document], source: &SourceConfig) {
    let canonical = canonical_source(source);
    for document in documents {
        let connector_kind = document.source.clone();
        document.source.clone_from(&canonical);
        document.project.clone_from(&source.project);
        if document.acl.is_empty() {
            // A Drive file mapped from its sharing always carries a label;
            // an empty one means the mapping did not run, so it stays hidden.
            document.acl = if source.permission_acl {
                vec![DRIVE_RESTRICTED_ACL.into()]
            } else {
                source.effective_acl()
            };
        }
        if !document.metadata.is_object() {
            document.metadata = serde_json::json!({});
        }
        let metadata = document
            .metadata
            .as_object_mut()
            .expect("metadata was normalized to an object");
        metadata
            .entry("connector_kind")
            .or_insert(serde_json::Value::String(connector_kind));
        metadata
            .entry("configured_source")
            .or_insert(serde_json::Value::String(source.name.clone()));
    }
}

fn connector_arguments(command: &mut Vec<String>, source: &SourceConfig) -> Result<()> {
    if let Some(root) = &source.root {
        command.extend(["--root".into(), root.display().to_string()]);
    }
    if source.kind == "apple-notes" {
        for folder in &source.folders {
            command.extend(["--folder".into(), folder.clone()]);
        }
        for folder in &source.exclude_folders {
            command.extend(["--exclude-folder".into(), folder.clone()]);
        }
    }
    for channel in &source.channels {
        command.extend(["--channel".into(), channel.clone()]);
    }
    for repository in &source.repositories {
        command.extend(["--repo".into(), repository.clone()]);
    }
    if source.kind != "discord"
        && let Some(token_env) = &source.token_env
    {
        command.extend(["--token-env".into(), token_env.clone()]);
    }
    if let Some(token) = &source.token {
        command.extend(["--token".into(), token.display().to_string()]);
    }
    if source.kind == "discord" {
        anyhow::ensure!(
            source.token_env.is_none(),
            "Discord sources cannot use token_env; configure Desktop RPC paths"
        );
        let client = source
            .oauth_client
            .as_ref()
            .context("Discord source requires an OAuth client path")?;
        anyhow::ensure!(
            source.token.is_some(),
            "Discord source requires a private token path"
        );
        command.extend(["--oauth-client".into(), client.display().to_string()]);
    }
    if let Some(query) = &source.query {
        command.extend(["--query".into(), query.clone()]);
    }
    for label in &source.labels {
        command.extend(["--label".into(), label.clone()]);
    }
    if let Some(max_content_chars) = source.max_content_chars {
        anyhow::ensure!(
            source.kind == "google-drive",
            "source {} only supports max_content_chars for google-drive",
            source.name
        );
        anyhow::ensure!(
            max_content_chars > 0,
            "source {} requires max_content_chars greater than zero",
            source.name
        );
        command.extend(["--max-content-chars".into(), max_content_chars.to_string()]);
    }
    if source.kind == "website" {
        for url in &source.urls {
            command.extend(["--url".into(), url.clone()]);
        }
        for domain in &source.allowed_domains {
            command.extend(["--allow-domain".into(), domain.clone()]);
        }
        // The page budget follows the source's document budget. Byte budgets
        // stay the crawler's own: they count fetched HTML, which is larger
        // than the indexed text the host's byte budget counts.
        if let Some(max_documents) = source.max_documents {
            command.extend(["--max-pages".into(), max_documents.to_string()]);
        }
    }
    if source.permission_acl {
        anyhow::ensure!(
            source.kind == "google-drive",
            "source {} only supports permission_acl for google-drive",
            source.name
        );
        command.push("--permission-acl".into());
    }
    anyhow::ensure!(
        source.kind != "website" || !source.urls.is_empty(),
        "source {} requires at least one sitemap or page URL",
        source.name
    );
    anyhow::ensure!(
        !matches!(source.kind.as_str(), "slack" | "discord") || !source.channels.is_empty(),
        "source {} requires at least one channel",
        source.name
    );
    anyhow::ensure!(
        !matches!(
            source.kind.as_str(),
            "github" | "gitlab" | "gitlab-activity"
        ) || !source.repositories.is_empty(),
        "source {} requires at least one repository",
        source.name
    );
    Ok(())
}

pub(crate) fn canonical_source(source: &SourceConfig) -> String {
    source.source.as_deref().unwrap_or(&source.name).into()
}
