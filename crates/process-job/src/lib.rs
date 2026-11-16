//! Shared Windows process-tree ownership used by the desktop host and runtime.

#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub use windows::{JobObject, SUSPENDED_CREATION_FLAG};

#[cfg(all(test, windows))]
mod tests {
    use std::{
        fs,
        io::{Read, Write},
        os::windows::io::{AsHandle, AsRawHandle},
        process::{Command, Stdio},
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread,
        time::{Duration, Instant},
    };

    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
    };

    use super::{JobObject, SUSPENDED_CREATION_FLAG};

    const CHILD_MODE: &str = "CORTANA_PROCESS_JOB_TEST_CHILD";
    const PID_FILE: &str = "CORTANA_PROCESS_JOB_TEST_PID_FILE";
    const SUSPENDED_MODE: &str = "CORTANA_PROCESS_JOB_SUSPENDED_TEST";

    fn gated_child(path: &std::path::Path) -> std::process::Child {
        Command::new(std::env::current_exe().expect("test executable"))
            .args([
                "--exact",
                "tests::job_owns_only_assigned_descendant_trees",
                "--nocapture",
            ])
            .env(CHILD_MODE, "intermediate")
            .env(PID_FILE, path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn gated test process")
    }

    fn wait_for_pid(path: &std::path::Path) -> u32 {
        let until = Instant::now() + Duration::from_secs(15);
        loop {
            if let Ok(value) = fs::read_to_string(path)
                && let Ok(pid) = value.parse::<u32>()
                && pid > 0
            {
                return pid;
            }
            assert!(
                Instant::now() < until,
                "gated child did not launch descendant"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn process_wait_handle(pid: u32) -> HANDLE {
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        assert!(!handle.is_null(), "open descendant process for wait");
        handle
    }

    fn wait(handle: HANDLE, timeout: Duration) -> u32 {
        unsafe { WaitForSingleObject(handle, timeout.as_millis() as u32) }
    }

    // Reap even if an assertion or job assignment fails before ownership.
    struct ChildGuard(std::process::Child);

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn suspended_child_runs_only_after_job_assignment_and_resume() {
        if std::env::var(SUSPENDED_MODE).as_deref() == Ok("child") {
            fs::write(
                std::env::var_os(PID_FILE).expect("marker path"),
                std::process::id().to_string(),
            )
            .expect("publish child startup");
            loop {
                thread::sleep(Duration::from_secs(60));
            }
        }

        use std::os::windows::process::CommandExt;

        let temp = std::env::temp_dir().join(format!("cortana-suspended-{}", std::process::id()));
        fs::create_dir(&temp).expect("create test directory");
        let marker = temp.join("started.pid");
        let job = JobObject::new_with_memory_limit_mb(Some(512)).expect("create process job");
        let mut child = ChildGuard(
            Command::new(std::env::current_exe().expect("test executable"))
                .args([
                    "--exact",
                    "tests::suspended_child_runs_only_after_job_assignment_and_resume",
                    "--nocapture",
                ])
                .env(SUSPENDED_MODE, "child")
                .env(PID_FILE, &marker)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(SUSPENDED_CREATION_FLAG)
                .spawn()
                .expect("spawn suspended child"),
        );

        thread::sleep(Duration::from_millis(100));
        assert!(
            !marker.exists(),
            "suspended child ran before job assignment"
        );
        let mismatch = job
            .assign_and_resume_suspended(child.0.as_handle(), child.0.id() ^ 1)
            .expect_err("a mismatched process id must be rejected");
        assert_eq!(mismatch.kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(job.active_processes().expect("job state"), 0);
        assert!(!marker.exists(), "mismatched child must not start");
        job.assign_and_resume_suspended(child.0.as_handle(), child.0.id())
            .expect("assign before resume");
        let pid = wait_for_pid(&marker);
        assert!(job.committed_memory_mb().is_ok());
        assert!(job.resident_memory_mb().is_ok());
        job.terminate().expect("terminate assigned child");
        assert_eq!(
            wait(child.0.as_raw_handle(), Duration::from_secs(10)),
            WAIT_OBJECT_0
        );
        let _ = child.0.wait();
        let _ = pid;
        fs::remove_dir_all(temp).expect("remove test directory");
    }

    #[test]
    fn failed_job_assignment_keeps_connector_startup_gate_closed() {
        let temp = std::env::temp_dir().join(format!("cortana-job-fail-{}", std::process::id()));
        fs::create_dir(&temp).expect("create test directory");
        let grandchild_pid = temp.join("must-not-start.pid");
        let mut child = gated_child(&grandchild_pid);
        // Keep the test child and any accidental descendants owned even if an
        // assertion fails before its startup gate is closed.
        let cleanup_job = JobObject::new().expect("create test cleanup job");
        cleanup_job
            .assign(child.as_handle())
            .expect("assign gated test child to cleanup job");
        let job = JobObject::new().expect("create job");

        let mut gate = child.stdin.take().expect("startup gate");
        let release_polled = Arc::new(AtomicBool::new(false));
        let release_was_polled = Arc::clone(&release_polled);
        let release = std::future::poll_fn(move |_| {
            gate.write_all(&[1]).expect("release assigned child");
            release_was_polled.store(true, Ordering::SeqCst);
            std::task::Poll::Ready(Ok::<(), std::io::Error>(()))
        });
        // Exercise the exact assignment-before-release method used by both
        // production wrappers. On assignment failure the future is dropped
        // without polling, which closes the child gate as the callers' error
        // path does.
        let non_process = fs::File::open(std::env::current_exe().expect("test executable"))
            .expect("open non-process handle");
        assert!(
            job.assign_before_release(non_process.as_handle(), release)
                .is_err()
        );
        assert!(!release_polled.load(Ordering::SeqCst));
        let child_wait = wait(child.as_raw_handle(), Duration::from_secs(10));
        if child_wait != WAIT_OBJECT_0 {
            // The cleanup job is a kill-on-close owner, so dropping it unblocks
            // the child and kills any descendants before we reap the process.
            drop(cleanup_job);
            let _ = child.wait();
            panic!("unreleased child did not exit after assignment failed: {child_wait}");
        }
        assert!(
            !child.wait().expect("reap unreleased child").success(),
            "a closed startup gate must make the child fail before connector launch"
        );
        assert!(
            !grandchild_pid.exists(),
            "connector code ran before assignment"
        );
        drop(job);
        drop(cleanup_job);
        fs::remove_dir_all(temp).expect("remove test directory");
    }

    #[test]
    fn job_owns_only_assigned_descendant_trees() {
        match std::env::var(CHILD_MODE).as_deref() {
            Ok("grandchild") => {
                fs::write(
                    std::env::var_os(PID_FILE).expect("pid file path"),
                    std::process::id().to_string(),
                )
                .expect("write grandchild id");
                loop {
                    thread::sleep(Duration::from_secs(60));
                }
            }
            Ok("intermediate") => {
                let mut gate = [0; 1];
                std::io::stdin()
                    .read_exact(&mut gate)
                    .expect("read startup gate");
                assert_eq!(gate, [1]);
                let pid_path =
                    std::path::PathBuf::from(std::env::var_os(PID_FILE).expect("pid file path"));
                let grandchild = Command::new(std::env::current_exe().expect("test executable"))
                    .args([
                        "--exact",
                        "tests::job_owns_only_assigned_descendant_trees",
                        "--nocapture",
                    ])
                    .env(CHILD_MODE, "grandchild")
                    .env(PID_FILE, std::env::var_os(PID_FILE).expect("pid file path"))
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .expect("spawn grandchild");
                // Close this parent's process handle; the kernel job retains the child.
                let grandchild: std::os::windows::io::OwnedHandle = grandchild.into();
                drop(grandchild);
                // Return as soon as the grandchild has published its identity. The
                // outer test then proves that the job retains the grandchild after
                // this immediate parent exits.
                wait_for_pid(&pid_path);
                return;
            }
            _ => {}
        }

        let temp = std::env::temp_dir().join(format!("cortana-job-test-{}", std::process::id()));
        fs::create_dir(&temp).expect("create test directory");
        let first_pid = temp.join("first.pid");
        let second_pid = temp.join("second.pid");
        let first_job = JobObject::new().expect("create first job");
        let second_job = JobObject::new().expect("create second job");
        let mut first = gated_child(&first_pid);
        let mut second = gated_child(&second_pid);
        first_job
            .assign(first.as_handle())
            .expect("assign first process before gate");
        second_job
            .assign(second.as_handle())
            .expect("assign second process before gate");
        first
            .stdin
            .take()
            .expect("first startup gate")
            .write_all(&[1])
            .expect("release first");
        second
            .stdin
            .take()
            .expect("second startup gate")
            .write_all(&[1])
            .expect("release second");

        let first_descendant_pid = wait_for_pid(&first_pid);
        let second_descendant_pid = wait_for_pid(&second_pid);
        assert!(first.wait().expect("wait for first parent").success());
        assert!(second.wait().expect("wait for second parent").success());
        let first_descendant = process_wait_handle(first_descendant_pid);
        let second_descendant = process_wait_handle(second_descendant_pid);
        assert_eq!(
            wait(first_descendant, Duration::from_millis(100)),
            WAIT_TIMEOUT,
            "grandchild survives its immediate parent while its job remains open"
        );
        assert_eq!(
            wait(second_descendant, Duration::from_millis(100)),
            WAIT_TIMEOUT,
            "sibling job remains alive after its immediate parent exits"
        );
        first_job.terminate().expect("terminate first job");
        assert_eq!(
            wait(first_descendant, Duration::from_secs(10)),
            WAIT_OBJECT_0
        );
        assert_eq!(
            wait(second_descendant, Duration::from_millis(100)),
            WAIT_TIMEOUT
        );

        drop(second_job);
        assert_eq!(
            wait(second_descendant, Duration::from_secs(10)),
            WAIT_OBJECT_0
        );
        unsafe {
            CloseHandle(first_descendant);
            CloseHandle(second_descendant);
        }
        fs::remove_dir_all(temp).expect("remove test directory");
    }
}
