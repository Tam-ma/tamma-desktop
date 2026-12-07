//! Creating the AppContainer process: suspended, in its job from the first instruction, with only
//! the given standard handles inherited; checked; then resumed.

#![allow(unsafe_code)]

use std::os::windows::io::{AsRawHandle, OwnedHandle};

use windows_sys::Win32::Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE};
use windows_sys::Win32::Security::SECURITY_CAPABILITIES;
use windows_sys::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetCurrentProcess,
    InitializeProcThreadAttributeList, ResumeThread, TerminateProcess, UpdateProcThreadAttribute,
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    PROC_THREAD_ATTRIBUTE_JOB_LIST, PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
    STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

use super::ffi::{last_error, own, AlignedBuf, OsError};
use super::job::Job;
use super::sid::ContainerSid;
use super::token::ChildToken;

/// An initialized `PROC_THREAD_ATTRIBUTE_LIST`, deleted on drop.
pub(super) struct AttrList {
    buf: AlignedBuf,
}

impl AttrList {
    pub(super) fn new(count: u32) -> Result<Self, OsError> {
        let mut size = 0usize;
        // SAFETY: size query; fails with ERROR_INSUFFICIENT_BUFFER by design.
        unsafe { InitializeProcThreadAttributeList(std::ptr::null_mut(), count, 0, &mut size) };
        if size == 0 {
            return Err(last_error("attr_list_size"));
        }
        let mut buf = AlignedBuf::new(size);
        // SAFETY: the buffer holds at least `size` bytes.
        if unsafe { InitializeProcThreadAttributeList(buf.as_mut_ptr(), count, 0, &mut size) } == 0
        {
            return Err(last_error("attr_list_init"));
        }
        Ok(AttrList { buf })
    }

    pub(super) fn ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.buf.as_mut_ptr()
    }

    /// # Safety
    /// `value` must stay valid until the process is created.
    pub(super) unsafe fn set(
        &mut self,
        attribute: u32,
        value: *const core::ffi::c_void,
        size: usize,
    ) -> Result<(), OsError> {
        if UpdateProcThreadAttribute(
            self.ptr(),
            0,
            attribute as usize,
            value,
            size,
            std::ptr::null_mut(),
            std::ptr::null(),
        ) == 0
        {
            return Err(last_error("attr_list_update"));
        }
        Ok(())
    }
}

impl Drop for AttrList {
    fn drop(&mut self) {
        // SAFETY: initialized in `new`.
        unsafe { DeleteProcThreadAttributeList(self.ptr()) };
    }
}

/// An inheritable duplicate of `h` for the child (closed in the parent once it is created).
pub(super) fn inheritable(h: HANDLE) -> Result<OwnedHandle, OsError> {
    let mut dup: HANDLE = std::ptr::null_mut();
    // SAFETY: duplicates within this process; `dup` is ours to close.
    let ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            h,
            GetCurrentProcess(),
            &mut dup,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    };
    own(if ok == 0 { std::ptr::null_mut() } else { dup })
        .ok_or_else(|| last_error("duplicate_std_handle"))
}

/// Kills a suspended child that failed a check, before it ran a single instruction of its own.
fn kill(process: &OwnedHandle, job: &Job) {
    job.terminate();
    // SAFETY: a process handle we own.
    unsafe { TerminateProcess(process.as_raw_handle(), 1) };
}

/// Why the per-spawn check refused a child. Closed codes.
pub(crate) fn check(sid: &ContainerSid, process: &OwnedHandle, job: &Job) -> Result<(), OsError> {
    if !job.contains(process.as_raw_handle())? {
        return Err(OsError::new("check_not_in_job"));
    }
    let token = ChildToken::open(process.as_raw_handle())?;
    if !token.is_app_container()? {
        return Err(OsError::new("check_not_app_container"));
    }
    if !token.app_container_sid_is(|s| sid.equals(s))? {
        return Err(OsError::new("check_wrong_container"));
    }
    if token.capability_count()? != 0 {
        return Err(OsError::new("check_has_capabilities"));
    }
    Ok(())
}

