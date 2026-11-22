//! The bundled `cortana` command-line runtime, which the Electrobun shell ships
//! beside the bridge (`Resources/app/sidecars`, where the host resolves it with
//! the framework's `packagedSidecarPath`).
//!
//! Every command runs with `CORTANA_DESKTOP_PROCESS_GROUP=1`. The CLI owns its
//! process group; each connector gets a private group recorded in a per-command
//! registry so cancellation can stop its descendants without affecting sibling
//! connector work.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

#[cfg(unix)]
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(windows)]
use cortana_process_job::JobObject;
#[cfg(windows)]
use tokio::io::AsyncWriteExt;
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::{Child, Command},
    sync::{mpsc, oneshot},
    task::JoinHandle,
};

/// Environment variable that asks the CLI to lead its own process group.
pub const PROCESS_GROUP_ENV: &str = "CORTANA_DESKTOP_PROCESS_GROUP";
/// Private directory where the CLI registers independently owned connector
/// process groups so its desktop wrapper can stop them during teardown.
#[cfg(unix)]
const CONNECTOR_GROUPS_ENV: &str = "CORTANA_CONNECTOR_GROUPS_DIR";
#[cfg(unix)]
const PARENT_LIVENESS_FD_ENV: &str = "CORTANA_DESKTOP_PARENT_LIVENESS_FD";
#[cfg(windows)]
const STARTUP_GATE_ENV: &str = "CORTANA_DESKTOP_STARTUP_GATE";

#[cfg(unix)]
static GROUP_REGISTRY_ID: AtomicU64 = AtomicU64::new(0);
#[cfg(unix)]
const GROUP_REGISTRY_PREFIX: &str = "cortana-groups-";

struct ProcessGroupRegistry {
    path: PathBuf,
    #[cfg(unix)]
    parent_liveness_read: Option<std::os::unix::net::UnixStream>,
    #[cfg(unix)]
    _parent_liveness_write: std::os::unix::net::UnixStream,
    #[cfg(windows)]
    job: JobObject,
}

