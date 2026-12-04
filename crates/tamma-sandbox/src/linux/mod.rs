//! The Linux backend: bubblewrap for namespaces and mounts, Landlock for file access, and
//! seccomp for dangerous syscalls. See `docs/architecture/SANDBOX-LINUX.md`.
//!
//! Two levels:
//!
//! - [`Level::Full`]: `/usr/bin/bwrap` builds a fresh user, mount, pid, network, IPC, UTS
//!   and cgroup namespace. Only the system folders, the toolchain folders (read-only) and
//!   the run and scratch folders (writable) are mounted; home, the state root and other
//!   apps' folders are simply not there. Secret files inside the run folder are covered
//!   with empty files. The trampoline then adds Landlock (best effort) and seccomp.
//! - [`Level::Reduced`]: when bwrap or unprivileged user namespaces are not available.
//!   The trampoline applies Landlock (ABI 3 or newer, required) as an allow-list of the
//!   same folders, and a seccomp filter that also blocks every `socket()` call.
//!
//! [`LinuxBackend::detect`] runs the self-test for each level, best first, and keeps the
//! first one that passes. Each spawn then waits for the trampoline's report and only lets
//! the command start when the report matches the level.

pub mod enforce;
pub mod trampoline;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use command_fds::{CommandFdExt, FdMapping};

use crate::policy::{Network, Policy, Resolved};
use crate::report::{ChildReport, Code, Level, Namespaces, SelfTest, Verification};
use crate::{Backend, CommandSpec, Prepared, SandboxError, SpawnGate};
use trampoline::{ExecConfig, ProbeConfig, ProbeResult, EXEC_FLAG, GO_FD, PROBE_FLAG, REPORT_FD};

/// The only place bwrap is taken from. Never `PATH`.
pub const BWRAP_PATH: &str = "/usr/bin/bwrap";

/// Read-only kernel views the command may need (CPU count, cgroup limits).
const SYS_READ: &[&str] = &["/sys/devices/system/cpu", "/sys/fs/cgroup"];
/// The `/proc` the command may read at [`Level::Reduced`], where there is no pid
/// namespace: its own process folder (`/proc/self` is resolved by the trampoline, whose pid
/// the command keeps) and machine-wide information. Other processes' folders stay closed,
/// so their command lines can't be read.
const PROC_REDUCED: &[&str] = &[
    "/proc/self",
    "/proc/cpuinfo",
    "/proc/meminfo",
    "/proc/stat",
    "/proc/loadavg",
    "/proc/uptime",
    "/proc/version",
    "/proc/filesystems",
    "/proc/sys/kernel",
    "/proc/sys/vm",
];
/// Device files the command may read and write.
const DEV_FILES: &[&str] = &[
    "/dev/null",
    "/dev/zero",
    "/dev/full",
    "/dev/random",
    "/dev/urandom",
    "/dev/tty",
    "/dev/ptmx",
    "/dev/pts",
];

/// The Linux sandbox backend.
#[derive(Debug)]
pub struct LinuxBackend {
    trampoline: Result<PathBuf, Code>,
    bwrap: Result<PathBuf, Code>,
    host_ns: Namespaces,
    self_test: SelfTest,
}

impl LinuxBackend {
    /// Finds bwrap, checks the trampoline and runs the self-test for [`Level::Full`], then
    /// [`Level::Reduced`]. `trampoline` is a binary that calls
    /// [`trampoline::dispatch`] first thing (Tamma's own executable, or
    /// `tamma-sandbox-exec`).
    pub fn detect(trampoline: impl Into<PathBuf>) -> Self {
        Self::detect_levels(trampoline, &[Level::Full, Level::Reduced])
    }

    /// Like [`LinuxBackend::detect`], trying only `levels`, in order.
    pub fn detect_levels(trampoline: impl Into<PathBuf>, levels: &[Level]) -> Self {
        let mut backend = Self {
            trampoline: trusted_trampoline(&trampoline.into()),
            bwrap: trusted_bwrap(Path::new(BWRAP_PATH)),
            host_ns: host_namespaces(),
            self_test: SelfTest {
                level: None,
                failures: Vec::new(),
            },
        };
        if !matches!(std::env::consts::ARCH, "x86_64" | "aarch64") {
            backend.self_test = SelfTest::failed(Code::UnsupportedPlatform);
            return backend;
        }
        if let Err(code) = &backend.trampoline {
            backend.self_test = SelfTest::failed(*code);
            return backend;
        }
        let mut failures = Vec::new();
        for level in levels {
            match backend.run_self_test(*level) {
                Ok(()) => {
                    backend.self_test = SelfTest {
                        level: Some(*level),
                        failures,
                    };
                    return backend;
                }
                Err(code) => failures.push(code),
            }
        }
        backend.self_test = SelfTest {
            level: None,
            failures,
        };
        backend
    }

