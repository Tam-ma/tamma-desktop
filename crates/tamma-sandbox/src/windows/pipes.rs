//! Starting a program that talks to Tamma over two anonymous pipes named on its command line by
//! handle value: the headless browser's DevTools pipe (`--remote-debugging-io-pipes=<read>,<write>`),
//! so the browser opens no debugging port anyone else on this computer could connect to.
//!
//! The program inherits exactly its two pipe ends and its stderr (`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`);
//! Tamma keeps the other ends, which no other process is given. Like [`super::spawn`], the
//! inheritable copies exist from just before `CreateProcessW` until it returns, so a program
//! another thread starts with std's inherit-everything spawn in that window could inherit them
//! too; it would not know their values.

#![allow(unsafe_code)]

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::ExitStatusExt;
use std::path::Path;
use std::process::ExitStatus;

use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW,
    EXTENDED_STARTUPINFO_PRESENT, INFINITE, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

use super::ffi::{wide, wide_z, OsError};
use super::spawn::{inheritable, AttrList};
use crate::winplan;

/// A program started by [`spawn_with_pipes`]. Like [`std::process::Child`], dropping it neither
/// kills nor waits for the program.
#[derive(Debug)]
pub struct PipedChild {
    process: OwnedHandle,
    pid: u32,
    status: Option<ExitStatus>,
}

/// Tamma's ends of a [`spawn_with_pipes`] program's pipes.
#[derive(Debug)]
pub struct PipeEnds {
    /// What Tamma writes; the program reads it from the first handle in its switch.
    pub to_child: File,
    /// What the program writes to the second handle in its switch.
    pub from_child: File,
    /// The program's standard error.
    pub stderr: File,
}

fn os(e: OsError) -> io::Error {
    match i32::try_from(e.code) {
        Ok(code) if code != 0 => io::Error::from_raw_os_error(code),
        _ => io::Error::other(e.op),
    }
}

/// An anonymous pipe, neither end inheritable: (read end, write end).
fn pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
    let mut read: HANDLE = std::ptr::null_mut();
    let mut write: HANDLE = std::ptr::null_mut();
    // SAFETY: both out-pointers are valid; no security attributes, so neither end is inheritable.
    if unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreatePipe succeeded, so both are open handles that only this process holds.
    Ok(unsafe {
        (
            OwnedHandle::from_raw_handle(read),
            OwnedHandle::from_raw_handle(write),
        )
    })
}

