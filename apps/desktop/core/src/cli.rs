//! The bundled `cortana` command-line runtime, which both shells ship beside
//! the executable that runs this crate: the Tauri app binary (Tauri's
//! `externalBin`) and the Electrobun bridge (`Resources/app/sidecars`, where
//! the host resolves it with the framework's `packagedSidecarPath`).
//!
//! Every command runs with `CORTANA_DESKTOP_PROCESS_GROUP=1`, so the CLI puts
//! itself and the connector helpers it starts in one process group, and a
//! timeout or cancellation ends the whole group.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::{Child, Command},
    sync::{mpsc, oneshot},
    task::JoinHandle,
};

/// Environment variable that asks the CLI to lead its own process group.
pub const PROCESS_GROUP_ENV: &str = "CORTANA_DESKTOP_PROCESS_GROUP";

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
    pid: Option<u32>,
    kill: Option<oneshot::Sender<()>>,
}

impl CortanaCli {
    pub fn new(executable: impl Into<PathBuf>) -> Self {
        Self {
            executable: executable.into(),
        }
    }

    /// `cortana[.exe]` beside the running executable, where Tauri places its
    /// `externalBin`. A test binary in cargo's `deps` directory looks one
    /// level up, next to the binaries cargo builds.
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

    fn command<I, S>(&self, args: I) -> Command
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut command = Command::new(&self.executable);
        command
            .args(args)
            .env(PROCESS_GROUP_ENV, "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            // Never flash a console window from a GUI app.
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        command
    }

    /// Run a command to completion, keeping at most `max_output_bytes` of
    /// each stream. Past `limit` the process group is killed and the call
    /// fails.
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
        let mut child = self
            .command(args)
            .spawn()
            .map_err(|error| format!("run bundled Cortana runtime: {error}"))?;
        let stdout = tokio::spawn(read_bounded(child.stdout.take(), max_output_bytes));
        let stderr = tokio::spawn(read_bounded(child.stderr.take(), max_output_bytes));
        let status = match tokio::time::timeout(limit, child.wait()).await {
            Ok(status) => {
                status.map_err(|error| format!("run bundled Cortana runtime: {error}"))?
            }
            Err(_) => {
                kill_group(&mut child).await;
                stdout.abort();
                stderr.abort();
                return Err(format!(
                    "bundled Cortana runtime timed out after {} seconds",
                    limit.as_secs()
                ));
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
        let mut child = self
            .command(args)
            .spawn()
            .map_err(|error| format!("run bundled Cortana runtime: {error}"))?;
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
            let event = tokio::select! {
                status = child.wait() => match status {
                    Ok(status) => CliEvent::Exited(status.code()),
                    Err(error) => CliEvent::Error(format!("wait for bundled Cortana runtime: {error}")),
                },
                // A dropped handle also lands here and ends the process.
                _ = killed => {
                    kill_group(&mut child).await;
                    CliEvent::Exited(child.wait().await.ok().and_then(|status| status.code()))
                }
            };
            drain(stdout, stderr).await;
            let _ = sender.send(event).await;
        });
        Ok((
            CliProcess {
                pid,
                kill: Some(kill),
            },
            receiver,
        ))
    }
}

impl CliProcess {
    /// Ask the process group to stop (`SIGTERM`) so the CLI can clean up; on
    /// platforms without signals, or when the signal fails, kill it instead.
    pub fn terminate(&mut self) {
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
async fn drain<T>(stdout: JoinHandle<T>, stderr: JoinHandle<T>) -> (Option<T>, Option<T>) {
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

/// Kill a child's whole process group, then the child itself.
async fn kill_group(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id().filter(|pid| *pid > 0 && *pid <= i32::MAX as u32) {
        // SAFETY: kill(2) with a negative pid signals that process group.
        unsafe {
            libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
        }
    }
    let _ = child.kill().await;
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

    use std::path::Path;

    use super::CortanaCli;

    /// The `cortana` binary beside the test executable, copied there from
    /// the Tauri crate's prepared `binaries/cortana-<target>` when missing
    /// (`bun run --cwd apps/desktop prepare:sidecar`). `None` when neither
    /// exists or the copy is not a real executable, so the caller can skip.
    pub fn bundled_cli() -> Option<CortanaCli> {
        let cli = CortanaCli::beside_current_exe().ok()?;
        let usable = |path: &Path| path.metadata().is_ok_and(|metadata| metadata.len() > 0);
        if !usable(cli.executable()) {
            let binaries = Path::new(env!("CARGO_MANIFEST_DIR")).join("../src-tauri/binaries");
            let candidate = std::fs::read_dir(binaries)
                .ok()?
                .flatten()
                .map(|entry| entry.path())
                .find(|path| {
                    usable(path)
                        && path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| name.starts_with("cortana-"))
                })?;
            std::fs::copy(candidate, cli.executable()).ok()?;
        }
        Some(cli)
    }

    /// Print why a test that needs the real runtime did nothing.
    pub fn skip(test: &str) {
        eprintln!(
            "SKIP {test}: no bundled `cortana` next to the test executable; \
             run `bun run --cwd apps/desktop prepare:sidecar` first"
        );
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