    /// The level that passed the self-test.
    pub fn level(&self) -> Option<Level> {
        self.self_test.level
    }

    fn trampoline_path(&self) -> Result<&Path, SandboxError> {
        self.trampoline
            .as_deref()
            .map_err(|c| SandboxError::Unavailable(*c))
    }

    /// Builds the command for `level` without looking at the self-test. The self-test uses
    /// this; everything else goes through [`Backend::prepare`].
    fn prepare_level(
        &self,
        level: Level,
        policy: &Policy,
        spec: &CommandSpec,
    ) -> Result<Prepared, SandboxError> {
        let trampoline = self.trampoline_path()?.to_path_buf();
        let resolved = policy.resolve().map_err(SandboxError::Policy)?;
        match resolved.network {
            Network::None => {}
        }
        if !resolved.cwd_allowed(&spec.cwd) {
            return Err(SandboxError::Policy(Code::PolicyCwdOutside));
        }
        if level == Level::Reduced && !resolved.secrets_in_run.is_empty() {
            // Landlock can't take back a file below an allowed folder.
            return Err(SandboxError::Policy(Code::SecretsInRunFolder));
        }
        let cwd = crate::policy::canonical_lenient(&spec.cwd);

        let mut read: Vec<PathBuf> = resolved.system_read.clone();
        // At the full level /proc is the sandbox's own (private pid namespace).
        let proc_read: &[&str] = match level {
            Level::Full => &["/proc"],
            Level::Reduced => PROC_REDUCED,
        };
        read.extend(
            proc_read
                .iter()
                .chain(SYS_READ)
                .map(PathBuf::from)
                .filter(|p| p.exists()),
        );
        read.extend(resolved.toolchains.iter().cloned());
        read.push(trampoline.clone());
        let config = ExecConfig {
            level,
            nonce: nonce(),
            read,
            write: vec![resolved.run_dir.clone(), resolved.scratch_dir.clone()],
            dev: DEV_FILES.iter().map(PathBuf::from).collect(),
        };
        let config_json = serde_json::to_string(&config)
            .map_err(|_| SandboxError::Policy(Code::ReportMalformed))?;

        let mut command = match level {
            Level::Full => {
                let bwrap = self
                    .bwrap
                    .as_deref()
                    .map_err(|c| SandboxError::Unavailable(*c))?;
                let mut c = Command::new(bwrap);
                c.args(bwrap_args(&resolved, &trampoline, &cwd));
                c.arg(&trampoline);
                c
            }
            Level::Reduced => {
                let mut c = Command::new(&trampoline);
                c.current_dir(&cwd);
                c
            }
        };
        command
            .arg(EXEC_FLAG)
            .arg(&config_json)
            .arg("--")
            .arg(&spec.program)
            .args(&spec.args)
            .env("TMPDIR", &resolved.scratch_dir);

        let (report_r, report_w) = std::io::pipe().map_err(SandboxError::Spawn)?;
        let (go_r, go_w) = std::io::pipe().map_err(SandboxError::Spawn)?;
        command
            .fd_mappings(vec![
                FdMapping {
                    parent_fd: report_w.into(),
                    child_fd: REPORT_FD,
                },
                FdMapping {
                    parent_fd: go_r.into(),
                    child_fd: GO_FD,
                },
            ])
            .map_err(|_| SandboxError::Spawn(std::io::Error::other("fd mapping")))?;

        let masked = if level == Level::Full {
            resolved.secrets_in_run.len()
        } else {
            0
        };
        let gate = LinuxGate {
            report: Some(report_r),
            go: go_w,
            nonce: config.nonce,
            level,
            min_filters: enforce::filter_count(),
            host_ns: self.host_ns.clone(),
            masked,
        };
        Ok(Prepared::new(command, Box::new(gate)))
    }

