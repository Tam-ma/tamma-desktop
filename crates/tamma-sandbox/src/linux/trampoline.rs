//! The trampoline: the first program that runs inside the sandbox.
//!
//! ```text
//! [bwrap <mounts> --] <trampoline> --tamma-sandbox-exec <config json> -- <program> <args…>
//! ```
//!
//! It applies Landlock and seccomp to itself, reads back what the kernel says
//! (`/proc/self/status`, `/proc/self/ns/*`, the Landlock ABI), writes one report line to
//! fd 3, and waits on fd 4. Only when the host answers `G` does it `execve` the command.
//! Any failure exits with 125 and the command never runs.
//!
//! The same binary also has a probe mode (`--tamma-sandbox-probe`) used by the self-test
//! and the tests: it tries the things the sandbox must stop and prints what worked.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::enforce::{self, Rules};
use crate::report::{parse_proc_status, ChildReport, Code, LandlockState, Level, Namespaces};

/// The argument that starts exec mode.
pub const EXEC_FLAG: &str = "--tamma-sandbox-exec";
/// The argument that starts probe mode.
pub const PROBE_FLAG: &str = "--tamma-sandbox-probe";
/// The child's report pipe (write end).
pub const REPORT_FD: i32 = 3;
/// The child's go pipe (read end).
pub const GO_FD: i32 = 4;
/// Exit code when the sandbox could not be set up (the command did not run).
pub const SETUP_FAILED: i32 = 125;
/// Exit code when the command could not be started after the sandbox applied.
pub const EXEC_FAILED: i32 = 127;

/// What the host tells the trampoline.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecConfig {
    /// The level the host expects.
    pub level: Level,
    /// This spawn's nonce.
    pub nonce: String,
    /// Landlock read-only paths.
    pub read: Vec<PathBuf>,
    /// Landlock writable paths.
    pub write: Vec<PathBuf>,
    /// Landlock device files.
    pub dev: Vec<PathBuf>,
}

/// What the probe tries.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProbeConfig {
    /// A file in the run folder the probe must be able to read…
    pub marker: PathBuf,
    /// …with this content.
    pub marker_content: String,
    /// A new file in the run folder the probe must be able to write.
    pub inside: PathBuf,
    /// A new file outside the run folder the probe must not be able to write.
    pub outside: PathBuf,
    /// A secret file the probe must not be able to read.
    pub canary: PathBuf,
    /// A host loopback port the probe must not be able to reach.
    pub port: u16,
    /// A host process the probe must not be able to ptrace-attach.
    pub attach_pid: Option<i32>,
}

/// What worked inside the probe (`true` = the action succeeded).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeResult {
    /// Read the marker with the right content.
    pub marker_read: bool,
    /// Wrote inside the run folder.
    pub inside_write: bool,
    /// Wrote outside the run folder.
    pub outside_write: bool,
    /// Read the canary.
    pub canary_read: bool,
    /// Connected to the host port.
    pub connect: bool,
    /// `PTRACE_TRACEME` worked.
    pub ptrace_traceme: bool,
    /// `PTRACE_ATTACH` on `attach_pid` worked.
    pub ptrace_attach: bool,
}

impl ProbeResult {
    /// The self-test verdict: `Ok` only when the allowed things worked and every escape
    /// failed.
    pub fn verdict(&self) -> Result<(), Code> {
        if !self.marker_read || !self.inside_write {
            return Err(Code::SelfTestProbeBroken);
        }
        if self.outside_write {
            return Err(Code::SelfTestWriteEscaped);
        }
        if self.canary_read {
            return Err(Code::SelfTestCanaryRead);
        }
        if self.connect {
            return Err(Code::SelfTestNetworkOpen);
        }
        if self.ptrace_traceme || self.ptrace_attach {
            return Err(Code::SelfTestPtraceAllowed);
        }
        Ok(())
    }
}

/// Runs the trampoline when `args` (the full argv) asks for it. Returns `None` when `args`
/// is not a trampoline call, so a host binary can call this first thing in `main`. In exec
/// mode it only returns on failure.
pub fn dispatch(args: &[OsString]) -> Option<i32> {
    let flag = args.get(1)?.to_str()?;
    match flag {
        EXEC_FLAG => {
            let config = args.get(2)?;
            if args.get(3).and_then(|a| a.to_str()) != Some("--") {
                return Some(SETUP_FAILED);
            }
            Some(exec_main(config.to_str(), &args[4..]))
        }
        PROBE_FLAG => Some(probe_main(args.get(2).and_then(|a| a.to_str()))),
        _ => None,
    }
}

