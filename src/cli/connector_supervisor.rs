use super::*;

/// Runs connector code only after its parent has assigned this process to a
/// kill-on-close Job Object. The process stays in that job while it launches
/// the connector, so descendants inherit the same cancellation boundary.
#[cfg(windows)]
pub(crate) fn run_windows_connector_supervisor() -> Result<()> {
    let mut gate = [0_u8; 1];
    std::io::stdin()
        .read_exact(&mut gate)
        .context("wait for connector Job Object assignment")?;
    anyhow::ensure!(gate == [1], "connector startup gate was not released");

    let mut arguments = std::env::args_os().skip(2);
    let executable = arguments
        .next()
        .context("connector supervisor is missing its executable")?;
    let status = std::process::Command::new(executable)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .context("start connector command")?;
    std::process::exit(status.code().unwrap_or(1));
}

/// Private gated launcher for Unix connector jobs. The desktop parent records
/// this process group before releasing stdin. EOF before startup prevents the
/// connector from running; EOF during execution tears down the owned group.
#[cfg(unix)]
pub(crate) fn run_connector_supervisor() -> Result<()> {
    // Refuse manual invocation from a terminal or another shared process
    // group: the parent-loss handler is allowed to signal this whole group.
    anyhow::ensure!(
        unsafe { libc::getpgrp() } == unsafe { libc::getpid() },
        "connector supervisor must lead a dedicated process group"
    );
    let runtime_job =
        std::env::args_os().nth(2).as_deref() == Some(std::ffi::OsStr::new("--runtime-stdio"));
    let runtime_fd = if runtime_job {
        Some(
            std::env::var("CORTANA_RUNTIME_PARENT_LIVENESS_FD")
                .context("missing runtime parent-liveness descriptor")?
                .parse::<libc::c_int>()
                .context("invalid runtime parent-liveness descriptor")?,
        )
    } else {
        None
    };
    let mut liveness: Box<dyn Read + Send> = if let Some(fd) = runtime_fd {
        anyhow::ensure!(
            fd >= 3,
            "runtime parent-liveness descriptor must be private"
        );
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        anyhow::ensure!(
            flags != -1
                && unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } != -1,
            "protect runtime parent-liveness descriptor"
        );
        anyhow::ensure!(
            unsafe { libc::signal(libc::SIGTERM, libc::SIG_IGN) } != libc::SIG_ERR,
            "protect runtime group leader during graceful shutdown"
        );
        // The native owner transfers this descriptor only to the gated launcher.
        Box::new(unsafe { std::fs::File::from_raw_fd(fd) })
    } else {
        Box::new(std::io::stdin())
    };
    let mut gate = [0_u8; 1];
    liveness
        .read_exact(&mut gate)
        .context("wait for connector process-group registration")?;
    anyhow::ensure!(gate == [1], "connector startup gate was not released");
    let mut arguments = std::env::args_os().skip(if runtime_job { 3 } else { 2 });
    let status_path = arguments
        .next()
        .context("connector supervisor is missing its status file")?;
    let executable = arguments
        .next()
        .context("connector supervisor is missing its executable")?;
    let parent_watch = std::thread::spawn(move || {
        let mut byte = [0_u8; 1];
        loop {
            match liveness.read(&mut byte) {
                Ok(0) => {
                    if runtime_job {
                        unsafe {
                            libc::kill(0, libc::SIGKILL);
                        }
                    } else {
                        kill_owned_connector_process_group();
                    }
                    return;
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    if runtime_job {
                        unsafe {
                            libc::kill(0, libc::SIGKILL);
                        }
                    } else {
                        kill_owned_connector_process_group();
                    }
                    return;
                }
            }
        }
    });
    let mut command = std::process::Command::new(executable);
    command
        .args(arguments)
        .stdin(if runtime_job {
            Stdio::inherit()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    if runtime_job {
        use std::os::unix::process::CommandExt;
        command.env_remove("CORTANA_RUNTIME_PARENT_LIVENESS_FD");
        unsafe {
            command.pre_exec(|| {
                if libc::signal(libc::SIGTERM, libc::SIG_DFL) == libc::SIG_ERR {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    let status = command.status();
    let code = match status {
        Ok(status) => status.code().unwrap_or(1),
        Err(error) => {
            eprintln!("start connector command: {error}");
            127
        }
    };
    let write_status = (|| -> Result<()> {
        let mut result = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(status_path)
            .context("open connector supervisor status file")?;
        writeln!(result, "{code}").context("write connector supervisor status")
    })();
    if let Err(error) = write_status {
        if runtime_job {
            unsafe {
                libc::kill(0, libc::SIGKILL);
            }
        }
        return Err(error);
    }
    // Keep the process-group leader alive until the parent sees the status and
    // kills the group, preventing PGID reuse before descendant cleanup. If
    // the parent disappears first, the concurrent watcher kills this group.
    let _ = parent_watch.join();
    std::process::exit(code);
}

#[cfg(unix)]
fn kill_owned_connector_process_group() {
    let pid = unsafe { libc::getpid() };
    if unsafe { libc::getpgrp() } != pid {
        return;
    }
    let Some(registry) = std::env::var_os(CONNECTOR_GROUPS_ENV).map(PathBuf::from) else {
        // SAFETY: the supervisor verified that it leads a dedicated group.
        unsafe {
            libc::kill(0, libc::SIGKILL);
        }
        return;
    };
    for _ in 0..10 {
        match lock_connector_group_registry(&registry) {
            Ok(_lock) => {
                let marker = registry.join(pid.to_string());
                if marker.exists() {
                    // Remove our registration while holding the lock before
                    // killing ourselves. Other owners then cannot signal a
                    // stale PGID after this supervisor is reaped.
                    let _ = std::fs::remove_file(marker);
                    // SAFETY: this process verified that it leads the group.
                    unsafe {
                        libc::kill(0, libc::SIGKILL);
                    }
                }
                return;
            }
            Err(_) if !registry.exists() => {
                // The native owner removes this directory only after it has
                // closed the registry and swept every registered connector.
                // Still stop this verified group in case teardown raced us.
                unsafe {
                    libc::kill(0, libc::SIGKILL);
                }
                return;
            }
            Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    // The registry is unavailable. Stop this verified process group after a
    // bounded wait; the owner cannot safely signal an unverified PGID.
    unsafe {
        libc::kill(0, libc::SIGKILL);
    }
}

pub(crate) fn configure_desktop_process_group() -> Result<()> {
    #[cfg(unix)]
    if std::env::var_os("CORTANA_DESKTOP_PROCESS_GROUP").is_some() {
        // Desktop source jobs are cancelled as a unit. Keep the wrapper and
        // its connector children in one process group without changing the
        // terminal job-control behavior of normal CLI invocations.
        let result = unsafe { libc::setpgid(0, 0) };
        anyhow::ensure!(
            result == 0,
            "could not isolate Desktop source job process group: {}",
            std::io::Error::last_os_error()
        );
        let pid = unsafe { libc::getpid() };
        anyhow::ensure!(
            unsafe { libc::getpgrp() } == pid,
            "Desktop source job does not own its process group"
        );
        let registry = std::env::var_os(CONNECTOR_GROUPS_ENV).map(PathBuf::from);
        let parent_reader = if let Some(raw_fd) = std::env::var_os(PARENT_LIVENESS_FD_ENV) {
            let raw_fd: libc::c_int = raw_fd
                .to_string_lossy()
                .parse()
                .context("invalid desktop parent-liveness file descriptor")?;
            // Mark the inherited descriptor close-on-exec before any command
            // can spawn. Connector children use their own gated stdin pipe.
            let flags = unsafe { libc::fcntl(raw_fd, libc::F_GETFD) };
            anyhow::ensure!(
                flags != -1,
                "read parent-liveness descriptor flags: {}",
                std::io::Error::last_os_error()
            );
            let result = unsafe { libc::fcntl(raw_fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) };
            anyhow::ensure!(
                result != -1,
                "protect parent-liveness descriptor: {}",
                std::io::Error::last_os_error()
            );
            // SAFETY: the desktop bridge transferred ownership of this live
            // Unix stream descriptor to this process.
            Some(unsafe { std::fs::File::from_raw_fd(raw_fd) })
        } else {
            None
        };
        std::thread::spawn(move || match parent_reader {
            Some(reader) => watch_desktop_parent(reader, registry),
            None => {
                let stdin = std::io::stdin();
                watch_desktop_parent(stdin.lock(), registry);
            }
        });
    }
    Ok(())
}

#[cfg(unix)]
fn watch_desktop_parent(mut input: impl Read, registry: Option<PathBuf>) {
    let mut byte = [0_u8; 1];
    loop {
        match input.read(&mut byte) {
            Ok(0) => {
                stop_desktop_group_after_parent_loss(&registry);
                return;
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => {
                stop_desktop_group_after_parent_loss(&registry);
                return;
            }
        }
    }
}

#[cfg(unix)]
fn stop_desktop_group_after_parent_loss(registry: &Option<PathBuf>) {
    if let Some(path) = registry {
        let mut cleared = !path.exists();
        for _ in 0..10 {
            if !path.exists() || kill_registered_connector_groups(path) {
                cleared = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if cleared {
            let _ = std::fs::remove_dir_all(path);
        }
    }
    // SAFETY: configure_desktop_process_group verified that this process
    // leads its own group. Parent EOF means the native wrapper is gone.
    unsafe {
        libc::kill(0, libc::SIGKILL);
    }
}

#[cfg(unix)]
fn kill_registered_connector_groups(registry: &Path) -> bool {
    let Ok(_lock) = lock_connector_group_registry(registry) else {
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
            // SAFETY: only the desktop wrapper can write to this private dir.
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

#[cfg(unix)]
pub(super) fn lock_connector_group_registry(registry: &Path) -> std::io::Result<std::fs::File> {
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

/// The App Library host (Adea's desktop shell) names its own pid in `CORTANA_ADDON_PARENT_PID`.
/// Only a plain pid above 1 counts; anything else turns the guard off.
#[cfg(any(unix, test))]
pub(crate) fn addon_parent_pid(value: Option<&str>) -> Option<i32> {
    let value = value?;
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse::<i32>().ok().filter(|pid| *pid > 1)
}

/// Once this add-on is no longer the host's child (the shell died without stopping it: SIGKILL, a
/// crash, a signal its exit path missed), it stops itself rather than keep serving on its port: a
/// SIGTERM to itself for the graceful path, then a hard exit if that has not finished in 5 s.
#[cfg(unix)]
pub(crate) fn spawn_addon_parent_guard(parent: i32) {
    std::thread::spawn(move || {
        loop {
            // SAFETY: getppid has no preconditions and cannot fail.
            if unsafe { libc::getppid() } != parent {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        tracing::warn!(parent, "the App Library host is gone; stopping the add-on");
        // SAFETY: signalling this process with SIGTERM runs the server's own shutdown handler.
        unsafe {
            libc::kill(libc::getpid(), libc::SIGTERM);
        }
        std::thread::sleep(std::time::Duration::from_secs(5));
        std::process::exit(0);
    });
}

pub(super) async fn wait_for_shutdown_signal() {
    cortana_server::shutdown::shutdown_signal().await;
}
