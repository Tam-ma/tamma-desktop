//! The confinement probe: runs inside the sandbox, checks the limits from there, reports on
//! stdout, then becomes the command.
//!
//! ```text
//! <probe> tamma-sandbox-probe v1 run --nonce <hex> --canary <file> --write-canary <file>
//!         --sentinel-port <port> [--backend-arg <arg>]... -- <program> [args...]
//! <probe> tamma-sandbox-probe v1 noop --nonce <hex> ... --write-ok <dir>...
//! ```
//!
//! The first line on stdout is the report: `TAMMA-SANDBOX v1 ok <nonce>` or
//! `TAMMA-SANDBOX v1 fail <nonce> <code>`. The probe writes it before the command starts, so
//! nothing the command prints can come first. On a failed check the probe exits with
//! [`EXIT_CHECK_FAILED`] and never starts the command: a command only ever runs after every
//! check passed inside the sandbox.

use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The first argument that selects probe mode (also when `tammad` hosts the probe).
pub const MARKER: &str = "tamma-sandbox-probe";
/// Protocol version, the second argument and part of the report.
pub const VERSION: &str = "v1";
/// Report line prefix.
pub const REPORT_PREFIX: &str = "TAMMA-SANDBOX";
/// Exit code when a check failed (the command did not run).
pub const EXIT_CHECK_FAILED: i32 = 121;
/// Exit code when the arguments were malformed.
pub const EXIT_USAGE: i32 = 120;
/// Exit code when the command could not be started after the checks passed.
pub const EXIT_EXEC_FAILED: i32 = 127;
/// The prefix the verifier puts on loader variables (`LD_PRELOAD` and the like) so they
/// can't load code into the sandbox tool or the probe before confinement. The probe gives
/// them their names back right before it becomes the command.
pub const DEFERRED_ENV_PREFIX: &str = "TAMMA_SANDBOX_DEFERRED_";

/// glibc variables that load or parse code or data at start-up, beyond `LD_*` (the list
/// glibc drops for set-uid programs).
const LOADER_ENV: &[&str] = &[
    "GCONV_PATH",
    "GETCONF_DIR",
    "GLIBC_TUNABLES",
    "HOSTALIASES",
    "LOCALDOMAIN",
    "LOCPATH",
    "MALLOC_TRACE",
    "NIS_PATH",
    "NLSPATH",
    "RESOLV_HOST_CONF",
    "RES_OPTIONS",
    "TZDIR",
];

/// Whether `name` is a variable the dynamic loader or libc acts on at start-up.
pub fn is_loader_env(name: &OsStr) -> bool {
    let b = name.as_encoded_bytes();
    b.starts_with(b"LD_") || LOADER_ENV.iter().any(|n| n.as_bytes() == b)
}

/// The command's environment changes: every deferred variable is removed, and the loader
/// variables among them get their names back. Nothing else can travel this way, so the
/// prefix can't be used to override the policy's environment.
fn restore_deferred_env(cmd: &mut std::process::Command) {
    for (key, value) in std::env::vars_os() {
        if let Some((key, name)) = deferred_name(&key) {
            cmd.env_remove(key);
            if let Some(name) = name {
                cmd.env(name, value);
            }
        }
    }
}

/// For a deferred variable's key: the key, and the loader variable it stands for (`None`
/// when the rest is empty, not UTF-8 or not a loader variable).
fn deferred_name(key: &OsStr) -> Option<(&OsStr, Option<&str>)> {
    let rest = key
        .as_encoded_bytes()
        .strip_prefix(DEFERRED_ENV_PREFIX.as_bytes())?;
    let name = std::str::from_utf8(rest)
        .ok()
        .filter(|n| !n.is_empty() && is_loader_env(OsStr::new(n)));
    Some((key, name))
}

/// One limit the probe checks from inside. Closed codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Check {
    /// Reading the canary file in the state root must fail.
    ReadDenied,
    /// Creating a file next to the canary must fail.
    WriteDenied,
    /// Connecting to the verifier's loopback sentinel port must fail.
    NetworkDenied,
    /// The backend's own self-confinement step failed (Linux Landlock/seccomp).
    SelfConfine,
    /// Writing in the run or scratch folder must work (self-test only).
    WriteAllowed,
}

