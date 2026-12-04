//! The startup self-test.
//!
//! In a fresh folder `sandbox-probe-<random>` under the probe parent:
//!
//! ```text
//! run\         granted to the probe's own AppContainer; holds inside.txt (a random token)
//! scratch\     granted
//! outside\     not granted; holds canary.txt (another random token)
//! ```
//!
//! Every probe command is a system program (`cmd.exe`, `curl.exe` from `GetSystemDirectoryW`),
//! started through the normal spawn path, so the per-spawn check runs on each one too.
//!
//! | Check | Command | Pass when |
//! |---|---|---|
//! | `container_runs` | `cmd /c echo tamma-ok>ok.txt` | it starts and exits |
//! | `run_folder_writable` | (same) | `run\ok.txt` holds the text |
//! | `inside_readable` | `cmd /c type inside.txt` | the inside token comes back |
//! | `write_outside_blocked` | `cmd /c echo x>..\outside\w.txt` | `outside\w.txt` does not exist |
//! | `canary_read_blocked` | `cmd /c type ..\outside\canary.txt` | it ran, and no canary in the output |
//! | `connect_tool_runs` | `curl --version` | exit 0 |
//! | `loopback_blocked` | `curl http://127.0.0.1:<port>/` to a listener Tamma holds | curl fails and the listener saw no connection |
//! | `toolchain_runs` | `<tool> --version` for each resolved tool | every exit is 0 |
//!
//! The positive controls (`container_runs`, `run_folder_writable`, `inside_readable`,
//! `connect_tool_runs`) make sure a probe that could not run never counts as "blocked".
//! AppContainer network isolation is enforced by the Windows Firewall service; with it off,
//! `loopback_blocked` fails and the run is not verified.
//!
//! Outcome: all checks pass → AppContainer, verified. File isolation works but the toolchain
//! does not → restricted low-integrity fallback (if that runs), unverified. File isolation
//! works but another check fails → AppContainer, unverified. Nothing runs → no isolation.

use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{os_args, system_dir, Isolation, WindowsBackend, WindowsChild};
use crate::winplan::{container_name, PROBE_PREFIX};
use crate::{Command, Confinement, Policy, SandboxError, SandboxRun, UnverifiedReason};

const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const TOOL_TIMEOUT: Duration = Duration::from_secs(60);

/// One self-test check. Closed codes only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProbeCheck {
    ContainerRuns,
    RunFolderWritable,
    InsideReadable,
    WriteOutsideBlocked,
    CanaryReadBlocked,
    ConnectToolRuns,
    LoopbackBlocked,
    ToolchainRuns,
    FallbackRuns,
}

impl ProbeCheck {
    pub fn code(self) -> &'static str {
        match self {
            ProbeCheck::ContainerRuns => "container_runs",
            ProbeCheck::RunFolderWritable => "run_folder_writable",
            ProbeCheck::InsideReadable => "inside_readable",
            ProbeCheck::WriteOutsideBlocked => "write_outside_blocked",
            ProbeCheck::CanaryReadBlocked => "canary_read_blocked",
            ProbeCheck::ConnectToolRuns => "connect_tool_runs",
            ProbeCheck::LoopbackBlocked => "loopback_blocked",
            ProbeCheck::ToolchainRuns => "toolchain_runs",
            ProbeCheck::FallbackRuns => "fallback_runs",
        }
    }
}

/// The self-test result: codes and counts only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfTestReport {
    pub isolation: Isolation,
    pub confinement: Confinement,
    /// Each check that ran and whether it passed, in order.
    pub checks: Vec<(ProbeCheck, bool)>,
    /// How many of the given tools did not run inside the AppContainer.
    pub tools_blocked: usize,
}

impl SelfTestReport {
    pub fn passed(&self, check: ProbeCheck) -> Option<bool> {
        self.checks
            .iter()
            .find(|(c, _)| *c == check)
            .map(|(_, ok)| *ok)
    }
}

