use std::{
    future::Future,
    io,
    mem::size_of,
    thread,
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
        QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
    },
};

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
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }

        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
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

    /// Assigns a process before its startup gate is released.
    pub fn assign(&self, process: HANDLE) -> io::Result<()> {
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
    pub fn assign_before_release<F, T>(&self, process: HANDLE, release: F) -> io::Result<F>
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
        Ok(accounting.ActiveProcesses)
    }
}

impl Drop for JobObject {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.handle);
        }
    }
}