impl ProcessGroupRegistry {
    #[cfg(unix)]
    fn new() -> std::io::Result<Self> {
        let (parent_liveness_read, parent_liveness_write) = std::os::unix::net::UnixStream::pair()?;
        let parent_liveness_read = duplicate_above_standard_streams(parent_liveness_read)?;
        let parent_liveness_write = duplicate_above_standard_streams(parent_liveness_write)?;
        let parent = std::env::temp_dir();
        let pid = std::process::id();
        static SWEPT: std::sync::Once = std::sync::Once::new();
        SWEPT.call_once(|| remove_stale_group_registries(&parent));
        loop {
            let id = GROUP_REGISTRY_ID.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!("{GROUP_REGISTRY_PREFIX}{pid}-{id}"));
            let result = {
                use std::os::unix::fs::DirBuilderExt;
                std::fs::DirBuilder::new().mode(0o700).create(&path)
            };
            match result {
                Ok(()) => {
                    return Ok(Self {
                        path,
                        parent_liveness_read: Some(parent_liveness_read),
                        _parent_liveness_write: parent_liveness_write,
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
    }

    #[cfg(windows)]
    fn new() -> std::io::Result<Self> {
        Ok(Self {
            path: PathBuf::new(),
            job: JobObject::new()?,
        })
    }

    #[cfg(all(not(unix), not(windows)))]
    fn new() -> std::io::Result<Self> {
        Ok(Self {
            path: PathBuf::new(),
        })
    }

    #[cfg(unix)]
    fn parent_liveness_fd(&self) -> std::io::Result<i32> {
        use std::os::fd::AsRawFd;
        self.parent_liveness_read
            .as_ref()
            .map(AsRawFd::as_raw_fd)
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "parent liveness pipe closed",
                )
            })
    }

    /// The child inherited the reader during spawn; close the parent's copy so
    /// only this process controls when the liveness pipe reaches EOF.
    #[cfg(unix)]
    fn parent_did_spawn(&mut self) {
        self.parent_liveness_read.take();
    }
}

#[cfg(unix)]
fn duplicate_above_standard_streams(
    stream: std::os::unix::net::UnixStream,
) -> std::io::Result<std::os::unix::net::UnixStream> {
    use std::os::fd::{AsRawFd, FromRawFd};

    // F_DUPFD_CLOEXEC atomically picks an unused descriptor >= 3 and keeps it
    // from leaking into unrelated children. The original may have landed on
    // stdin/stdout/stderr when the embedding host closed those descriptors.
    let fd = unsafe { libc::fcntl(stream.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3) };
    if fd == -1 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: fcntl returned a fresh descriptor for this socket endpoint.
    Ok(unsafe { std::os::unix::net::UnixStream::from_raw_fd(fd) })
}

impl Drop for ProcessGroupRegistry {
    fn drop(&mut self) {
        if !self.path.as_os_str().is_empty() {
            #[cfg(unix)]
            kill_registered_groups_until_clear(&self.path);
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

/// Remove the registries a desktop process that did not exit cleanly (and so
/// never ran [`ProcessGroupRegistry`]'s drop) left in `parent`: directories
/// named `cortana-groups-<pid>-<n>`, owned by this user, whose pid is gone.
#[cfg(unix)]
fn remove_stale_group_registries(parent: &Path) {
    use std::os::unix::fs::MetadataExt;
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    for entry in entries.flatten() {
        let Some(owner) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_prefix(GROUP_REGISTRY_PREFIX))
            .and_then(|rest| rest.split_once('-'))
            .filter(|(_, id)| id.parse::<u64>().is_ok())
            .and_then(|(pid, _)| pid.parse::<libc::pid_t>().ok())
            .filter(|pid| *pid > 0)
        else {
            continue;
        };
        let path = entry.path();
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !metadata.is_dir() || metadata.uid() != uid {
            continue;
        }
        // SAFETY: signal 0 only checks whether the pid exists.
        let alive = unsafe { libc::kill(owner, 0) } == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
        // Only the directory is removed: the group ids recorded in a dead
        // process's registry may since have been reused, so they are never
        // signalled.
        if !alive {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

#[cfg(unix)]
fn kill_registered_groups_until_clear(registry: &Path) {
    for _ in 0..10 {
        if !registry.exists() || kill_registered_groups(registry) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(unix)]
fn lock_process_group_registry(registry: &Path) -> std::io::Result<std::fs::File> {
    use fs2::FileExt;
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(registry.join(".lock"))?;
    for _ in 0..10 {
        match lock.try_lock_exclusive() {
            Ok(()) => return Ok(lock),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        "connector group registry lock timed out",
    ))
}

/// Base file name of the bundled runtime (`cortana.exe` on Windows).
pub const CLI_NAME: &str = "cortana";

/// How long output may keep arriving after the process exits.
const OUTPUT_DRAIN: Duration = Duration::from_secs(2);

/// The bundled runtime executable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CortanaCli {
    executable: PathBuf,
}

/// What a finished command wrote, each stream cut at the caller's bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliOutput {
    pub success: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Output and exit of a streaming command, in order: every chunk of both
/// streams is delivered before `Exited`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliEvent {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
    /// The exit code; `None` when a signal ended the process.
    Exited(Option<i32>),
    /// Waiting for the process failed; no `Exited` follows.
    Error(String),
}

/// Control over a streaming command started with [`CortanaCli::spawn`].
#[derive(Debug)]
pub struct CliProcess {
    #[cfg(unix)]
    pid: Option<u32>,
    #[cfg(unix)]
    group_registry: PathBuf,
    kill: Option<oneshot::Sender<()>>,
}

impl CortanaCli {
    pub fn new(executable: impl Into<PathBuf>) -> Self {
        Self {
            executable: executable.into(),
        }
    }

    /// `cortana[.exe]` beside the running executable. A test binary in
    /// cargo's `deps` directory looks one level up, next to the binaries cargo
    /// builds.
    pub fn beside_current_exe() -> Result<Self, String> {
        let executable = std::env::current_exe()
            .map_err(|error| format!("locate the running executable: {error}"))?;
        let directory = executable
            .parent()
            .ok_or_else(|| "the running executable has no directory".to_string())?;
        let directory = if directory.ends_with("deps") {
            directory.parent().unwrap_or(directory)
        } else {
            directory
        };
        Ok(Self::new(directory.join(file_name())))
    }

    pub fn executable(&self) -> &Path {
        &self.executable
    }

    fn command<I, S>(&self, args: I) -> std::io::Result<(Command, ProcessGroupRegistry)>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let registry = ProcessGroupRegistry::new()?;
        let mut command = Command::new(&self.executable);
        command
            .args(args)
            .env(PROCESS_GROUP_ENV, "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        {
            let parent_liveness_fd = registry.parent_liveness_fd().map_err(|error| {
                std::io::Error::other(format!("prepare parent liveness pipe: {error}"))
            })?;
            command
                // Keep the public API's historic EOF-on-stdin contract. The
                // parent lifetime signal uses its own inherited descriptor.
                .stdin(Stdio::null())
                .env(CONNECTOR_GROUPS_ENV, &registry.path)
                .env(PARENT_LIVENESS_FD_ENV, parent_liveness_fd.to_string())
                .process_group(0);
            use std::os::unix::process::CommandExt;
            // SAFETY: this only changes close-on-exec for an inherited pipe
            // descriptor using async-signal-safe fcntl in the post-fork child.
            unsafe {
                command.as_std_mut().pre_exec(move || {
                    let flags = libc::fcntl(parent_liveness_fd, libc::F_GETFD);
                    if flags == -1
                        || libc::fcntl(parent_liveness_fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC)
                            == -1
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        #[cfg(windows)]
        {
            // Never flash a console window from a GUI app.
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command
                .stdin(Stdio::piped())
                .creation_flags(CREATE_NO_WINDOW)
                .env(STARTUP_GATE_ENV, "1");
        }
        #[cfg(all(not(unix), not(windows)))]
        command.stdin(Stdio::null());
        Ok((command, registry))
    }

    /// Run a command to completion, keeping at most `max_output_bytes` of
    /// each stream. Stdin remains at EOF for compatibility with earlier
    /// releases. Past `limit` the process group is killed and the call fails.
    pub async fn run<I, S>(
        &self,
        args: I,
        max_output_bytes: usize,
        limit: Duration,
    ) -> Result<CliOutput, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.run_until(args, max_output_bytes, limit, std::future::pending())
            .await
    }

    /// Cancel an owned command and await its native cleanup before returning.
    pub(crate) async fn run_until<I, S, F>(
        &self,
        args: I,
        max_output_bytes: usize,
        limit: Duration,
        cancelled: F,
    ) -> Result<CliOutput, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
        F: std::future::Future<Output = ()>,
    {
        let (mut command, registry) = self
            .command(args)
            .map_err(|error| format!("prepare connector process registry: {error}"))?;
        #[cfg(unix)]
        let mut registry = registry;
        let mut child = command
            .spawn()
            .map_err(|error| format!("run bundled Cortana runtime: {error}"))?;
        #[cfg(unix)]
        registry.parent_did_spawn();
        #[cfg(windows)]
        {
            let process = child.raw_handle().ok_or_else(|| {
                "bundled Cortana runtime exited before job assignment".to_string()
            })?;
            // The owned child remains alive through synchronous job assignment.
            let process = unsafe { std::os::windows::io::BorrowedHandle::borrow_raw(process) };
            let release_gate = registry
                .job
                .assign_before_release(process, release_startup_gate(&mut child))
                .map_err(|error| format!("assign bundled Cortana runtime to its job: {error}"))?;
            release_gate
                .await
                .map_err(|error| format!("release bundled Cortana startup gate: {error}"))?;
        }
        let stdout = tokio::spawn(read_bounded(child.stdout.take(), max_output_bytes));
        let stderr = tokio::spawn(read_bounded(child.stderr.take(), max_output_bytes));
        let result = tokio::select! {
            biased;
            result = tokio::time::timeout(limit, child.wait()) => {
                result.map_err(|_| format!("bundled Cortana runtime timed out after {} seconds", limit.as_secs()))
                    .and_then(|status| status.map_err(|error| format!("run bundled Cortana runtime: {error}")))
            }
            () = cancelled => Err("bundled Cortana runtime cancelled".to_string()),
        };
        let status = match result {
            Ok(status) => status,
            Err(error) => {
                terminate_group(&mut child, &registry).await;
                stdout.abort();
                stderr.abort();
                return Err(error);
            }
        };
        let (stdout, stderr) = drain(stdout, stderr).await;
        Ok(CliOutput {
            success: status.success(),
            stdout: stdout.unwrap_or_default(),
            stderr: stderr.unwrap_or_default(),
        })
    }

    /// Start a long-running command and stream its output. The process ends
    /// when [`CliProcess::kill`] is called or the handle is dropped.
    pub fn spawn<I, S>(&self, args: I) -> Result<(CliProcess, mpsc::Receiver<CliEvent>), String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let (mut command, registry) = self
            .command(args)
            .map_err(|error| format!("prepare connector process registry: {error}"))?;
        #[cfg(unix)]
        let group_registry = registry.path.clone();
        #[cfg(unix)]
        let mut registry = registry;
        let mut child = command
            .spawn()
            .map_err(|error| format!("run bundled Cortana runtime: {error}"))?;
        #[cfg(unix)]
        registry.parent_did_spawn();
        #[cfg(windows)]
        let release_gate = {
            let process = child.raw_handle().ok_or_else(|| {
                "bundled Cortana runtime exited before job assignment".to_string()
            })?;
            // The owned child remains alive through synchronous job assignment.
            let process = unsafe { std::os::windows::io::BorrowedHandle::borrow_raw(process) };
            let startup_gate = child.stdin.take();
            registry
                .job
                .assign_before_release(process, release_startup_gate_writer(startup_gate))
                .map_err(|error| format!("assign bundled Cortana runtime to its job: {error}"))?
        };
        #[cfg(unix)]
        let pid = child.id();
        let (sender, receiver) = mpsc::channel(64);
        let (kill, killed) = oneshot::channel();
        let stdout = tokio::spawn(forward(
            child.stdout.take(),
            sender.clone(),
            CliEvent::Stdout,
        ));
        let stderr = tokio::spawn(forward(
            child.stderr.take(),
            sender.clone(),
            CliEvent::Stderr,
        ));
        tokio::spawn(async move {
            let _registry_guard = registry;
            #[cfg(windows)]
            let mut killed = killed;
            #[cfg(windows)]
            let gate_result = tokio::select! {
                result = release_gate => Some(result),
                _ = &mut killed => None,
            };
            #[cfg(windows)]
            let event = match gate_result {
                Some(Err(error)) => {
                    let _ = _registry_guard.job.terminate();
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                    CliEvent::Error(format!("release bundled Cortana startup gate: {error}"))
                }
                None => {
                    let _ = _registry_guard.job.terminate();
                    let _ = child.start_kill();
                    CliEvent::Exited(child.wait().await.ok().and_then(|status| status.code()))
                }
                Some(Ok(())) => tokio::select! {
                    status = child.wait() => match status {
                        Ok(status) => CliEvent::Exited(status.code()),
                        Err(error) => CliEvent::Error(format!("wait for bundled Cortana runtime: {error}")),
                    },
                    _ = &mut killed => {
                        let _ = _registry_guard.job.terminate();
                        let _ = child.start_kill();
                        CliEvent::Exited(child.wait().await.ok().and_then(|status| status.code()))
                    }
                },
            };
            #[cfg(not(windows))]
            let event = tokio::select! {
                status = child.wait() => match status {
                    Ok(status) => CliEvent::Exited(status.code()),
                    Err(error) => CliEvent::Error(format!("wait for bundled Cortana runtime: {error}")),
                },
                // A dropped handle also lands here and ends the process.
                _ = killed => {
                    kill_group(&mut child, &_registry_guard).await;
                    CliEvent::Exited(child.wait().await.ok().and_then(|status| status.code()))
                }
            };
            drain(stdout, stderr).await;
            let _ = sender.send(event).await;
        });
        Ok((
            CliProcess {
                #[cfg(unix)]
                pid,
                #[cfg(unix)]
                group_registry,
                kill: Some(kill),
            },
            receiver,
        ))
    }
}

#[cfg(windows)]
async fn release_startup_gate(child: &mut Child) -> std::io::Result<()> {
    release_startup_gate_writer(child.stdin.take()).await
}

#[cfg(windows)]
async fn release_startup_gate_writer(
    gate: Option<tokio::process::ChildStdin>,
) -> std::io::Result<()> {
    let mut gate = gate.ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "bundled Cortana runtime has no startup gate",
        )
    })?;
    gate.write_all(&[1]).await?;
    gate.shutdown().await
}

impl CliProcess {
    /// Ask the process group to stop (`SIGTERM`) so the CLI can clean up; on
    /// platforms without signals, or when the signal fails, kill it instead.
    pub fn terminate(&mut self) {
        #[cfg(unix)]
        kill_registered_groups_until_clear(&self.group_registry);
        #[cfg(unix)]
        if let Some(pid) = self.pid.filter(|pid| *pid > 0 && *pid <= i32::MAX as u32) {
            // SAFETY: kill(2) with a negative pid signals that process group.
            if unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGTERM) } == 0 {
                return;
            }
        }
        self.kill();
    }

