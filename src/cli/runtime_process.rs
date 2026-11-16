use anyhow::{Context, Result};
use std::{path::Path, process::ExitStatus, time::Duration};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};

#[cfg(unix)]
struct RuntimeStatusDirectory(std::path::PathBuf);

#[cfg(unix)]
impl RuntimeStatusDirectory {
    fn create() -> std::io::Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        let path =
            std::env::temp_dir().join(format!("cortana-runtime-owner-{}", uuid::Uuid::new_v4()));
        std::fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self(path))
    }
}

#[cfg(unix)]
impl Drop for RuntimeStatusDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0.join("status"));
        let _ = std::fs::remove_dir(&self.0);
    }
}

pub(super) struct RuntimeProcess {
    child: Child,
    #[cfg(unix)]
    _parent: std::os::unix::net::UnixStream,
    #[cfg(unix)]
    _status_root: RuntimeStatusDirectory,
    #[cfg(unix)]
    status_path: std::path::PathBuf,
    #[cfg(windows)]
    job: cortana_process_job::JobObject,
}

impl RuntimeProcess {
    pub(super) async fn spawn(command: Command, _supervisor: &Path) -> Result<Self> {
        #[cfg(unix)]
        let (mut command, mut parent, status_root, status_path) = {
            use std::{os::fd::AsRawFd, process::Stdio};
            let status_root = RuntimeStatusDirectory::create()?;
            let status_path = status_root.0.join("status");
            std::fs::write(&status_path, b"")?;
            let (parent, inherited) = std::os::unix::net::UnixStream::pair()?;
            let fd = inherited.as_raw_fd();
            let original = command.as_std();
            let mut launcher = Command::new(_supervisor);
            launcher
                .arg("--cortana-internal-connector-supervisor")
                .arg("--runtime-stdio")
                .arg(&status_path)
                .arg(original.get_program())
                .args(original.get_args())
                .env_clear()
                .envs(
                    original
                        .get_envs()
                        .filter_map(|(key, value)| value.map(|value| (key, value))),
                )
                .env_remove("CORTANA_CONNECTOR_GROUPS_DIR")
                .env("CORTANA_RUNTIME_PARENT_LIVENESS_FD", fd.to_string())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            if let Some(directory) = original.get_current_dir() {
                launcher.current_dir(directory);
            }
            unsafe {
                launcher.pre_exec(move || {
                    let flags = libc::fcntl(fd, libc::F_GETFD);
                    if flags == -1
                        || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) == -1
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            // Retain the read endpoint until spawn has inherited it.
            (launcher, (parent, inherited), status_root, status_path)
        };
        #[cfg(not(unix))]
        let mut command = command;
        command.kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        #[cfg(windows)]
        command.creation_flags(0x0800_0000 | cortana_process_job::SUSPENDED_CREATION_FLAG);
        #[cfg(windows)]
        let job = cortana_process_job::JobObject::new().context("create runtime process job")?;
        let child = command.spawn().context("start managed runtime command")?;
        #[cfg(unix)]
        {
            use std::io::Write;
            drop(parent.1);
            if let Err(error) = parent.0.write_all(&[1]) {
                let mut child = child;
                if let Some(pid) = child.id() {
                    unsafe {
                        libc::kill(-(pid as i32), libc::SIGKILL);
                    }
                }
                let _ = child.wait().await;
                return Err(error).context("release runtime command startup gate");
            }
        }
        #[cfg(windows)]
        let mut child = child;
        #[cfg(windows)]
        {
            let assignment = child
                .raw_handle()
                .ok_or_else(|| std::io::Error::other("runtime process handle is unavailable"))
                .and_then(|handle| {
                    // The child retains this handle throughout synchronous assignment.
                    let process =
                        unsafe { std::os::windows::io::BorrowedHandle::borrow_raw(handle) };
                    job.assign_and_resume_suspended(process, child.id().unwrap_or_default())
                });
            if let Err(error) = assignment {
                let _ = job.terminate_members();
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(error).context("assign runtime process job");
            }
        }
        Ok(Self {
            child,
            #[cfg(unix)]
            _parent: parent.0,
            #[cfg(unix)]
            _status_root: status_root,
            #[cfg(unix)]
            status_path,
            #[cfg(windows)]
            job,
        })
    }

    pub(super) fn stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout.take()
    }

    pub(super) fn stdin(&mut self) -> Option<ChildStdin> {
        self.child.stdin.take()
    }

    pub(super) fn stderr(&mut self) -> Option<ChildStderr> {
        self.child.stderr.take()
    }

    pub(super) async fn finish(&mut self) -> Result<ExitStatus> {
        #[cfg(unix)]
        let code = {
            let code = self.observe_completion().await?;
            self.signal_group(libc::SIGKILL);
            code
        };
        let status = self
            .child
            .wait()
            .await
            .context("wait for managed runtime command")?;
        #[cfg(windows)]
        self.clear_job().await?;
        #[cfg(unix)]
        let status = {
            use std::os::unix::process::ExitStatusExt;
            let _ = status;
            ExitStatus::from_raw(code << 8)
        };
        Ok(status)
    }

    pub(super) async fn stop(&mut self) -> Result<()> {
        if self.child.id().is_none() {
            return Ok(());
        }
        #[cfg(unix)]
        {
            self.signal_group(libc::SIGTERM);
            let _ = tokio::time::timeout(Duration::from_secs(5), self.observe_completion()).await;
            self.signal_group(libc::SIGKILL);
        }
        #[cfg(windows)]
        self.clear_job().await?;
        let _ = self.child.start_kill();
        self.child
            .wait()
            .await
            .context("reap stopped runtime command")?;
        Ok(())
    }

    #[cfg(unix)]
    fn signal_group(&self, signal: i32) {
        if let Some(pid) = self
            .child
            .id()
            .filter(|pid| *pid > 0 && *pid <= i32::MAX as u32)
        {
            // The Child remains unreaped while this owner signals its group.
            unsafe {
                libc::kill(-(pid as libc::pid_t), signal);
            }
        }
    }

    #[cfg(unix)]
    async fn observe_completion(&self) -> Result<i32> {
        use std::io::Read;
        use std::os::unix::fs::OpenOptionsExt;
        loop {
            let mut file = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&self.status_path)?;
            anyhow::ensure!(
                file.metadata()?.is_file(),
                "runtime status is not a regular file"
            );
            let mut text = String::new();
            (&mut file).take(17).read_to_string(&mut text)?;
            anyhow::ensure!(text.len() <= 16, "runtime status exceeds its limit");
            if let Some(code) = text.strip_suffix('\n') {
                let code = code.parse::<i32>().context("invalid runtime exit status")?;
                anyhow::ensure!((0..=255).contains(&code), "invalid runtime exit status");
                return Ok(code);
            }
            anyhow::ensure!(
                !self.exit_observed()?,
                "runtime launcher exited without a status"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[cfg(unix)]
    fn exit_observed(&self) -> std::io::Result<bool> {
        let Some(pid) = self.child.id() else {
            return Ok(true);
        };
        let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
        loop {
            // Observe without reaping, retaining the group's identity through cleanup.
            let result = unsafe {
                libc::waitid(
                    libc::P_PID,
                    pid as libc::id_t,
                    info.as_mut_ptr(),
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            if result == 0 {
                let info = unsafe { info.assume_init() };
                return Ok(unsafe { info.si_pid() } == pid as libc::pid_t);
            }
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }

    #[cfg(windows)]
    async fn clear_job(&self) -> Result<()> {
        self.job
            .terminate_members()
            .context("stop runtime job descendants")?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if self
                .job
                .active_processes()
                .context("inspect runtime job descendants")?
                == 0
            {
                return Ok(());
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "runtime job descendants did not stop"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

impl Drop for RuntimeProcess {
    fn drop(&mut self) {
        #[cfg(unix)]
        self.signal_group(libc::SIGKILL);
        let _ = self.child.start_kill();
    }
}