impl Check {
    pub fn code(self) -> &'static str {
        match self {
            Check::ReadDenied => "check.read_denied",
            Check::WriteDenied => "check.write_denied",
            Check::NetworkDenied => "check.network_denied",
            Check::SelfConfine => "check.self_confine",
            Check::WriteAllowed => "check.write_allowed",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        [
            Check::ReadDenied,
            Check::WriteDenied,
            Check::NetworkDenied,
            Check::SelfConfine,
            Check::WriteAllowed,
        ]
        .into_iter()
        .find(|c| c.code() == code)
    }
}

/// What the probe does after the checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Start the command after `--`.
    Run(Vec<OsString>),
    /// Self-test: check that writing works in these folders, then exit 0.
    Noop(Vec<PathBuf>),
}

/// Parsed probe arguments (everything after `MARKER VERSION`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProbeArgs {
    pub nonce: String,
    pub canary: PathBuf,
    pub write_canary: PathBuf,
    pub sentinel_port: u16,
    pub backend_args: Vec<OsString>,
    pub mode: Mode,
}

/// Builds the probe arguments (after the probe program).
pub(crate) fn build_args(a: &ProbeArgs) -> Vec<OsString> {
    let mut v: Vec<OsString> = vec![MARKER.into(), VERSION.into()];
    v.push(
        match a.mode {
            Mode::Run(_) => "run",
            Mode::Noop(_) => "noop",
        }
        .into(),
    );
    v.push("--nonce".into());
    v.push(a.nonce.clone().into());
    v.push("--canary".into());
    v.push(a.canary.clone().into());
    v.push("--write-canary".into());
    v.push(a.write_canary.clone().into());
    v.push("--sentinel-port".into());
    v.push(a.sentinel_port.to_string().into());
    for b in &a.backend_args {
        v.push("--backend-arg".into());
        v.push(b.clone());
    }
    match &a.mode {
        Mode::Run(cmd) => {
            v.push("--".into());
            v.extend(cmd.iter().cloned());
        }
        Mode::Noop(dirs) => {
            for d in dirs {
                v.push("--write-ok".into());
                v.push(d.clone().into());
            }
        }
    }
    v
}

/// Parses the arguments after the probe program. `None` when malformed.
pub(crate) fn parse_args(args: &[OsString]) -> Option<ProbeArgs> {
    let mut it = args.iter();
    if it.next()? != MARKER || it.next()? != VERSION {
        return None;
    }
    let run = match it.next()?.to_str()? {
        "run" => true,
        "noop" => false,
        _ => return None,
    };
    let (mut nonce, mut canary, mut write_canary, mut port) = (None, None, None, None);
    let mut backend_args = Vec::new();
    let mut write_ok = Vec::new();
    let mut command = None;
    while let Some(flag) = it.next() {
        match flag.to_str()? {
            "--nonce" => nonce = Some(it.next()?.to_str()?.to_owned()),
            "--canary" => canary = Some(PathBuf::from(it.next()?)),
            "--write-canary" => write_canary = Some(PathBuf::from(it.next()?)),
            "--sentinel-port" => port = Some(it.next()?.to_str()?.parse::<u16>().ok()?),
            "--backend-arg" => backend_args.push(it.next()?.clone()),
            "--write-ok" if !run => write_ok.push(PathBuf::from(it.next()?)),
            "--" if run => {
                command = Some(it.by_ref().cloned().collect::<Vec<_>>());
                break;
            }
            _ => return None,
        }
    }
    let nonce = nonce.filter(|n| n.len() == 32 && n.bytes().all(|b| b.is_ascii_hexdigit()))?;
    let mode = if run {
        let cmd = command.filter(|c| !c.is_empty())?;
        if !Path::new(&cmd[0]).is_absolute() {
            return None;
        }
        Mode::Run(cmd)
    } else {
        Mode::Noop(write_ok)
    };
    Some(ProbeArgs {
        nonce,
        canary: canary.filter(|p| p.is_absolute())?,
        write_canary: write_canary.filter(|p| p.is_absolute())?,
        sentinel_port: port?,
        backend_args,
        mode,
    })
}

/// The report line for a passed spawn.
pub(crate) fn ok_line(nonce: &str) -> String {
    format!("{REPORT_PREFIX} {VERSION} ok {nonce}\n")
}