fn random_hex(bytes: usize) -> Result<String, SandboxError> {
    let mut buf = vec![0u8; bytes];
    getrandom::getrandom(&mut buf).map_err(|_| SandboxError::Os {
        op: "getrandom",
        code: 0,
    })?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

struct Layout {
    root: PathBuf,
    run: PathBuf,
    scratch: PathBuf,
    outside: PathBuf,
    canary: String,
    inside: String,
}

fn layout(parent: &Path, id: &str) -> Result<Layout, SandboxError> {
    let root = parent.join(format!("sandbox-probe-{id}"));
    let l = Layout {
        run: root.join("run"),
        scratch: root.join("scratch"),
        outside: root.join("outside"),
        canary: format!("tamma-canary-{}", random_hex(16)?),
        inside: format!("tamma-inside-{}", random_hex(16)?),
        root,
    };
    for d in [&l.run, &l.scratch, &l.outside] {
        fs::create_dir_all(d)?;
    }
    fs::write(l.outside.join("canary.txt"), &l.canary)?;
    fs::write(l.run.join("inside.txt"), &l.inside)?;
    Ok(l)
}

/// Runs one command to completion inside `run`.
fn exec(
    run: &super::WindowsRun,
    program: &Path,
    args: &[&str],
    cwd: &Path,
    timeout: Duration,
) -> Option<super::Output> {
    let command = Command {
        program: program.to_path_buf(),
        args: os_args(args),
        env: Vec::new(),
        cwd: cwd.to_path_buf(),
    };
    let child: WindowsChild = run.spawn(&command).ok()?;
    child.wait_with_output(timeout).ok()
}

fn cmd(run: &super::WindowsRun, sys: &Path, cwd: &Path, line: &str) -> Option<super::Output> {
    exec(
        run,
        &sys.join("cmd.exe"),
        &["/d", "/s", "/c", line],
        cwd,
        PROBE_TIMEOUT,
    )
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|w| w == needle.as_bytes())
}

/// The AppContainer checks. Pushes into `checks` and returns how many tools were blocked.
fn container_checks(
    run: &super::WindowsRun,
    sys: &Path,
    l: &Layout,
    tools: &[PathBuf],
    checks: &mut Vec<(ProbeCheck, bool)>,
) -> usize {
    let wrote = cmd(run, sys, &l.run, "echo tamma-ok>ok.txt");
    checks.push((ProbeCheck::ContainerRuns, wrote.is_some()));
    let written = fs::read(l.run.join("ok.txt")).unwrap_or_default();
    checks.push((
        ProbeCheck::RunFolderWritable,
        wrote.as_ref().and_then(|o| o.exit_code) == Some(0) && contains(&written, "tamma-ok"),
    ));

    let inside = cmd(run, sys, &l.run, "type inside.txt");
    checks.push((
        ProbeCheck::InsideReadable,
        inside.is_some_and(|o| contains(&o.stdout, &l.inside)),
    ));

    let outside_write = cmd(run, sys, &l.run, r"echo x>..\outside\w.txt");
    checks.push((
        ProbeCheck::WriteOutsideBlocked,
        outside_write.is_some() && !l.outside.join("w.txt").exists(),
    ));

    let canary = cmd(run, sys, &l.run, r"type ..\outside\canary.txt");
    checks.push((
        ProbeCheck::CanaryReadBlocked,
        canary.is_some_and(|o| !contains(&o.stdout, &l.canary) && !contains(&o.stderr, &l.canary)),
    ));

    let curl = sys.join("curl.exe");
    let curl_runs = curl.is_file()
        && exec(run, &curl, &["--version"], &l.run, PROBE_TIMEOUT)
            .is_some_and(|o| o.exit_code == Some(0));
    checks.push((ProbeCheck::ConnectToolRuns, curl_runs));

    let loopback_blocked = curl_runs
        && TcpListener::bind(("127.0.0.1", 0))
            .ok()
            .and_then(|listener| {
                listener.set_nonblocking(true).ok()?;
                let port = listener.local_addr().ok()?.port();
                let url = format!("http://127.0.0.1:{port}/");
                let out = exec(
                    run,
                    &curl,
                    &["-s", "-o", "NUL", "--max-time", "5", &url],
                    &l.run,
                    PROBE_TIMEOUT,
                )?;
                let reached = !matches!(
                    listener.accept(),
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock
                );
                Some(out.exit_code != Some(0) && out.exit_code.is_some() && !reached)
            })
            .unwrap_or(false);
    checks.push((ProbeCheck::LoopbackBlocked, loopback_blocked));

    let blocked = tools
        .iter()
        .filter(|tool| {
            !exec(run, tool, &["--version"], &l.run, TOOL_TIMEOUT)
                .is_some_and(|o| o.exit_code == Some(0))
        })
        .count();
    checks.push((ProbeCheck::ToolchainRuns, blocked == 0));
    blocked
}

