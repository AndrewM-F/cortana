use std::{
    future::Future,
    io,
    mem::{offset_of, size_of},
    os::windows::io::{AsRawHandle, BorrowedHandle},
    thread,
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    },
    System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_JOB_MEMORY,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
        JOBOBJECT_BASIC_PROCESS_ID_LIST, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectBasicAccountingInformation, JobObjectBasicProcessIdList,
        JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
        TerminateJobObject,
    },
    System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
    System::Threading::{
        CREATE_SUSPENDED, GetProcessId, GetProcessIdOfThread, OpenProcess, OpenThread,
        PROCESS_QUERY_INFORMATION, PROCESS_VM_READ, ResumeThread, THREAD_QUERY_LIMITED_INFORMATION,
        THREAD_SUSPEND_RESUME,
    },
};

pub const SUSPENDED_CREATION_FLAG: u32 = CREATE_SUSPENDED;

/// An owned Windows process tree. Descendants stay in the job unless they are
/// explicitly allowed to break away; this job does not enable breakaway.
pub struct JobObject {
    handle: HANDLE,
}

// Kernel job handles can be called from any thread. The handle is uniquely
// owned here and closed only after all owners of this value are dropped.
unsafe impl Send for JobObject {}
unsafe impl Sync for JobObject {}

impl JobObject {
    /// Creates an empty job whose last-handle close terminates all members.
    pub fn new() -> io::Result<Self> {
        Self::new_with_memory_limit_mb(None)
    }

    /// Creates an owned job and optionally applies a kernel-enforced committed
    /// memory limit. Windows does not expose per-job resident-set accounting;
    /// callers must label this sample as committed memory.
    pub fn new_with_memory_limit_mb(memory_limit_mb: Option<u64>) -> io::Result<Self> {
        let memory_limit_bytes = memory_limit_mb
            .filter(|limit| *limit > 0)
            .map(|limit| {
                limit
                    .checked_mul(1024 * 1024)
                    .and_then(|bytes| usize::try_from(bytes).ok())
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidInput, "memory limit is too large")
                    })
            })
            .transpose()?;
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }

        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if let Some(bytes) = memory_limit_bytes {
            limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
            limits.JobMemoryLimit = bytes;
        }
        let configured = unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if configured == 0 {
            let error = io::Error::last_os_error();
            unsafe {
                CloseHandle(handle);
            }
            return Err(error);
        }
        Ok(Self { handle })
    }

    /// Assigns a process created with `CREATE_SUSPENDED`, then resumes only
    /// its initial thread. The executable cannot create descendants before
    /// kernel job ownership is established.
    pub fn assign_and_resume_suspended(
        &self,
        process: BorrowedHandle<'_>,
        pid: u32,
    ) -> io::Result<()> {
        let raw_process = process.as_raw_handle();
        let actual_pid = unsafe { GetProcessId(raw_process) };
        if actual_pid == 0 {
            return Err(io::Error::last_os_error());
        }
        if actual_pid != pid {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "process id does not match handle",
            ));
        }
        if let Err(error) = self.assign(process) {
            terminate_process(raw_process);
            return Err(error);
        }
        if let Err(error) = resume_initial_thread(pid) {
            let _ = self.terminate_members();
            return Err(error);
        }
        Ok(())
    }

    /// Assigns a process before its startup gate is released.
    pub fn assign(&self, process: BorrowedHandle<'_>) -> io::Result<()> {
        let process = process.as_raw_handle();
        if process.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot assign a null process handle to a job",
            ));
        }
        if unsafe { AssignProcessToJobObject(self.handle, process) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Assigns a gated process before returning its startup-release future.
    ///
    /// The future is not polled here: callers can only release the process after
    /// this method returns `Ok`, which makes the assignment/gate ordering directly
    /// testable without changing how the caller writes its platform-specific gate.
    pub fn assign_before_release<F, T>(
        &self,
        process: BorrowedHandle<'_>,
        release: F,
    ) -> io::Result<F>
    where
        F: Future<Output = T>,
    {
        self.assign(process)?;
        Ok(release)
    }

    /// Terminates all current members; closing the handle remains a fallback.
    ///
    /// Blocks the calling thread (polling every 10 ms, up to 5 s) until the
    /// job is empty. Async callers should use [`JobObject::terminate_members`]
    /// and poll [`JobObject::active_processes`] with an async sleep instead.
    pub fn terminate(&self) -> io::Result<()> {
        self.terminate_members()?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if self.active_processes()? == 0 {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "processes remained in the terminated Job Object",
                ));
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Asks the kernel to terminate every member, without waiting for them
    /// to exit.
    pub fn terminate_members(&self) -> io::Result<()> {
        if unsafe { TerminateJobObject(self.handle, 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// The number of processes currently in the job.
    pub fn active_processes(&self) -> io::Result<u32> {
        Ok(self.accounting()?.ActiveProcesses)
    }

    /// Cumulative user and kernel CPU time for job members.
    pub fn cpu_time(&self) -> io::Result<std::time::Duration> {
        let accounting = self.accounting()?;
        let ticks = u64::try_from(
            accounting
                .TotalUserTime
                .saturating_add(accounting.TotalKernelTime),
        )
        .map_err(io::Error::other)?;
        Ok(std::time::Duration::from_nanos(ticks.saturating_mul(100)))
    }

    fn accounting(&self) -> io::Result<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION> {
        let mut accounting = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        let queried = unsafe {
            QueryInformationJobObject(
                self.handle,
                JobObjectBasicAccountingInformation,
                (&mut accounting as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                std::ptr::null_mut(),
            )
        };
        if queried == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(accounting)
    }

    /// Current committed memory for every process in this job, in MiB.
    pub fn committed_memory_mb(&self) -> io::Result<u64> {
        #[repr(C)]
        struct MemoryUsageInformation {
            job_memory: usize,
            peak_job_memory_used: usize,
        }
        const JOB_OBJECT_MEMORY_USAGE_INFORMATION: i32 = 28;
        let mut usage = MemoryUsageInformation {
            job_memory: 0,
            peak_job_memory_used: 0,
        };
        let queried = unsafe {
            QueryInformationJobObject(
                self.handle,
                JOB_OBJECT_MEMORY_USAGE_INFORMATION,
                (&mut usage as *mut MemoryUsageInformation).cast(),
                size_of::<MemoryUsageInformation>() as u32,
                std::ptr::null_mut(),
            )
        };
        if queried == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((usage.job_memory as u64).div_ceil(1024 * 1024))
    }

    /// Sums resident working-set bytes for the processes currently owned by
    /// this job. Handles are revalidated against the job to avoid sampling a
    /// different process if a PID exits and is reused during the query.
    pub fn resident_memory_mb(&self) -> io::Result<u64> {
        const MAX_JOB_PROCESSES: usize = 4096;
        const PROCESS_ID_START: usize =
            offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList) / size_of::<usize>();
        let mut storage = vec![0_usize; PROCESS_ID_START + MAX_JOB_PROCESSES];
        let queried = unsafe {
            QueryInformationJobObject(
                self.handle,
                JobObjectBasicProcessIdList,
                storage.as_mut_ptr().cast(),
                u32::try_from(storage.len() * size_of::<usize>()).unwrap_or(u32::MAX),
                std::ptr::null_mut(),
            )
        };
        if queried == 0 {
            return Err(io::Error::last_os_error());
        }
        let list = unsafe { &*storage.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() };
        let count = list.NumberOfProcessIdsInList as usize;
        if list.NumberOfAssignedProcesses as usize > count || count > MAX_JOB_PROCESSES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Job Object process list is incomplete",
            ));
        }
        let mut working_set_bytes = 0_u64;
        for &pid in &storage[PROCESS_ID_START..PROCESS_ID_START + count] {
            let Ok(pid) = u32::try_from(pid) else {
                continue;
            };
            let process =
                unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid) };
            if process.is_null() {
                return Err(io::Error::last_os_error());
            }
            let mut belongs_to_job = 0;
            let verified = unsafe { IsProcessInJob(process, self.handle, &mut belongs_to_job) };
            if verified == 0 {
                let error = io::Error::last_os_error();
                unsafe {
                    CloseHandle(process);
                }
                return Err(error);
            }
            if belongs_to_job == 0 {
                unsafe {
                    CloseHandle(process);
                }
                continue;
            }
            let mut counters = PROCESS_MEMORY_COUNTERS {
                cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
                ..PROCESS_MEMORY_COUNTERS::default()
            };
            let measured = if unsafe {
                K32GetProcessMemoryInfo(
                    process,
                    &mut counters,
                    size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
                )
            } == 0
            {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            };
            unsafe {
                CloseHandle(process);
            }
            measured?;
            working_set_bytes = working_set_bytes.saturating_add(counters.WorkingSetSize as u64);
        }
        Ok(working_set_bytes.div_ceil(1024 * 1024))
    }
}