/// Starts `program` with `args`, then the switch `switch(read, write)` builds from the handle
/// values of its two pipe ends: it reads what Tamma writes to [`PipedChild::to_child`] from
/// `read`, and what it writes to `write` arrives on [`PipedChild::from_child`]. No standard
/// input or output, no console window.
pub fn spawn_with_pipes(
    program: &Path,
    args: &[String],
    switch: impl FnOnce(usize, usize) -> String,
) -> io::Result<(PipedChild, PipeEnds)> {
    let (child_reads, to_child) = pipe()?;
    let (from_child, child_writes) = pipe()?;
    let (stderr, child_stderr) = pipe()?;
    let ends = [
        inheritable(child_reads.as_raw_handle()).map_err(os)?,
        inheritable(child_writes.as_raw_handle()).map_err(os)?,
        inheritable(child_stderr.as_raw_handle()).map_err(os)?,
    ];
    drop((child_reads, child_writes, child_stderr));
    let inherit: [HANDLE; 3] = [
        ends[0].as_raw_handle(),
        ends[1].as_raw_handle(),
        ends[2].as_raw_handle(),
    ];

    let mut line_args: Vec<Vec<u16>> = args.iter().map(|a| wide(OsStr::new(a))).collect();
    line_args.push(wide(OsStr::new(&switch(
        inherit[0] as usize,
        inherit[1] as usize,
    ))));
    let application = wide_z(program.as_os_str()).map_err(os)?;
    let mut line = winplan::command_line(&wide(program.as_os_str()), &line_args)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;

    let mut attrs = AttrList::new(1).map_err(os)?;
    // SAFETY: `inherit` lives until after CreateProcessW returns.
    unsafe {
        attrs.set(
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
            inherit.as_ptr().cast(),
            size_of_val(&inherit),
        )
    }
    .map_err(os)?;
    let mut si = STARTUPINFOEXW::default();
    si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    si.StartupInfo.hStdError = inherit[2];
    si.lpAttributeList = attrs.ptr();
    let mut pi = PROCESS_INFORMATION::default();
    // SAFETY: every pointer is valid for the call; `line` is a mutable NUL-terminated buffer;
    // inheritance is limited to `inherit` by the HANDLE_LIST attribute.
    let ok = unsafe {
        CreateProcessW(
            application.as_ptr(),
            line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW,
            std::ptr::null(),
            std::ptr::null(),
            &si.StartupInfo,
            &mut pi,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    drop(attrs);
    // The program has its own copies now; ours would keep its pipes open after it exits.
    drop(ends);
    // SAFETY: CreateProcessW succeeded, so both are open handles this process owns.
    let (process, thread) = unsafe {
        (
            OwnedHandle::from_raw_handle(pi.hProcess),
            OwnedHandle::from_raw_handle(pi.hThread),
        )
    };
    drop(thread);
    Ok((
        PipedChild {
            process,
            pid: pi.dwProcessId,
            status: None,
        },
        PipeEnds {
            to_child: File::from(to_child),
            from_child: File::from(from_child),
            stderr: File::from(stderr),
        },
    ))
}

impl PipedChild {
    /// The program's process id.
    pub fn id(&self) -> u32 {
        self.pid
    }

    fn exit_status(&mut self) -> io::Result<ExitStatus> {
        let mut code = 0u32;
        // SAFETY: a process handle we own; `code` is a valid out-pointer.
        if unsafe { GetExitCodeProcess(self.process.as_raw_handle(), &mut code) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let status = ExitStatus::from_raw(code);
        self.status = Some(status);
        Ok(status)
    }

    fn wait_for(&mut self, millis: u32) -> io::Result<Option<ExitStatus>> {
        if let Some(status) = self.status {
            return Ok(Some(status));
        }
        // SAFETY: a process handle we own.
        match unsafe { WaitForSingleObject(self.process.as_raw_handle(), millis) } {
            WAIT_OBJECT_0 => self.exit_status().map(Some),
            WAIT_TIMEOUT => Ok(None),
            _ => Err(io::Error::last_os_error()),
        }
    }

    /// The exit status if the program has exited, without waiting.
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.wait_for(0)
    }

    /// Waits for the program to exit.
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        self.wait_for(INFINITE)?
            .ok_or_else(|| io::Error::other("wait_process"))
    }

    /// Ends the program (not its children). A program that already exited is not an error.
    pub fn kill(&mut self) -> io::Result<()> {
        // SAFETY: a process handle we own.
        if unsafe { TerminateProcess(self.process.as_raw_handle(), 1) } != 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        match self.try_wait()? {
            Some(_) => Ok(()),
            None => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use std::io::{Read, Write};

    /// PowerShell opens its two pipe ends by the handle values on its command line, the way the
    /// browser does with its switch: it echoes what Tamma writes and writes a mark to stderr.
    /// Once it exits, both pipes read as ended, so Tamma holds no copy of the program's ends.
    #[test]
    fn the_program_talks_over_the_pipes_named_on_its_command_line_and_nothing_else() {
        let powershell = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        let args = ["-NoProfile", "-NonInteractive", "-Command"].map(String::from);
        let (mut child, ends) = spawn_with_pipes(&powershell, &args, |read, write| {
            format!(
                "$h = {{ param($v, $a) [IO.FileStream]::new([Microsoft.Win32.SafeHandles.SafeFileHandle]::new([IntPtr]$v, $true), $a) }}; \
                 $r = & $h {read} 'Read'; $w = & $h {write} 'Write'; \
                 $b = New-Object byte[] 64; $n = $r.Read($b, 0, 64); \
                 $w.Write($b, 0, $n); $w.Close(); [Console]::Error.Write('stderr-mark')"
            )
        })
        .unwrap();
        assert!(child.id() > 0);
        let mut input = ends.to_child;
        input.write_all(b"over the pipe").unwrap();
        let mut echoed = String::new();
        let mut from_child = ends.from_child;
        from_child.read_to_string(&mut echoed).unwrap();
        assert_eq!(echoed, "over the pipe");
        let mut stderr = String::new();
        let mut child_stderr = ends.stderr;
        child_stderr.read_to_string(&mut stderr).unwrap();
        assert!(stderr.contains("stderr-mark"), "{stderr}");
        assert!(child.wait().unwrap().success());
        assert!(child.try_wait().unwrap().unwrap().success());
        // Ending a program that already exited is not an error.
        child.kill().unwrap();
        drop(input);
    }

    #[test]
    fn a_running_program_is_ended_and_its_status_read() {
        let ping = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join(r"System32\PING.EXE");
        let args = ["-n", "30", "127.0.0.1"].map(String::from);
        let (mut child, _ends) = spawn_with_pipes(&ping, &args, |_, _| "-4".to_owned()).unwrap();
        assert!(child.try_wait().unwrap().is_none());
        child.kill().unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(1));
    }

    #[test]
    fn a_program_that_cannot_start_is_an_error() {
        let missing = std::env::temp_dir().join("tamma-no-such-program.exe");
        assert!(spawn_with_pipes(&missing, &[], |_, _| String::new()).is_err());
        let quoted = std::path::PathBuf::from("C:\\a\"b.exe");
        assert_eq!(
            spawn_with_pipes(&quoted, &[], |_, _| String::new())
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
