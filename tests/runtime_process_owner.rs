#![cfg(unix)]

use std::{
    io::Write,
    os::{
        fd::AsRawFd,
        unix::{net::UnixStream, process::CommandExt},
    },
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            unsafe {
                libc::kill(-(self.0.id() as i32), libc::SIGKILL);
            }
            let _ = self.0.wait();
        }
    }
}

fn supervisor(status: &Path, ready: &Path) -> (OwnedChild, UnixStream) {
    let (parent, child) = UnixStream::pair().unwrap();
    let fd = child.as_raw_fd();
    let mut command = Command::new(env!("CARGO_BIN_EXE_cortana"));
    command
        .args(["--cortana-internal-connector-supervisor", "--runtime-stdio"])
        .arg(status)
        .args([
            "/bin/sh",
            "-c",
            "printf ready > \"$1\"; sleep 30",
            "fixture",
        ])
        .arg(ready)
        .env_clear()
        .env("CORTANA_RUNTIME_PARENT_LIVENESS_FD", fd.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    unsafe {
        command.pre_exec(move || {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags == -1 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let process = OwnedChild(command.spawn().unwrap());
    drop(child);
    (process, parent)
}

#[test]
fn runtime_supervisor_gates_execution_and_observes_owner_loss_on_a_separate_pipe() {
    let temp = tempfile::tempdir().unwrap();
    let ready = temp.path().join("ready");
    let status = temp.path().join("status");
    std::fs::write(&status, b"").unwrap();
    let (mut child, mut parent) = supervisor(&status, &ready);
    std::thread::sleep(Duration::from_millis(100));
    assert!(!ready.exists());
    assert!(child.0.try_wait().unwrap().is_none());
    parent.write_all(&[1]).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready.exists() {
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "supervisor exited before releasing the tool"
        );
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(parent);
    while child.0.try_wait().unwrap().is_none() {
        assert!(
            Instant::now() < deadline,
            "parent loss did not stop the group"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn runtime_supervisor_never_starts_a_tool_if_owner_disappears_before_gate_release() {
    let temp = tempfile::tempdir().unwrap();
    let ready = temp.path().join("ready");
    let status = temp.path().join("status");
    std::fs::write(&status, b"").unwrap();
    let (mut child, parent) = supervisor(&status, &ready);
    drop(parent);
    assert!(!child.0.wait().unwrap().success());
    assert!(!ready.exists());
}

#[path = "../src/cli/runtime_process.rs"]
mod runtime_process;
use runtime_process::RuntimeProcess;
#[cfg(all(test, unix))]
mod process_tests {
    use super::*;
    use std::{process::Stdio, time::Duration};
    use tokio::{io::AsyncReadExt, process::Command};

    #[tokio::test]
    async fn finishing_a_runtime_command_closes_background_pipes_and_preserves_other_processes() {
        let mut unrelated = Command::new("/bin/sleep")
            .arg("30")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "sleep 30 & printf completed; exit 0"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut process = RuntimeProcess::spawn(command, Path::new(env!("CARGO_BIN_EXE_cortana")))
            .await
            .unwrap();
        let mut stdout = process.stdout().unwrap();
        let status = tokio::time::timeout(Duration::from_secs(5), process.finish())
            .await
            .unwrap()
            .unwrap();
        assert!(status.success());
        let mut bytes = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), stdout.read_to_end(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(bytes, b"completed");
        assert!(unrelated.try_wait().unwrap().is_none());
        unrelated.kill().await.unwrap();
        unrelated.wait().await.unwrap();
        process.stop().await.unwrap();
    }

    #[tokio::test]
    async fn stopping_a_runtime_command_allows_owned_cleanup_before_reaping() {
        let temp = tempfile::tempdir().unwrap();
        let ready = temp.path().join("ready");
        let stopped = temp.path().join("stopped");
        let script = format!(
            "trap 'wait; printf stopped > \"{}\"; exit 0' TERM; sleep 30 & printf ready > \"{}\"; wait",
            stopped.display(),
            ready.display()
        );
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut process = RuntimeProcess::spawn(command, Path::new(env!("CARGO_BIN_EXE_cortana")))
            .await
            .unwrap();
        for _ in 0..100 {
            if ready.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(ready.exists());
        process.stop().await.unwrap();
        assert_eq!(std::fs::read_to_string(stopped).unwrap(), "stopped");
    }
}

#[tokio::test]
async fn runtime_owner_preserves_worker_stdin_and_the_tools_exit_status() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut command = tokio::process::Command::new("/bin/sh");
    command
        .args([
            "-c",
            "read answer; printf '%s' \"$answer\"; printf diagnostic >&2; exit 23",
        ])
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut process = RuntimeProcess::spawn(command, Path::new(env!("CARGO_BIN_EXE_cortana")))
        .await
        .unwrap();
    let mut input = process.stdin().unwrap();
    input.write_all(b"approved protocol input\n").await.unwrap();
    drop(input);
    let mut output = process.stdout().unwrap();
    let mut errors = process.stderr().unwrap();
    let status = tokio::time::timeout(Duration::from_secs(5), process.finish())
        .await
        .unwrap()
        .unwrap();
    let mut bytes = Vec::new();
    output.read_to_end(&mut bytes).await.unwrap();
    assert_eq!(bytes, b"approved protocol input");
    let mut diagnostics = Vec::new();
    errors.read_to_end(&mut diagnostics).await.unwrap();
    assert_eq!(diagnostics, b"diagnostic");
    assert_eq!(status.code(), Some(23));
}

#[tokio::test]
async fn dropping_runtime_owner_stops_its_worker_and_descendant() {
    let temp = tempfile::tempdir().unwrap();
    let ready = temp.path().join("ready");
    let mut command = tokio::process::Command::new("/bin/sh");
    command
        .args([
            "-c",
            "sleep 30 & printf '%s %s' \"$$\" \"$!\" > \"$1\"; wait",
            "fixture",
        ])
        .arg(&ready)
        .env_clear();
    let owner = RuntimeProcess::spawn(command, Path::new(env!("CARGO_BIN_EXE_cortana")))
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let pids = loop {
        if let Ok(text) = std::fs::read_to_string(&ready) {
            let pids = text
                .split_whitespace()
                .map(str::parse::<i32>)
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            if pids.len() == 2 {
                break pids;
            }
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    drop(owner);
    loop {
        if pids.iter().all(|pid| unsafe { libc::kill(*pid, 0) } == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)) { break; }
        assert!(
            tokio::time::Instant::now() < deadline,
            "dropping the owner left a worker running"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
