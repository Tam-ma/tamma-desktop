//! Starting a program that was just written or replaced.
//!
//! Linux refuses to run a file that any process holds open for writing (`ETXTBSY`, "Text file
//! busy"). That holder need not be the writer: a child that another thread forks while the file
//! is still open inherits the write descriptor and keeps it until that child's own `exec`. So a
//! program a tool just installed or updated, such as a CLI that updates itself while Tamma checks
//! its health, can briefly refuse to start. [`SpawnRetry`] waits that window out: it tries again
//! only on [`io::ErrorKind::ExecutableFileBusy`], and for at most one second in total.
#![allow(clippy::disallowed_types)]

use std::io;
use std::process::{Child, Command, ExitStatus, Output};
use std::time::Duration;

/// The waits between attempts: doubling, with the last trimmed so they add up to one second.
const BACKOFF: [Duration; 7] = [
    Duration::from_millis(10),
    Duration::from_millis(20),
    Duration::from_millis(40),
    Duration::from_millis(80),
    Duration::from_millis(160),
    Duration::from_millis(320),
    Duration::from_millis(370),
];

/// Starts a [`Command`], trying again for up to a second while its program is busy being written.
pub trait SpawnRetry {
    /// [`Command::spawn`], tried again while the program is busy.
    fn spawn_retrying(&mut self) -> io::Result<Child>;
    /// [`Self::spawn_retrying`], checking `cancelled` before every attempt (including retries)
    /// and returning `Ok(None)` if cancelled before the program starts.
    fn spawn_retrying_unless(&mut self, cancelled: impl Fn() -> bool) -> io::Result<Option<Child>>;
    /// [`Command::output`], tried again while the program is busy.
    fn output_retrying(&mut self) -> io::Result<Output>;
    /// [`Command::status`], tried again while the program is busy.
    fn status_retrying(&mut self) -> io::Result<ExitStatus>;
}

impl SpawnRetry for Command {
    fn spawn_retrying(&mut self) -> io::Result<Child> {
        retry_with(|| self.spawn(), std::thread::sleep)
    }

    fn spawn_retrying_unless(&mut self, cancelled: impl Fn() -> bool) -> io::Result<Option<Child>> {
        retry_with_unless(|| self.spawn(), std::thread::sleep, cancelled)
    }

    fn output_retrying(&mut self) -> io::Result<Output> {
        retry_with(|| self.output(), std::thread::sleep)
    }

    fn status_retrying(&mut self) -> io::Result<ExitStatus> {
        retry_with(|| self.status(), std::thread::sleep)
    }
}

/// Runs `attempt` until it returns anything but "executable file busy", sleeping through
/// [`BACKOFF`] in between; once that runs out, returns the last "busy" error.
fn retry_with<T>(
    mut attempt: impl FnMut() -> io::Result<T>,
    mut sleep: impl FnMut(Duration),
) -> io::Result<T> {
    let mut waits = BACKOFF.into_iter();
    loop {
        match attempt() {
            Err(e) if e.kind() == io::ErrorKind::ExecutableFileBusy => match waits.next() {
                Some(wait) => sleep(wait),
                None => return Err(e),
            },
            done => return done,
        }
    }
}

/// Like [`retry_with`], checking `cancelled()` before every attempt (initial and retries) and
/// returning `Ok(None)` if cancelled before starting.
fn retry_with_unless<T>(
    mut attempt: impl FnMut() -> io::Result<T>,
    mut sleep: impl FnMut(Duration),
    cancelled: impl Fn() -> bool,
) -> io::Result<Option<T>> {
    let mut waits = BACKOFF.into_iter();
    loop {
        if cancelled() {
            return Ok(None);
        }
        match attempt() {
            Err(e) if e.kind() == io::ErrorKind::ExecutableFileBusy => match waits.next() {
                Some(wait) => sleep(wait),
                None => return Err(e),
            },
            Ok(v) => return Ok(Some(v)),
            Err(e) => return Err(e),
        }
    }
}