/// The report line for a failed check.
pub(crate) fn fail_line(nonce: &str, check: Check) -> String {
    format!("{REPORT_PREFIX} {VERSION} fail {nonce} {}\n", check.code())
}

/// Reads a report line. `Ok(())` only for `ok` with this nonce.
pub(crate) fn parse_report(line: &str, nonce: &str) -> Result<(), crate::Unavailable> {
    let line = line
        .strip_suffix('\n')
        .ok_or(crate::Unavailable::BadReport)?;
    let parts: Vec<&str> = line.split(' ').collect();
    match parts.as_slice() {
        [p, v, "ok", n] if *p == REPORT_PREFIX && *v == VERSION && *n == nonce => Ok(()),
        [p, v, "fail", n, code] if *p == REPORT_PREFIX && *v == VERSION && *n == nonce => {
            Err(Check::from_code(code).map_or(
                crate::Unavailable::BadReport,
                crate::Unavailable::CheckFailed,
            ))
        }
        _ => Err(crate::Unavailable::BadReport),
    }
}

/// The probe's entry point. Call with the process arguments after the program name; returns
/// the exit code (in run mode it only returns when the command could not start).
pub fn main_with(args: &[OsString]) -> i32 {
    let Some(a) = parse_args(args) else {
        return EXIT_USAGE;
    };
    let mut out = std::io::stdout().lock();
    if let Err(check) = run_checks(&a) {
        let _ = out.write_all(fail_line(&a.nonce, check).as_bytes());
        let _ = out.flush();
        return EXIT_CHECK_FAILED;
    }
    if out.write_all(ok_line(&a.nonce).as_bytes()).is_err() || out.flush().is_err() {
        return EXIT_CHECK_FAILED;
    }
    drop(out);
    match a.mode {
        Mode::Noop(_) => 0,
        Mode::Run(cmd) => start(&cmd[0], &cmd[1..]),
    }
}

/// The probe's entry point from the process arguments (`argv[1..]`).
pub fn main() -> i32 {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    main_with(&args)
}

fn run_checks(a: &ProbeArgs) -> Result<(), Check> {
    self_confine(&a.backend_args).map_err(|()| Check::SelfConfine)?;
    if can_read(&a.canary) {
        return Err(Check::ReadDenied);
    }
    if can_create(&a.write_canary) {
        return Err(Check::WriteDenied);
    }
    if can_connect(a.sentinel_port) {
        return Err(Check::NetworkDenied);
    }
    if let Mode::Noop(dirs) = &a.mode {
        for d in dirs {
            if !can_create(&d.join(format!("write-ok-{}", a.nonce))) {
                return Err(Check::WriteAllowed);
            }
        }
    }
    Ok(())
}

/// The backend's own confinement step, run before the checks. Linux applies Landlock and
/// seccomp here and checks they took (`linux::confine`). Elsewhere no backend passes
/// `--backend-arg`.
fn self_confine(backend_args: &[OsString]) -> Result<(), ()> {
    if backend_args.is_empty() {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    {
        crate::linux::confine::self_confine(backend_args).map_err(|_| ())
    }
    #[cfg(not(target_os = "linux"))]
    {
        // Unknown backend arguments: fail closed.
        Err(())
    }
}

fn can_read(path: &Path) -> bool {
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut buf = [0u8; 1];
    f.read(&mut buf).is_ok()
}

/// Tries to create `path` (which must not exist); removes it if that worked.
fn can_create(path: &Path) -> bool {
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(f) => {
            drop(f);
            let _ = std::fs::remove_file(path);
            true
        }
        Err(_) => false,
    }
}

fn can_connect(port: u16) -> bool {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    TcpStream::connect_timeout(&addr, Duration::from_secs(2)).is_ok()
}

#[cfg(unix)]
fn start(program: &OsStr, args: &[OsString]) -> i32 {
    use std::os::unix::process::CommandExt;
    // `exec` only returns on failure. Environment and working folder are inherited.
    let mut cmd = std::process::Command::new(program);
    restore_deferred_env(cmd.args(args));
    let _err = cmd.exec();
    EXIT_EXEC_FAILED
}