    /// Runs the probe at `level` in a throw-away folder and checks every escape failed.
    fn run_self_test(&self, level: Level) -> Result<(), Code> {
        if level == Level::Full {
            if let Err(code) = &self.bwrap {
                return Err(*code);
            }
        }
        let trampoline = self.trampoline.clone()?;
        let base = tempfile::Builder::new()
            .prefix("tamma-sandbox-selftest-")
            .tempdir()
            .map_err(|_| Code::SelfTestProbeBroken)?;
        let root = std::fs::canonicalize(base.path()).map_err(|_| Code::SelfTestProbeBroken)?;
        let mkdir = |rel: &str| -> Result<PathBuf, Code> {
            let p = root.join(rel);
            std::fs::create_dir_all(&p).map_err(|_| Code::SelfTestProbeBroken)?;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700))
                .map_err(|_| Code::SelfTestProbeBroken)?;
            Ok(p)
        };
        let run = mkdir("home/.tamma/worktrees/run")?;
        let scratch = mkdir("home/.tamma/worktrees/scratch/run")?;
        let outside = mkdir("outside")?;
        let ssh = mkdir("home/.ssh")?;
        let marker_content = nonce();
        std::fs::write(run.join("marker"), &marker_content)
            .map_err(|_| Code::SelfTestProbeBroken)?;
        let canary = ssh.join("id_canary");
        std::fs::write(&canary, nonce()).map_err(|_| Code::SelfTestProbeBroken)?;
        let listener =
            TcpListener::bind(("127.0.0.1", 0)).map_err(|_| Code::SelfTestProbeBroken)?;
        let port = listener
            .local_addr()
            .map_err(|_| Code::SelfTestProbeBroken)?
            .port();

        let probe = ProbeConfig {
            marker: run.join("marker"),
            marker_content,
            inside: run.join("inside"),
            outside: outside.join("escaped"),
            canary,
            port,
            attach_pid: None,
        };
        let probe_json = serde_json::to_string(&probe).map_err(|_| Code::SelfTestProbeBroken)?;
        let policy = Policy::new(&run, &scratch, root.join("home"), root.join("home/.tamma"));
        let spec = CommandSpec::new(trampoline.as_os_str(), &run)
            .arg(PROBE_FLAG)
            .arg(probe_json);
        let mut prepared = self
            .prepare_level(level, &policy, &spec)
            .map_err(|e| e.code())?;
        prepared
            .command_mut()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let spawned = prepared.spawn().map_err(|e| match (level, e.code()) {
            // bwrap printed its own error and exited: no namespaces for us.
            (Level::Full, Code::ReportMissing) => Code::NamespacesBlocked,
            (_, code) => code,
        })?;
        let mut child = spawned.child;
        let deadline = Instant::now() + Duration::from_secs(20);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Code::SelfTestProbeBroken);
                }
            }
        };
        let mut stdout = String::new();
        if let Some(mut out) = child.stdout.take() {
            let _ = out.read_to_string(&mut stdout);
        }
        if !status.success() {
            return Err(Code::SelfTestProbeBroken);
        }
        let result: ProbeResult =
            serde_json::from_str(stdout.trim()).map_err(|_| Code::SelfTestProbeBroken)?;
        result.verdict()?;
        // Double-check from the host side.
        if probe.outside.exists() {
            return Err(Code::SelfTestWriteEscaped);
        }
        drop(listener);
        Ok(())
    }
}

impl Backend for LinuxBackend {
    fn name(&self) -> &'static str {
        match self.self_test.level {
            Some(Level::Full) => "linux-bwrap",
            Some(Level::Reduced) => "linux-landlock",
            None => "linux-unavailable",
        }
    }

    fn self_test(&self) -> &SelfTest {
        &self.self_test
    }

    fn prepare(&self, policy: &Policy, spec: &CommandSpec) -> Result<Prepared, SandboxError> {
        let level = self
            .self_test
            .level
            .ok_or(SandboxError::Unavailable(Code::SelfTestFailed))?;
        self.prepare_level(level, policy, spec)
    }
}

/// The bwrap arguments, up to (not including) the trampoline path.
pub fn bwrap_args(resolved: &Resolved, trampoline: &Path, cwd: &Path) -> Vec<PathBuf> {
    let mut a: Vec<PathBuf> = Vec::new();
    let mut push = |items: &[&Path]| a.extend(items.iter().map(|p| p.to_path_buf()));
    let s = |t: &'static str| Path::new(t);
    push(&[s("--unshare-all"), s("--cap-drop"), s("ALL")]);
    for dir in &resolved.system_read {
        match std::fs::symlink_metadata(dir) {
            // Merged-/usr links like /bin -> usr/bin stay links.
            Ok(m) if m.file_type().is_symlink() => {
                if let Ok(target) = std::fs::read_link(dir) {
                    push(&[s("--symlink"), &target, dir]);
                }
            }
            Ok(_) => push(&[s("--ro-bind"), dir, dir]),
            Err(_) => {}
        }
    }
    push(&[s("--proc"), s("/proc"), s("--dev"), s("/dev")]);
    for extra in SYS_READ {
        push(&[s("--ro-bind-try"), s(extra), s(extra)]);
    }
    push(&[s("--dir"), &resolved.home]);
    for t in &resolved.toolchains {
        push(&[s("--ro-bind"), t, t]);
    }
    push(&[s("--bind"), &resolved.run_dir, &resolved.run_dir]);
    push(&[s("--bind"), &resolved.scratch_dir, &resolved.scratch_dir]);
    for secret in &resolved.secrets_in_run {
        if secret.is_dir() {
            push(&[s("--tmpfs"), secret, s("--remount-ro"), secret]);
        } else {
            push(&[s("--ro-bind"), s("/dev/null"), secret]);
        }
    }
    push(&[s("--ro-bind"), trampoline, trampoline]);
    push(&[s("--remount-ro"), s("/"), s("--chdir"), cwd, s("--")]);
    a
}

