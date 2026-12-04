//! The Job Object every sandboxed child runs in: kill-on-close, no breakaway, UI limits.

#![allow(unsafe_code)]

use std::os::windows::io::{AsRawHandle, OwnedHandle};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, IsProcessInJob, JobObjectBasicUIRestrictions,
    JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
    JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::SystemServices::JOB_OBJECT_UILIMIT_ALL;

use super::ffi::{last_error, own};
use crate::SandboxError;

/// One anonymous job per spawned command. Closing the last handle kills every process in it.
///
/// - `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`: the tree dies with Tamma, or when the child is dropped.
/// - No `JOB_OBJECT_LIMIT_BREAKAWAY_OK` / `SILENT_BREAKAWAY_OK`: every descendant stays in it.
/// - `JOB_OBJECT_UILIMIT_ALL`: no clipboard, no other processes' USER handles, no global atoms,
///   no desktop switching, no system parameters, no log-off.
#[derive(Debug)]
pub(crate) struct Job(OwnedHandle);

impl Job {
    pub(crate) fn new() -> Result<Self, SandboxError> {
        // SAFETY: anonymous job with the default security descriptor.
        let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        let job = Job(own(raw).ok_or_else(|| last_error("create_job"))?);

        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        // SAFETY: a valid job handle and a correctly sized structure.
        let ok = unsafe {
            SetInformationJobObject(
                job.raw(),
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return Err(last_error("job_limits"));
        }

        let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS {
            UIRestrictionsClass: JOB_OBJECT_UILIMIT_ALL,
        };
        // SAFETY: as above.
        let ok = unsafe {
            SetInformationJobObject(
                job.raw(),
                JobObjectBasicUIRestrictions,
                (&ui as *const JOBOBJECT_BASIC_UI_RESTRICTIONS).cast(),
                size_of::<JOBOBJECT_BASIC_UI_RESTRICTIONS>() as u32,
            )
        };
        if ok == 0 {
            return Err(last_error("job_ui_limits"));
        }
        Ok(job)
    }

    pub(crate) fn raw(&self) -> HANDLE {
        self.0.as_raw_handle()
    }

    /// `IsProcessInJob` for this job.
    pub(crate) fn contains(&self, process: HANDLE) -> Result<bool, SandboxError> {
        let mut inside = 0;
        // SAFETY: valid process and job handles.
        if unsafe { IsProcessInJob(process, self.raw(), &mut inside) } == 0 {
            return Err(last_error("is_process_in_job"));
        }
        Ok(inside != 0)
    }

    /// Kills every process in the job now.
    pub(crate) fn terminate(&self) {
        // SAFETY: valid job handle. A failure leaves kill-on-close to do it on drop.
        unsafe { TerminateJobObject(self.raw(), 1) };
    }
}