fn terminate_process(process: HANDLE) {
    unsafe {
        let _ = windows_sys::Win32::System::Threading::TerminateProcess(process, 1);
    }
}

fn resume_initial_thread(pid: u32) -> io::Result<()> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot.is_null() || snapshot as isize == -1 {
        return Err(io::Error::last_os_error());
    }
    let mut thread = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..THREADENTRY32::default()
    };
    let mut matching_thread = None;
    let mut found = unsafe { Thread32First(snapshot, &mut thread) };
    while found != 0 {
        if thread.th32OwnerProcessID == pid {
            matching_thread = Some(thread.th32ThreadID);
            break;
        }
        found = unsafe { Thread32Next(snapshot, &mut thread) };
    }
    unsafe {
        CloseHandle(snapshot);
    }
    let thread_id = matching_thread.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "suspended process thread was not found",
        )
    })?;
    let handle = unsafe {
        OpenThread(
            THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION,
            0,
            thread_id,
        )
    };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let actual_pid = unsafe { GetProcessIdOfThread(handle) };
    if actual_pid != pid {
        let error = if actual_pid == 0 {
            io::Error::last_os_error()
        } else {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "thread owner does not match process",
            )
        };
        unsafe { CloseHandle(handle) };
        return Err(error);
    }
    let resumed = unsafe { ResumeThread(handle) };
    let error = (resumed == u32::MAX).then(io::Error::last_os_error);
    unsafe { CloseHandle(handle) };
    if let Some(error) = error {
        return Err(error);
    }
    Ok(())
}

impl Drop for JobObject {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.handle);
        }
    }
}