    /// Kill the process group and the process now.
    pub fn kill(&mut self) {
        if let Some(kill) = self.kill.take() {
            let _ = kill.send(());
        }
    }
}

fn file_name() -> String {
    if cfg!(windows) {
        format!("{CLI_NAME}.exe")
    } else {
        CLI_NAME.to_string()
    }
}

/// Wait briefly for the output readers after the process exits. A helper
/// that inherited the pipes and outlived the CLI must not hold the result.
pub(crate) async fn drain<T>(
    stdout: JoinHandle<T>,
    stderr: JoinHandle<T>,
) -> (Option<T>, Option<T>) {
    let aborts = [stdout.abort_handle(), stderr.abort_handle()];
    match tokio::time::timeout(OUTPUT_DRAIN, async { tokio::join!(stdout, stderr) }).await {
        Ok((stdout, stderr)) => (stdout.ok(), stderr.ok()),
        Err(_) => {
            for abort in aborts {
                abort.abort();
            }
            (None, None)
        }
    }
}

async fn forward<R: AsyncRead + Unpin>(
    reader: Option<R>,
    sender: mpsc::Sender<CliEvent>,
    event: fn(Vec<u8>) -> CliEvent,
) {
    let Some(mut reader) = reader else { return };
    let mut chunk = vec![0_u8; 8192];
    while let Ok(read) = reader.read(&mut chunk).await {
        if read == 0 || sender.send(event(chunk[..read].to_vec())).await.is_err() {
            return;
        }
    }
}

/// Read a stream to its end, keeping the first `maximum` bytes.
async fn read_bounded<R: AsyncRead + Unpin>(reader: Option<R>, maximum: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    let Some(mut reader) = reader else {
        return bytes;
    };
    let mut chunk = [0_u8; 8192];
    while let Ok(read) = reader.read(&mut chunk).await {
        if read == 0 {
            break;
        }
        append_bounded(&mut bytes, &chunk[..read], maximum);
    }
    bytes
}

/// How long a timed-out command gets to exit after SIGTERM before SIGKILL.
#[cfg(unix)]
const TERMINATE_GRACE: Duration = Duration::from_secs(5);

/// How often SIGTERM is repeated while waiting for the group to stop.
#[cfg(unix)]
const TERMINATE_RESIGNAL: Duration = Duration::from_millis(100);

/// Ask the CLI's process group to stop (SIGTERM) so it can remove staging
/// files and close its database, then kill everything that is left.
async fn terminate_group(child: &mut Child, registry: &ProcessGroupRegistry) {
    #[cfg(unix)]
    if let Some(pid) = child.id().filter(|pid| *pid > 0 && *pid <= i32::MAX as u32) {
        let group = -(pid as libc::pid_t);
        // SAFETY: kill(2) with a negative pid signals that process group.
        if unsafe { libc::kill(group, libc::SIGTERM) } == 0 {
            let deadline = std::time::Instant::now() + TERMINATE_GRACE;
            loop {
                // Reap the leader so it no longer keeps the group present.
                let _ = child.try_wait();
                // A shell can run its TERM trap in a child that briefly outlives
                // the group leader. Only kill the group once every member has
                // had its chance to clean up.
                // SAFETY: signal 0 only checks whether the group exists.
                let group_gone = unsafe { libc::kill(group, 0) } == -1
                    && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
                if group_gone {
                    break;
                }
                let now = std::time::Instant::now();
                if now >= deadline {
                    break;
                }
                tokio::time::sleep((deadline - now).min(TERMINATE_RESIGNAL)).await;
                // A descendant forked just before the first signal can still be
                // starting up with signals blocked, so it misses that SIGTERM.
                // Repeat until the group empties or the grace period ends.
                // SAFETY: as above.
                unsafe {
                    libc::kill(group, libc::SIGTERM);
                }
            }
            // The wait may have reaped the leader, after which `kill_group`
            // no longer knows its pid; kill the rest of the group here.
            // SAFETY: as above.
            unsafe {
                libc::kill(group, libc::SIGKILL);
            }
        }
    }
    kill_group(child, registry).await;
}

/// Kill each registered connector group, then the CLI's process group.
async fn kill_group(child: &mut Child, registry: &ProcessGroupRegistry) {
    #[cfg(unix)]
    kill_registered_groups_until_clear(&registry.path);
    #[cfg(windows)]
    let _ = registry.job.terminate();
    #[cfg(all(not(unix), not(windows)))]
    let _ = registry;
    #[cfg(unix)]
    if let Some(pid) = child.id().filter(|pid| *pid > 0 && *pid <= i32::MAX as u32) {
        // SAFETY: kill(2) with a negative pid signals that process group.
        unsafe {
            libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
        }
    }
    let _ = child.kill().await;
}

#[cfg(unix)]
fn kill_registered_groups(registry: &Path) -> bool {
    let Ok(_lock) = lock_process_group_registry(registry) else {
        return false;
    };
    let Ok(entries) = std::fs::read_dir(registry) else {
        return false;
    };
    if std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(registry.join(".closed"))
        .is_err()
    {
        return false;
    }
    let mut cleared = true;
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Ok(pgid) = name.parse::<i32>() else {
            continue;
        };
        if pgid > 0 {
            // SAFETY: the private registry is populated by this CLI's
            // connector launcher with process-group leader PIDs.
            let result = unsafe { libc::kill(-pgid, libc::SIGKILL) };
            if result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                let _ = std::fs::remove_file(entry.path());
            } else {
                cleared = false;
            }
        }
    }
    cleared
}

