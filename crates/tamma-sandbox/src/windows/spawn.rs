//! Creating a sandboxed process: suspended, in its job from the first instruction, with only its
//! three stdio handles inherited; checked; then resumed.

#![allow(unsafe_code)]

use std::fs::File;
use std::os::windows::io::{AsRawHandle, OwnedHandle};

use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT};
use windows_sys::Win32::Security::SECURITY_CAPABILITIES;
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CreateProcessAsUserW, CreateProcessW, DeleteProcThreadAttributeList,
    InitializeProcThreadAttributeList, ResumeThread, TerminateProcess, UpdateProcThreadAttribute,
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    PROC_THREAD_ATTRIBUTE_JOB_LIST, PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
    STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

use super::ffi::{last_error, own, AlignedBuf};
use super::job::Job;
use super::sid::ContainerSid;
use super::token::{ChildToken, LOW_RID};
use crate::SandboxError;

/// Who the child runs as.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Identity<'a> {
    /// An AppContainer with this SID and no capabilities.
    Container(&'a ContainerSid),
    /// The restricted low-integrity fallback token.
    Token(&'a OwnedHandle),
}

/// A created, checked and resumed process.
#[derive(Debug)]
pub(crate) struct Created {
    pub(crate) process: OwnedHandle,
    pub(crate) pid: u32,
    pub(crate) stdout: File,
    pub(crate) stderr: File,
}

/// A pipe: `(parent end, child end)`. Only the child end is inheritable.
fn pipe(child_reads: bool) -> Result<(OwnedHandle, OwnedHandle), SandboxError> {
    let mut r: HANDLE = std::ptr::null_mut();
    let mut w: HANDLE = std::ptr::null_mut();
    // SAFETY: out-pointers; non-inheritable handles by default.
    if unsafe { CreatePipe(&mut r, &mut w, std::ptr::null(), 0) } == 0 {
        return Err(last_error("create_pipe"));
    }
    let r = own(r).ok_or(SandboxError::Os {
        op: "create_pipe",
        code: 0,
    })?;
    let w = own(w).ok_or(SandboxError::Os {
        op: "create_pipe",
        code: 0,
    })?;
    let (parent, child) = if child_reads { (w, r) } else { (r, w) };
    // SAFETY: a handle we own.
    if unsafe {
        SetHandleInformation(
            child.as_raw_handle(),
            HANDLE_FLAG_INHERIT,
            HANDLE_FLAG_INHERIT,
        )
    } == 0
    {
        return Err(last_error("pipe_inherit"));
    }
    Ok((parent, child))
}

/// An initialized `PROC_THREAD_ATTRIBUTE_LIST`, deleted on drop.
struct AttrList {
    buf: AlignedBuf,
}

impl AttrList {
    fn new(count: u32) -> Result<Self, SandboxError> {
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

    fn ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.buf.as_mut_ptr()
    }

    /// # Safety
    /// `value` must stay valid until the process is created.
    unsafe fn set(
        &mut self,
        attribute: u32,
        value: *const core::ffi::c_void,
        size: usize,
    ) -> Result<(), SandboxError> {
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

/// Kills a suspended child that failed a check, before it ran a single instruction of its own.
fn kill(process: &OwnedHandle, job: &Job) {
    job.terminate();
    // SAFETY: a process handle we own.
    unsafe { TerminateProcess(process.as_raw_handle(), 1) };
}

/// The per-spawn check. AppContainer: `TokenIsAppContainer`, the expected container SID and no
/// capabilities. Fallback: Low integrity. Both: `IsProcessInJob` for this run's job.
fn check(identity: Identity<'_>, process: &OwnedHandle, job: &Job) -> Result<(), SandboxError> {
    if !job.contains(process.as_raw_handle())? {
        return Err(SandboxError::CheckFailed("not_in_job"));
    }
    let token = ChildToken::open(process.as_raw_handle())?;
    match identity {
        Identity::Container(sid) => {
            if !token.is_app_container()? {
                return Err(SandboxError::CheckFailed("not_app_container"));
            }
            if !token.app_container_sid_is(|s| sid.equals(s))? {
                return Err(SandboxError::CheckFailed("wrong_container"));
            }
            if token.capability_count()? != 0 {
                return Err(SandboxError::CheckFailed("has_capabilities"));
            }
        }
        Identity::Token(_) => {
            if token.integrity_rid()? > LOW_RID {
                return Err(SandboxError::CheckFailed("not_low_integrity"));
            }
        }
    }
    Ok(())
}

/// Creates the process suspended, places it in `job` at creation, checks it, and resumes it.
/// A child that fails the check is killed before it runs.
pub(crate) fn create(
    identity: Identity<'_>,
    job: &Job,
    application: &[u16],
    mut command_line: Vec<u16>,
    environment: &[u16],
    cwd: &[u16],
) -> Result<Created, SandboxError> {
    let (stdin_parent, stdin_child) = pipe(true)?;
    let (stdout_parent, stdout_child) = pipe(false)?;
    let (stderr_parent, stderr_child) = pipe(false)?;
    // The child sees end-of-file on stdin.
    drop(stdin_parent);

    let inherit: [HANDLE; 3] = [
        stdin_child.as_raw_handle(),
        stdout_child.as_raw_handle(),
        stderr_child.as_raw_handle(),
    ];
    let jobs: [HANDLE; 1] = [job.raw()];
    let mut caps = SECURITY_CAPABILITIES {
        AppContainerSid: std::ptr::null_mut(),
        Capabilities: std::ptr::null_mut(),
        CapabilityCount: 0,
        Reserved: 0,
    };

    let container = matches!(identity, Identity::Container(_));
    let mut attrs = AttrList::new(if container { 3 } else { 2 })?;
    // SAFETY: `inherit`, `jobs` and `caps` live until after CreateProcess* returns.
    unsafe {
        attrs.set(
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
            inherit.as_ptr().cast(),
            size_of_val(&inherit),
        )?;
        attrs.set(
            PROC_THREAD_ATTRIBUTE_JOB_LIST,
            jobs.as_ptr().cast(),
            size_of_val(&jobs),
        )?;
        if let Identity::Container(sid) = identity {
            caps.AppContainerSid = sid.psid();
            attrs.set(
                PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
                (&caps as *const SECURITY_CAPABILITIES).cast(),
                size_of::<SECURITY_CAPABILITIES>(),
            )?;
        }
    }

    let mut si = STARTUPINFOEXW::default();
    si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    si.StartupInfo.hStdInput = inherit[0];
    si.StartupInfo.hStdOutput = inherit[1];
    si.StartupInfo.hStdError = inherit[2];
    si.lpAttributeList = attrs.ptr();

    let flags = EXTENDED_STARTUPINFO_PRESENT
        | CREATE_SUSPENDED
        | CREATE_UNICODE_ENVIRONMENT
        | CREATE_NO_WINDOW;
    let mut pi = PROCESS_INFORMATION::default();
    // SAFETY: every pointer is valid for the call; `command_line` is a mutable NUL-terminated
    // buffer; handle inheritance is limited to `inherit` by the HANDLE_LIST attribute.
    let ok = unsafe {
        match identity {
            Identity::Container(_) => CreateProcessW(
                application.as_ptr(),
                command_line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
                flags,
                environment.as_ptr().cast(),
                cwd.as_ptr(),
                &si.StartupInfo,
                &mut pi,
            ),
            Identity::Token(token) => CreateProcessAsUserW(
                token.as_raw_handle(),
                application.as_ptr(),
                command_line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
                flags,
                environment.as_ptr().cast(),
                cwd.as_ptr(),
                &si.StartupInfo,
                &mut pi,
            ),
        }
    };
    if ok == 0 {
        return Err(last_error("create_process"));
    }
    drop(attrs);
    // The child has its own copies now.
    drop((stdin_child, stdout_child, stderr_child));
    let process = own(pi.hProcess).ok_or(SandboxError::Os {
        op: "create_process",
        code: 0,
    })?;
    let thread = own(pi.hThread);

    if let Err(e) = check(identity, &process, job) {
        kill(&process, job);
        return Err(e);
    }
    let Some(thread) = thread else {
        kill(&process, job);
        return Err(SandboxError::Os {
            op: "create_process_thread",
            code: 0,
        });
    };
    // SAFETY: the suspended main thread we own.
    if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
        let e = last_error("resume_thread");
        kill(&process, job);
        return Err(e);
    }
    Ok(Created {
        process,
        pid: pi.dwProcessId,
        stdout: File::from(stdout_parent),
        stderr: File::from(stderr_parent),
    })
}