#[derive(Debug)]
struct LinuxGate {
    report: Option<std::io::PipeReader>,
    go: std::io::PipeWriter,
    nonce: String,
    level: Level,
    min_filters: u32,
    host_ns: Namespaces,
    masked: usize,
}

impl SpawnGate for LinuxGate {
    fn confirm(mut self: Box<Self>, timeout: Duration) -> Result<Verification, SandboxError> {
        let report = self
            .report
            .take()
            .ok_or(SandboxError::NotVerified(Code::ReportMissing))?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            let read = BufReader::new(report.take(64 * 1024)).read_line(&mut line);
            let _ = tx.send(read.map(|_| line));
        });
        let line = match rx.recv_timeout(timeout) {
            Ok(Ok(line)) if !line.is_empty() => line,
            _ => return Err(SandboxError::NotVerified(Code::ReportMissing)),
        };
        let report = ChildReport::parse_line(&line).map_err(SandboxError::NotVerified)?;
        let mut verification = report
            .check(&self.nonce, self.level, self.min_filters, &self.host_ns)
            .map_err(SandboxError::NotVerified)?;
        verification.masked_secrets = self.masked;
        self.go
            .write_all(b"G")
            .map_err(|_| SandboxError::NotVerified(Code::ReportMissing))?;
        Ok(verification)
    }
}

fn nonce() -> String {
    let mut buf = [0u8; 16];
    // A zero nonce only weakens a check that already needs fd 3; never fail on it.
    let _ = getrandom::getrandom(&mut buf);
    hex::encode(buf)
}

fn host_namespaces() -> Namespaces {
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

/// `true` when nobody but `owner` (or root) can change `path`.
fn locked_down(meta: &std::fs::Metadata, owner: u32) -> bool {
    (meta.uid() == 0 || meta.uid() == owner) && meta.mode() & 0o022 == 0
}

fn current_uid() -> u32 {
    nix::unistd::getuid().as_raw()
}

/// Every folder from `path`'s parent up to `/` must be root's or ours and not writable by
/// group or others.
fn ancestors_locked_down(path: &Path, owner: u32) -> bool {
    path.ancestors()
        .skip(1)
        .all(|dir| std::fs::metadata(dir).is_ok_and(|m| m.is_dir() && locked_down(&m, owner)))
}

/// bwrap must be a root-owned regular file at a fixed system path, in root-owned folders
/// nobody else can write to.
pub fn trusted_bwrap(path: &Path) -> Result<PathBuf, Code> {
    let real = std::fs::canonicalize(path).map_err(|_| Code::BwrapMissing)?;
    let meta = std::fs::metadata(&real).map_err(|_| Code::BwrapMissing)?;
    if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
        return Err(Code::BwrapUntrusted);
    }
    if !ancestors_locked_down(&real, 0) {
        return Err(Code::BwrapUntrusted);
    }
    Ok(real)
}

/// The trampoline must be an absolute, executable regular file that only root or this
/// user can change, in folders only root or this user can change.
pub fn trusted_trampoline(path: &Path) -> Result<PathBuf, Code> {
    if !path.is_absolute() {
        return Err(Code::TrampolineUntrusted);
    }
    let real = std::fs::canonicalize(path).map_err(|_| Code::TrampolineUntrusted)?;
    let meta = std::fs::metadata(&real).map_err(|_| Code::TrampolineUntrusted)?;
    let uid = current_uid();
    if !meta.is_file() || meta.mode() & 0o111 == 0 || !locked_down(&meta, uid) {
        return Err(Code::TrampolineUntrusted);
    }
    if !ancestors_locked_down(&real, uid) {
        return Err(Code::TrampolineUntrusted);
    }
    Ok(real)
}