/// Append `bytes` to `buffer`, keeping the buffer at or below `maximum`
/// bytes by dropping everything past the limit.
pub fn append_bounded(buffer: &mut Vec<u8>, bytes: &[u8], maximum: usize) {
    let remaining = maximum.saturating_sub(buffer.len());
    buffer.extend_from_slice(&bytes[..bytes.len().min(remaining)]);
}

/// Strip control characters (everything except `\n` and `\t`, ANSI escapes
/// included), trim, and keep at most `maximum_chars` characters.
pub fn sanitize_log(value: &str, maximum_chars: usize) -> String {
    value
        .chars()
        .filter(|character| {
            *character == '\n'
                || *character == '\t'
                || (!character.is_control() && *character != '\u{1b}')
        })
        .take(maximum_chars)
        .collect::<String>()
        .trim()
        .to_string()
}

#[cfg(test)]
pub(crate) mod test_support {
    //! The real bundled runtime for tests that drive it end to end.

    use std::path::{Path, PathBuf};

    use super::CortanaCli;

    /// The `cortana` binary beside the test executable, refreshed from the
    /// root workspace's cargo build (`cargo build --bin cortana`) whenever
    /// that build is newer or differs in size. The source is
    /// `CORTANA_TEST_RUNTIME` when set, else `debug`/`release` under
    /// `CARGO_TARGET_DIR` or the root `target/`. `None` when no usable
    /// runtime exists, so the caller can skip.
    pub fn bundled_cli() -> Option<CortanaCli> {
        let cli = CortanaCli::beside_current_exe().ok()?;
        let destination = cli.executable().to_path_buf();
        let name = destination.file_name()?.to_owned();
        let usable = |path: &Path| path.metadata().is_ok_and(|metadata| metadata.len() > 0);
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(explicit) = std::env::var_os("CORTANA_TEST_RUNTIME") {
            candidates.push(PathBuf::from(explicit));
        }
        let roots = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .into_iter()
            .chain([Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target")]);
        for root in roots {
            candidates.extend(["debug", "release"].map(|profile| root.join(profile).join(&name)));
        }
        let source = candidates.into_iter().find(|path| usable(path));
        if let Some(source) = source
            && needs_refresh(&source, &destination)
        {
            // Copy beside the destination, then rename, so a test running
            // concurrently never executes a half-written binary.
            let staging = destination.with_extension(format!(
                "{}-{}.tmp",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |elapsed| elapsed.as_nanos())
            ));
            let copied = std::fs::copy(&source, &staging)
                .and_then(|_| std::fs::rename(&staging, &destination));
            if copied.is_err() {
                let _ = std::fs::remove_file(&staging);
            }
        }
        usable(&destination).then_some(cli)
    }

    /// Whether `destination` is missing, or a different size from or older
    /// than `source`. A source that is the destination itself never is.
    fn needs_refresh(source: &Path, destination: &Path) -> bool {
        if let (Ok(source), Ok(destination)) = (source.canonicalize(), destination.canonicalize())
            && source == destination
        {
            return false;
        }
        let (Ok(source), Ok(destination)) = (source.metadata(), destination.metadata()) else {
            return true;
        };
        source.len() != destination.len()
            || matches!(
                (source.modified(), destination.modified()),
                (Ok(source), Ok(destination)) if source > destination
            )
    }

    /// Print why a test that needs the real runtime did nothing.
    pub fn skip(test: &str) {
        eprintln!(
            "SKIP {test}: no bundled `cortana` next to the test executable; \
             run `cargo build --bin cortana` at the repository root first"
        );
    }

    #[cfg(test)]
    mod tests {
        use super::needs_refresh;

        #[test]
        fn a_stale_or_resized_copy_is_refreshed() {
            let temp = tempfile::tempdir().expect("temp directory");
            let source = temp.path().join("source");
            let destination = temp.path().join("destination");
            std::fs::write(&source, b"new runtime").expect("source");
            assert!(needs_refresh(&source, &destination), "missing copy");
            std::fs::write(&destination, b"old").expect("destination");
            assert!(needs_refresh(&source, &destination), "different size");
            std::fs::copy(&source, &destination).expect("copy");
            assert!(!needs_refresh(&source, &destination), "fresh copy");
            assert!(!needs_refresh(&source, &source), "the same file");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_runtime_is_located_beside_the_running_executable() {
        let cli = CortanaCli::beside_current_exe().expect("locate");
        let expected = if cfg!(windows) {
            "cortana.exe"
        } else {
            "cortana"
        };
        assert_eq!(
            cli.executable().file_name().and_then(OsStr::to_str),
            Some(expected)
        );
        assert!(
            !cli.executable().parent().expect("parent").ends_with("deps"),
            "test binaries look next to cargo's built binaries"
        );
    }

    #[test]
    fn output_is_bounded_and_logs_are_sanitized() {
        let mut buffer = Vec::new();
        append_bounded(&mut buffer, &[b'x'; 10], 4);
        append_bounded(&mut buffer, b"more", 4);
        assert_eq!(buffer, b"xxxx");
        assert_eq!(
            sanitize_log("  bad\x1b[31m\0 line\n\tnext  ", usize::MAX),
            "bad[31m line\n\tnext"
        );
        assert_eq!(sanitize_log("abcdef", 3), "abc");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_collects_bounded_streams_and_kills_on_timeout() {
        let shell = CortanaCli::new("/bin/sh");
        let output = shell
            .run(
                ["-c", "printf 0123456789; printf oops >&2; exit 3"],
                4,
                Duration::from_secs(10),
            )
            .await
            .expect("run");
        assert_eq!(
            output,
            CliOutput {
                success: false,
                stdout: b"0123".to_vec(),
                stderr: b"oops".to_vec(),
            }
        );
        let error = shell
            .run(["-c", "sleep 30"], 64, Duration::from_millis(200))
            .await
            .expect_err("timeout");
        assert_eq!(error, "bundled Cortana runtime timed out after 0 seconds");
        let missing = CortanaCli::new("/nonexistent/cortana")
            .run(["--version"], 64, Duration::from_secs(1))
            .await
            .expect_err("missing");
        assert!(
            missing.starts_with("run bundled Cortana runtime: "),
            "{missing}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn stale_group_registries_of_dead_processes_are_removed() {
        let temp = tempfile::tempdir().expect("temp directory");
        // pid_max is far below i32::MAX, so this pid cannot be running.
        let stale = temp
            .path()
            .join(format!("{GROUP_REGISTRY_PREFIX}2147483646-0"));
        let live = temp
            .path()
            .join(format!("{GROUP_REGISTRY_PREFIX}{}-0", std::process::id()));
        let unrelated = temp.path().join(format!("{GROUP_REGISTRY_PREFIX}notes"));
        for path in [&stale, &live, &unrelated] {
            std::fs::create_dir(path).expect("registry fixture");
        }
        remove_stale_group_registries(temp.path());
        assert!(!stale.exists());
        assert!(live.exists());
        assert!(unrelated.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_cancelled_run_waits_for_native_cleanup() {
        let temp = tempfile::tempdir().expect("temporary directory");
        let ready = temp.path().join("ready");
        let stopped = temp.path().join("stopped");
        // Job control can put the background job in its own process group, so
        // the trap also signals the child by PID before it waits for cleanup.
        let script = format!(
            "trap 'kill \"$child\" 2>/dev/null; wait \"$child\"; printf stopped > \"{}\"; exit 0' TERM; sleep 30 & child=$!; printf ready > \"{}\"; wait \"$child\"",
            stopped.display(),
            ready.display()
        );
        let cancellation = async {
            for _ in 0..100 {
                if ready.exists() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("fixture did not start");
        };
        let error = CortanaCli::new("/bin/sh")
            .run_until(["-c", &script], 64, Duration::from_secs(10), cancellation)
            .await
            .expect_err("cancelled");
        assert_eq!(error, "bundled Cortana runtime cancelled");
        assert_eq!(std::fs::read_to_string(stopped).unwrap(), "stopped");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_timed_out_run_gets_sigterm_before_sigkill() {
        let temp = tempfile::tempdir().expect("temp directory");
        let marker = temp.path().join("terminated");
        let script = format!(
            "trap 'printf term > \"{}\"; exit 0' TERM; sleep 30 & wait",
            marker.display()
        );
        let error = CortanaCli::new("/bin/sh")
            .run(["-c", script.as_str()], 64, Duration::from_millis(300))
            .await
            .expect_err("timeout");
        assert!(error.contains("timed out"), "{error}");
        assert_eq!(
            std::fs::read_to_string(&marker).expect("the command saw SIGTERM"),
            "term"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_keeps_stdin_at_eof_while_parent_liveness_uses_a_separate_pipe() {
        let shell = CortanaCli::new("/bin/sh");
        let output = shell
            .run(
                [
                    "-c",
                    "if IFS= read -r value; then printf input; else printf eof; fi",
                ],
                64,
                Duration::from_secs(2),
            )
            .await
            .expect("stdin reader receives EOF");
        assert!(output.success);
        assert_eq!(output.stdout, b"eof");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn closed_stdio_liveness_fixture() {
        if std::env::var_os("CORTANA_TEST_CLOSED_STDIO_FIXTURE").is_none() {
            return;
        }
        let shell = CortanaCli::new("/bin/sh");
        let output = shell
            .run(
                [
                    "-c",
                    "fd=$CORTANA_DESKTOP_PARENT_LIVENESS_FD; \
                     test \"$fd\" -ge 3 && test -e /dev/fd/\"$fd\" && printf fd-ok",
                ],
                64,
                Duration::from_secs(2),
            )
            .await
            .expect("run with standard descriptors closed");
        assert!(output.success);
        assert_eq!(output.stdout, b"fd-ok");
    }

    #[cfg(unix)]
    #[test]
    fn liveness_descriptors_stay_above_stdio_when_embedder_closed_them() {
        use std::{os::unix::process::CommandExt, process::Stdio};

        let mut child = std::process::Command::new(std::env::current_exe().expect("test binary"));
        child
            .args([
                "--exact",
                "cli::tests::closed_stdio_liveness_fixture",
                "--nocapture",
            ])
            .env("CORTANA_TEST_CLOSED_STDIO_FIXTURE", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: this isolated test subprocess deliberately closes its own
        // standard descriptors after stdio actions are configured.
        unsafe {
            child.pre_exec(|| {
                for fd in 0..=2 {
                    if libc::close(fd) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let status = child.status().expect("run isolated closed-stdio test");
        assert!(status.success(), "closed-stdio fixture failed: {status}");
    }

    // Re-executed under CortanaCli so the fixture owns an isolated process group.
    #[cfg(unix)]
    #[test]
    fn desktop_group_fixture() {
        if std::env::var_os(PROCESS_GROUP_ENV).is_none()
            || !std::env::args().any(|arg| arg == "cli::tests::desktop_group_fixture")
        {
            return;
        }
        use std::{io::Write, os::unix::process::CommandExt};
        let group_result = unsafe { libc::setpgid(0, 0) };
        assert_eq!(group_result, 0, "fixture must own its group");
        let directory =
            std::env::temp_dir().join(format!("cortana-wrapper-test-{}", std::process::id()));
        std::fs::create_dir(&directory).expect("unique fixture directory");
        let marker = directory.join("descendant-ran");
        let registry = std::env::var_os(CONNECTOR_GROUPS_ENV)
            .map(PathBuf::from)
            .expect("wrapper provides the private group registry");
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "sleep 2; touch \"$1\"", "sh"])
            .arg(marker)
            .process_group(0)
            .spawn()
            .expect("spawn descendant");
        let child_pid = child.id();
        std::fs::write(registry.join(child_pid.to_string()), child_pid.to_string())
            .expect("register nested connector group");
        println!("CORTANA_GROUP_READY");
        std::io::stdout().flush().expect("flush readiness");
        let _ = child.wait();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn wrapper_terminate_stops_owned_descendant_and_preserves_unrelated_process() {
        let executable = std::env::current_exe().expect("test executable");
        let cli = CortanaCli::new(executable);
        struct TestChild(std::process::Child);
        impl Drop for TestChild {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let mut unrelated = TestChild(
            std::process::Command::new("/bin/sleep")
                .arg("10")
                .spawn()
                .expect("unrelated process"),
        );
        let (mut process, mut events) = cli
            .spawn([
                "--exact",
                "cli::tests::desktop_group_fixture",
                "--nocapture",
            ])
            .expect("spawn fixture");
        let directory = std::env::temp_dir().join(format!(
            "cortana-wrapper-test-{}",
            process.pid.expect("fixture pid")
        ));
        let ready = tokio::time::timeout(Duration::from_secs(10), async {
            let mut output = Vec::new();
            while let Some(event) = events.recv().await {
                if let CliEvent::Stdout(bytes) = event {
                    output.extend_from_slice(&bytes);
                    if String::from_utf8_lossy(&output).contains("CORTANA_GROUP_READY") {
                        return true;
                    }
                }
            }
            false
        })
        .await
        .expect("fixture startup deadline");
        assert!(ready, "fixture must start before cancellation");
        process.terminate();
        tokio::time::timeout(Duration::from_secs(5), async {
            while events.recv().await.is_some() {}
        })
        .await
        .expect("fixture terminates promptly");
        tokio::time::sleep(Duration::from_millis(2300)).await;
        assert!(
            !directory.join("descendant-ran").exists(),
            "descendant survived wrapper cancellation"
        );
        assert!(
            unrelated.0.try_wait().expect("unrelated status").is_none(),
            "unrelated process was terminated"
        );
        std::fs::remove_dir(&directory).expect("remove fixture directory");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawned_commands_stream_output_then_exit_and_can_be_killed() {
        let shell = CortanaCli::new("/bin/sh");
        let (_process, mut events) = shell
            .spawn(["-c", "printf out; printf err >&2; exit 2"])
            .expect("spawn");
        let mut seen = Vec::new();
        while let Some(event) = events.recv().await {
            seen.push(event);
        }
        assert!(
            seen.contains(&CliEvent::Stdout(b"out".to_vec())),
            "{seen:?}"
        );
        assert!(
            seen.contains(&CliEvent::Stderr(b"err".to_vec())),
            "{seen:?}"
        );
        assert_eq!(seen.last(), Some(&CliEvent::Exited(Some(2))));

        let (mut process, mut events) = shell.spawn(["-c", "sleep 30"]).expect("spawn");
        process.kill();
        let last = tokio::time::timeout(Duration::from_secs(10), async {
            let mut last = None;
            while let Some(event) = events.recv().await {
                last = Some(event);
            }
            last
        })
        .await
        .expect("killed promptly");
        assert_eq!(last, Some(CliEvent::Exited(None)));
    }
}