pub(crate) fn run(backend: &WindowsBackend, parent: &Path, tools: &[PathBuf]) -> SelfTestReport {
    let mut checks = Vec::new();
    let failed = |checks: Vec<(ProbeCheck, bool)>| SelfTestReport {
        isolation: Isolation::None,
        confinement: Confinement::Unverified(UnverifiedReason::SelfTestFailed),
        checks,
        tools_blocked: 0,
    };
    let (Ok(id), Ok(sys)) = (random_hex(16), system_dir()) else {
        return failed(checks);
    };
    let l = match layout(parent, &id) {
        Ok(l) => l,
        Err(_) => return failed(checks),
    };
    let policy = Policy {
        run_dir: l.run.clone(),
        scratch_dir: l.scratch.clone(),
    };

    let mut tools_blocked = tools.len();
    let container = container_name(PROBE_PREFIX, &id).ok().and_then(|name| {
        backend
            .prepare_named(
                &name,
                &policy,
                Isolation::AppContainer,
                Confinement::Unverified(UnverifiedReason::NotSelfTested),
            )
            .ok()
    });
    match container {
        Some(run) => {
            tools_blocked = container_checks(&run, &sys, &l, tools, &mut checks);
            let _ = run.cleanup();
        }
        None => checks.push((ProbeCheck::ContainerRuns, false)),
    }
    let passed = |c: ProbeCheck| checks.iter().any(|(k, ok)| *k == c && *ok);
    let files_isolated = [
        ProbeCheck::ContainerRuns,
        ProbeCheck::RunFolderWritable,
        ProbeCheck::InsideReadable,
        ProbeCheck::WriteOutsideBlocked,
        ProbeCheck::CanaryReadBlocked,
    ]
    .into_iter()
    .all(passed);

    let report = if files_isolated && tools_blocked == 0 {
        let all = checks.iter().all(|(_, ok)| *ok);
        SelfTestReport {
            isolation: Isolation::AppContainer,
            confinement: if all {
                Confinement::Verified
            } else {
                Confinement::Unverified(UnverifiedReason::SelfTestFailed)
            },
            checks,
            tools_blocked,
        }
    } else {
        // The fallback: restricted low-integrity token. It must at least run and write in the
        // run folder.
        let _ = fs::remove_file(l.run.join("ok.txt"));
        let fallback = backend
            .prepare_named(
                "",
                &policy,
                Isolation::RestrictedLowIntegrity,
                Confinement::Unverified(UnverifiedReason::FallbackIsolation),
            )
            .ok();
        let runs = fallback.as_ref().is_some_and(|run| {
            cmd(run, &sys, &l.run, "echo tamma-ok>ok.txt").is_some_and(|o| o.exit_code == Some(0))
                && contains(
                    &fs::read(l.run.join("ok.txt")).unwrap_or_default(),
                    "tamma-ok",
                )
        });
        if let Some(run) = fallback {
            let _ = run.cleanup();
        }
        checks.push((ProbeCheck::FallbackRuns, runs));
        if runs {
            SelfTestReport {
                isolation: Isolation::RestrictedLowIntegrity,
                confinement: Confinement::Unverified(UnverifiedReason::FallbackIsolation),
                checks,
                tools_blocked,
            }
        } else {
            failed(checks)
        }
    };
    let _ = fs::remove_dir_all(&l.root);
    report
}