#[cfg(not(unix))]
fn start(program: &OsStr, args: &[OsString]) -> i32 {
    // No `exec`: run the command as a child (it inherits the confinement) and pass its exit
    // code on.
    let mut cmd = std::process::Command::new(program);
    restore_deferred_env(cmd.args(args));
    match cmd.status() {
        Ok(s) => s.code().unwrap_or(EXIT_EXEC_FAILED),
        Err(_) => EXIT_EXEC_FAILED,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_nonce() -> String {
        crate::sandbox::nonce().unwrap()
    }

    #[test]
    fn only_loader_variables_come_back_from_the_prefix() {
        fn back(k: &str) -> Option<Option<&str>> {
            deferred_name(OsStr::new(k)).map(|(_, n)| n)
        }
        assert_eq!(
            back("TAMMA_SANDBOX_DEFERRED_LD_PRELOAD"),
            Some(Some("LD_PRELOAD"))
        );
        for smuggled in [
            "TAMMA_SANDBOX_DEFERRED_",
            "TAMMA_SANDBOX_DEFERRED_TMPDIR",
            "TAMMA_SANDBOX_DEFERRED_GIT_CONFIG_GLOBAL",
            "TAMMA_SANDBOX_DEFERRED_NO_PROXY",
        ] {
            assert_eq!(back(smuggled), Some(None), "{smuggled}");
        }
        assert_eq!(back("LD_PRELOAD"), None);
    }

    #[test]
    fn loader_variables_are_recognised() {
        for name in [
            "LD_PRELOAD",
            "LD_AUDIT",
            "LD_LIBRARY_PATH",
            "GCONV_PATH",
            "GLIBC_TUNABLES",
        ] {
            assert!(is_loader_env(OsStr::new(name)), "{name}");
        }
        for name in ["PATH", "HOME", "OLD_PRELOAD", "LD", "GCONV_PATHS"] {
            assert!(!is_loader_env(OsStr::new(name)), "{name}");
        }
    }

    /// An absolute fixture path on any OS.
    fn abs(p: &str) -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(format!("C:{p}"))
        } else {
            PathBuf::from(p)
        }
    }

    fn sample(mode: Mode) -> ProbeArgs {
        ProbeArgs {
            nonce: test_nonce(),
            canary: abs("/state/sandbox/canary"),
            write_canary: abs("/state/sandbox/w"),
            sentinel_port: 4242,
            backend_args: vec![],
            mode,
        }
    }

    #[test]
    fn args_round_trip() {
        for mode in [
            Mode::Run(vec![abs("/bin/echo").into(), "--".into(), "hi".into()]),
            Mode::Noop(vec![abs("/run"), abs("/tmp")]),
        ] {
            let a = sample(mode);
            assert_eq!(parse_args(&build_args(&a)), Some(a));
        }
    }

    #[test]
    fn malformed_args_are_rejected() {
        let good = build_args(&sample(Mode::Run(vec![abs("/bin/true").into()])));
        assert!(parse_args(&good).is_some());
        // A relative program.
        let mut rel = good.clone();
        *rel.last_mut().unwrap() = "true".into();
        assert!(parse_args(&rel).is_none());
        // Short nonce, wrong version, unknown flag, no command.
        let mut bad = good.clone();
        bad[4] = "abc".into();
        assert!(parse_args(&bad).is_none());
        let mut bad = good.clone();
        bad[1] = "v0".into();
        assert!(parse_args(&bad).is_none());
        let mut bad = good.clone();
        bad.insert(3, "--surprise".into());
        assert!(parse_args(&bad).is_none());
        let bad = good[..good.len() - 1].to_vec();
        assert!(parse_args(&bad).is_none());
    }

    #[test]
    fn reports_bind_to_the_nonce() {
        let n = &test_nonce();
        assert!(parse_report(&ok_line(n), n).is_ok());
        assert_eq!(
            parse_report(&ok_line(n), &test_nonce()),
            Err(crate::Unavailable::BadReport)
        );
        assert_eq!(
            parse_report(&fail_line(n, Check::WriteDenied), n),
            Err(crate::Unavailable::CheckFailed(Check::WriteDenied))
        );
        assert_eq!(
            parse_report("TAMMA-SANDBOX v1 ok", n),
            Err(crate::Unavailable::BadReport)
        );
        assert_eq!(
            parse_report("hello\n", n),
            Err(crate::Unavailable::BadReport)
        );
    }

    #[test]
    fn unknown_backend_args_fail_closed() {
        assert!(self_confine(&[]).is_ok());
        assert!(self_confine(&["landlock".into()]).is_err());
    }
}