/// Writes an executable script for a test so that nothing can be left holding it open for
/// writing, then marks it executable (`0o755` on Unix).
///
/// On Unix a short-lived `/bin/sh` writes the file, so this process never opens it, and the
/// writer has exited before this returns. No child forked here can inherit a write descriptor,
/// so neither Tamma nor a program it starts (such as Git running a hook) is refused with
/// `ETXTBSY`. A test that checks a script did *not* run can then rely on a refused `exec` never
/// standing in for "did not run".
#[cfg(any(test, feature = "test-fixtures"))]
pub fn write_executable(path: &std::path::Path, contents: impl AsRef<[u8]>) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt as _;
        use std::process::Stdio;
        let mut writer = crate::process::Cmd::new("/bin/sh")
            .args(["-c", "cat > \"$1\"", "sh"])
            .arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut stdin = writer.stdin.take().expect("the writer's input is piped");
        let written = stdin.write_all(contents.as_ref());
        drop(stdin);
        let out = writer.wait_with_output()?;
        if !out.status.success() {
            return Err(io::Error::other(format!(
                "could not write {}: {}",
                path.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        written?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
    }
    // Windows has no `fork`, so no other process can inherit the write handle.
    #[cfg(not(unix))]
    {
        std::fs::write(path, contents)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn busy() -> io::Error {
        io::Error::from(io::ErrorKind::ExecutableFileBusy)
    }

    #[test]
    fn a_busy_program_is_tried_again_until_it_starts() {
        let mut attempts = 0;
        let mut slept = Vec::new();
        let started = retry_with(
            || {
                attempts += 1;
                if attempts < 3 {
                    Err(busy())
                } else {
                    Ok("started")
                }
            },
            |wait| slept.push(wait),
        );
        assert_eq!(started.unwrap(), "started");
        assert_eq!(attempts, 3);
        assert_eq!(slept, BACKOFF[..2]);
    }

    #[test]
    fn any_other_failure_is_returned_at_once() {
        let mut attempts = 0;
        let mut slept = Vec::new();
        let failed = retry_with::<()>(
            || {
                attempts += 1;
                Err(io::Error::from(io::ErrorKind::NotFound))
            },
            |wait| slept.push(wait),
        );
        assert_eq!(failed.unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(attempts, 1);
        assert!(slept.is_empty());
    }

    #[test]
    fn a_program_that_stays_busy_fails_after_one_second_of_waiting() {
        let mut attempts = 0;
        let mut slept = Vec::new();
        let failed = retry_with::<()>(
            || {
                attempts += 1;
                Err(busy())
            },
            |wait| slept.push(wait),
        );
        assert_eq!(
            failed.unwrap_err().kind(),
            io::ErrorKind::ExecutableFileBusy
        );
        assert_eq!(attempts, BACKOFF.len() + 1);
        assert_eq!(slept, BACKOFF);
        assert_eq!(slept.iter().sum::<Duration>(), Duration::from_secs(1));
    }

    /// The kernel's real refusal: the script is held open for writing on the first attempt and
    /// closed during the first wait, so a later attempt runs it. A child another test forks
    /// meanwhile can hold its own copy of the write descriptor until its `exec`, so the attempt
    /// right after the close may still be refused; the retry waits that out too.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_script_held_open_for_writing_runs_once_it_is_closed() {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fresh");
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(b"#!/bin/sh\necho ran\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut writer = Some(file);
        let mut attempts = 0;
        let mut slept = Vec::new();
        let out = retry_with(
            || {
                attempts += 1;
                Command::new(&path).output()
            },
            |wait| {
                slept.push(wait);
                drop(writer.take());
            },
        )
        .unwrap();
        // Refused at least once (it was held open), then run within the retry budget.
        assert!((2..=BACKOFF.len() + 1).contains(&attempts), "{attempts}");
        assert_eq!(slept, BACKOFF[..attempts - 1]);
        assert!(
            writer.is_none(),
            "the writer was closed during the first wait"
        );
        assert!(out.status.success(), "{out:?}");
        assert_eq!(out.stdout, b"ran\n");
    }

    #[test]
    fn spawning_capturing_output_and_waiting_start_the_program() {
        #[cfg(unix)]
        let command = || {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", "echo ran"]);
            c
        };
        #[cfg(windows)]
        let command = || {
            let mut c = Command::new("cmd");
            c.args(["/d", "/c", "echo ran"]);
            c
        };
        let out = command().output_retrying().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ran");
        let status = command()
            .stdout(std::process::Stdio::null())
            .spawn_retrying()
            .unwrap()
            .wait()
            .unwrap();
        assert!(status.success());
        let status = command()
            .stdout(std::process::Stdio::null())
            .status_retrying()
            .unwrap();
        assert!(status.success());
    }

    #[cfg(unix)]
    #[test]
    fn a_written_script_runs_at_once_and_runs_its_new_version_after_a_rewrite() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tool");
        for version in ["one", "two"] {
            write_executable(&path, format!("#!/bin/sh\necho {version}\n")).unwrap();
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755);
            // A plain spawn: a script this helper wrote must never be busy.
            let out = Command::new(&path).output().unwrap();
            assert_eq!(out.stdout, format!("{version}\n").as_bytes());
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_written_script_holds_what_was_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tool.cmd");
        write_executable(&path, "@echo one\r\n").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"@echo one\r\n");
    }

    #[test]
    fn writing_into_a_missing_folder_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing").join("tool");
        let err = write_executable(&path, "#!/bin/sh\n").unwrap_err();
        // On Unix, the writer's own failure, whatever the shell's wording.
        #[cfg(unix)]
        assert!(
            err.to_string()
                .starts_with(&format!("could not write {}: ", path.display())),
            "{err}"
        );
        #[cfg(windows)]
        assert_eq!(err.kind(), io::ErrorKind::NotFound, "{err}");
        assert!(!path.exists());
    }
}