/// Creates `application` (NUL-terminated) in the AppContainer `sid` with no capabilities,
/// suspended and inside `job` from creation; runs the per-spawn [`check`]; resumes it.
/// `std_handles` (stdin, stdout, stderr; null for none) are the only handles it inherits.
/// `environment` is a double-NUL-terminated Unicode block, or `None` to inherit the
/// caller's environment. A child that fails the check is killed before it runs.
pub(crate) fn create(
    sid: &ContainerSid,
    job: &Job,
    application: &[u16],
    mut command_line: Vec<u16>,
    cwd: &[u16],
    std_handles: [HANDLE; 3],
    environment: Option<&[u16]>,
) -> Result<OwnedHandle, OsError> {
    let environment = match environment {
        Some(block) if block.ends_with(&[0, 0]) => block.as_ptr().cast(),
        Some(_) => return Err(OsError::new("environment_termination")),
        None => std::ptr::null(),
    };
    let mut owned: Vec<OwnedHandle> = Vec::new();
    let mut stdio: [HANDLE; 3] = [std::ptr::null_mut(); 3];
    for (slot, &h) in stdio.iter_mut().zip(std_handles.iter()) {
        if !h.is_null() && h != windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
            let dup = inheritable(h)?;
            *slot = dup.as_raw_handle();
            owned.push(dup);
        }
    }
    let inherit: Vec<HANDLE> = owned.iter().map(|h| h.as_raw_handle()).collect();
    let jobs: [HANDLE; 1] = [job.raw()];
    let caps = SECURITY_CAPABILITIES {
        AppContainerSid: sid.psid(),
        Capabilities: std::ptr::null_mut(),
        CapabilityCount: 0,
        Reserved: 0,
    };

    let mut attrs = AttrList::new(if inherit.is_empty() { 2 } else { 3 })?;
    // SAFETY: `inherit`, `jobs` and `caps` live until after CreateProcessW returns.
    unsafe {
        attrs.set(
            PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
            (&caps as *const SECURITY_CAPABILITIES).cast(),
            size_of::<SECURITY_CAPABILITIES>(),
        )?;
        attrs.set(
            PROC_THREAD_ATTRIBUTE_JOB_LIST,
            jobs.as_ptr().cast(),
            size_of_val(&jobs),
        )?;
        if !inherit.is_empty() {
            attrs.set(
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                inherit.as_ptr().cast(),
                size_of::<HANDLE>() * inherit.len(),
            )?;
        }
    }

    let mut si = STARTUPINFOEXW::default();
    si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    si.StartupInfo.hStdInput = stdio[0];
    si.StartupInfo.hStdOutput = stdio[1];
    si.StartupInfo.hStdError = stdio[2];
    si.lpAttributeList = attrs.ptr();

    let flags = EXTENDED_STARTUPINFO_PRESENT
        | CREATE_SUSPENDED
        | CREATE_UNICODE_ENVIRONMENT
        | CREATE_NO_WINDOW;
    let mut pi = PROCESS_INFORMATION::default();
    // SAFETY: every pointer is valid for the call; `command_line` is a mutable NUL-terminated
    // buffer; inheritance is limited to `inherit` by the HANDLE_LIST attribute (and is off
    // entirely when there is nothing to inherit).
    let ok = unsafe {
        CreateProcessW(
            application.as_ptr(),
            command_line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            i32::from(!inherit.is_empty()),
            flags,
            environment,
            cwd.as_ptr(),
            &si.StartupInfo,
            &mut pi,
        )
    };
    if ok == 0 {
        return Err(last_error("create_process"));
    }
    drop(attrs);
    // The child has its own copies now.
    drop(owned);
    let process = own(pi.hProcess).ok_or(OsError::new("create_process_handle"))?;
    let thread = own(pi.hThread);

    if let Err(e) = check(sid, &process, job) {
        kill(&process, job);
        return Err(e);
    }
    let Some(thread) = thread else {
        kill(&process, job);
        return Err(OsError::new("create_process_thread"));
    };
    // SAFETY: the suspended main thread we own.
    if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
        let e = last_error("resume_thread");
        kill(&process, job);
        return Err(e);
    }
    Ok(process)
}