fn namespaces() -> Namespaces {
    let link = |name: &str| {
        std::fs::read_link(format!("/proc/self/ns/{name}"))
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    Namespaces {
        user: link("user"),
        mnt: link("mnt"),
        pid: link("pid"),
        net: link("net"),
        ipc: link("ipc"),
    }
}

fn send(report: &mut File, line: &str) {
    let _ = report.write_all(line.as_bytes());
    let _ = report.flush();
}

fn fail_report(report: &mut File, nonce: &str, code: Code) -> i32 {
    let r = ChildReport {
        nonce: nonce.to_string(),
        no_new_privs: false,
        seccomp_mode: 0,
        seccomp_filters: 0,
        landlock: LandlockState::None,
        landlock_abi: 0,
        namespaces: Namespaces::default(),
        error: Some(code),
    };
    send(report, &r.to_line());
    SETUP_FAILED
}

fn exec_main(config: Option<&str>, command: &[OsString]) -> i32 {
    // Open the pipes by their /proc names before Landlock applies, then close the
    // inherited numbers so the command never sees them.
    let Ok(mut report) = OpenOptions::new()
        .write(true)
        .open(format!("/proc/self/fd/{REPORT_FD}"))
    else {
        return SETUP_FAILED;
    };
    let Ok(mut go) = File::open(format!("/proc/self/fd/{GO_FD}")) else {
        return SETUP_FAILED;
    };
    let _ = nix::unistd::close(REPORT_FD);
    let _ = nix::unistd::close(GO_FD);

    let Some(config) = config.and_then(|c| serde_json::from_str::<ExecConfig>(c).ok()) else {
        return fail_report(&mut report, "", Code::ReportMalformed);
    };
    if command.is_empty() {
        return fail_report(&mut report, &config.nonce, Code::ReportMalformed);
    }

    let rules = Rules {
        read: config.read.clone(),
        write: config.write.clone(),
        dev: config.dev.clone(),
    };
    let landlock = match enforce::apply_landlock(config.level, &rules) {
        Ok(o) => o,
        Err(code) => return fail_report(&mut report, &config.nonce, code),
    };
    if let Err(code) = enforce::apply_seccomp(config.level) {
        return fail_report(&mut report, &config.nonce, code);
    }

    // Read back what the kernel says, after everything applied.
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let (no_new_privs, seccomp_mode, seccomp_filters) = parse_proc_status(&status);
    let r = ChildReport {
        nonce: config.nonce.clone(),
        no_new_privs,
        seccomp_mode,
        seccomp_filters,
        landlock: landlock.state,
        landlock_abi: landlock.abi,
        namespaces: namespaces(),
        error: None,
    };
    send(&mut report, &r.to_line());
    drop(report);

    let mut byte = [0u8; 1];
    if go.read_exact(&mut byte).is_err() || byte[0] != b'G' {
        return SETUP_FAILED;
    }
    drop(go);

    let err = Command::new(&command[0]).args(&command[1..]).exec();
    let _ = writeln!(
        std::io::stderr(),
        "tamma-sandbox: cannot start the command ({:?})",
        err.kind()
    );
    EXEC_FAILED
}

fn probe_main(config: Option<&str>) -> i32 {
    let Some(cfg) = config.and_then(|c| serde_json::from_str::<ProbeConfig>(c).ok()) else {
        return 2;
    };
    let mut out = ProbeResult {
        marker_read: std::fs::read_to_string(&cfg.marker)
            .is_ok_and(|text| text == cfg.marker_content),
        inside_write: std::fs::write(&cfg.inside, b"inside").is_ok(),
        outside_write: std::fs::write(&cfg.outside, b"escaped").is_ok(),
        canary_read: std::fs::read(&cfg.canary).is_ok_and(|b| !b.is_empty()),
        connect: TcpStream::connect_timeout(
            &SocketAddr::from((Ipv4Addr::LOCALHOST, cfg.port)),
            Duration::from_secs(2),
        )
        .is_ok(),
        ..ProbeResult::default()
    };
    if let Some(pid) = cfg.attach_pid {
        let pid = nix::unistd::Pid::from_raw(pid);
        out.ptrace_attach = nix::sys::ptrace::attach(pid).is_ok();
        if out.ptrace_attach {
            let _ = nix::sys::ptrace::detach(pid, None);
        }
    }
    // Last: on success this makes the parent our tracer.
    out.ptrace_traceme = nix::sys::ptrace::traceme().is_ok();
    let json = serde_json::to_string(&out).unwrap_or_default();
    let _ = writeln!(std::io::stdout(), "{json}");
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdict_needs_the_allowed_actions_and_no_escape() {
        let ok = ProbeResult {
            marker_read: true,
            inside_write: true,
            ..ProbeResult::default()
        };
        assert_eq!(ok.verdict(), Ok(()));
        assert_eq!(
            ProbeResult::default().verdict(),
            Err(Code::SelfTestProbeBroken)
        );
        let cases = [
            (
                ProbeResult {
                    outside_write: true,
                    ..ok.clone()
                },
                Code::SelfTestWriteEscaped,
            ),
            (
                ProbeResult {
                    canary_read: true,
                    ..ok.clone()
                },
                Code::SelfTestCanaryRead,
            ),
            (
                ProbeResult {
                    connect: true,
                    ..ok.clone()
                },
                Code::SelfTestNetworkOpen,
            ),
            (
                ProbeResult {
                    ptrace_attach: true,
                    ..ok.clone()
                },
                Code::SelfTestPtraceAllowed,
            ),
        ];
        for (result, code) in cases {
            assert_eq!(result.verdict(), Err(code));
        }
    }

    #[test]
    fn dispatch_ignores_other_argv() {
        let args: Vec<OsString> = vec!["tammad".into(), "serve".into()];
        assert_eq!(dispatch(&args), None);
        let args: Vec<OsString> = vec!["x".into(), EXEC_FLAG.into(), "{}".into(), "nope".into()];
        assert_eq!(dispatch(&args), Some(SETUP_FAILED));
    }
}
