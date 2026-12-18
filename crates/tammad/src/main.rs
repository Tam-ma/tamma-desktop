//! `tammad` binary.
//!
//! ```text
//! tammad [run] [--home DIR] [--log-stderr] [--consent-executable PATH]
//!             [--desktop-child] [--user-session-stdin]
//!                                            start (or attach to) the daemon
//! tammad status [--home DIR]                 print daemon.status as JSON
//! tammad stop [--home DIR]                   request a graceful shutdown
//! ```
//!
//! `--consent-executable` (or `$TAMMA_CONSENT_EXECUTABLE`) names the Desktop app binary whose
//! peers may grant human consent for native methods; without it consent-gated calls are refused.
//!
//! `--desktop-child` marks a daemon Tamma Desktop launched: it drains and exits once the app
//! that launched it is gone (see `tammad::parent_watch`), and a stop that stalls ends the process
//! after `parent_watch::EXIT_DEADLINE`. `--user-session-stdin` reads Desktop's per-launch
//! user-session secret from stdin.
//!
//! `--home` overrides `$TAMMA_HOME` (default `~/.tamma`). When another instance already owns the
//! state root, `run` verifies it is attachable, prints its metadata and exits successfully.
#![cfg_attr(test, allow(clippy::disallowed_types))]
#![deny(unsafe_code)]

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use serde_json::json;
use tamma_core::StateRoot;
use tammad::{lock, logging, Client, DaemonConfig, StartError, CONSENT_EXECUTABLE_ENV};

const EXIT_USAGE: u8 = 64;
const EXIT_UNAVAILABLE: u8 = 69;
const EXIT_SOFTWARE: u8 = 70;

/// After the daemon stopped, how long work still running on the async runtime (a provider turn
/// blocked on its tool, say) may keep the process up. The state root is already released.
const EXIT_GRACE: Duration = Duration::from_secs(2);

#[derive(Debug, PartialEq)]
struct Args {
    command: String,
    home: Option<PathBuf>,
    log_stderr: bool,
    consent_executable: Option<PathBuf>,
    experimental: Vec<String>,
    version: bool,
    desktop_child: bool,
    user_session_stdin: bool,
}

fn parse_args() -> Result<Args, String> {
    parse_args_from(
        std::env::args_os().skip(1),
        std::env::var_os(CONSENT_EXECUTABLE_ENV),
    )
}

/// Parses argv (without the program name). `consent_env` is `$TAMMA_CONSENT_EXECUTABLE`; the
/// `--consent-executable` flag wins over it.
fn parse_args_from(
    argv: impl IntoIterator<Item = OsString>,
    consent_env: Option<OsString>,
) -> Result<Args, String> {
    let mut args = Args {
        command: "run".into(),
        home: None,
        log_stderr: false,
        consent_executable: None,
        experimental: Vec::new(),
        version: false,
        desktop_child: false,
        user_session_stdin: false,
    };
    let mut flag_consent = None;
    let mut it = argv.into_iter();
    while let Some(raw) = it.next() {
        let arg = raw.to_string_lossy().into_owned();
        match arg.as_str() {
            "run" | "status" | "stop" => args.command = arg,
            "--home" => args.home = Some(it.next().ok_or("--home needs a directory")?.into()),
            "--consent-executable" => {
                flag_consent = Some(PathBuf::from(
                    it.next().ok_or("--consent-executable needs a path")?,
                ));
            }
            a if a.starts_with("--consent-executable=") => {
                flag_consent = Some(PathBuf::from(&a["--consent-executable=".len()..]));
            }
            "--experimental" => args.experimental.push(
                it.next()
                    .ok_or("--experimental needs a value")?
                    .to_string_lossy()
                    .into_owned(),
            ),
            a if a.starts_with("--experimental=") => args
                .experimental
                .push(a["--experimental=".len()..].to_owned()),
            "--desktop-child" => args.desktop_child = true,
            "--user-session-stdin" => args.user_session_stdin = true,
            "--log-stderr" => args.log_stderr = true,
            "-h" | "--help" => return Err(String::new()),
            "-V" | "--version" => args.version = true,
            other => return Err(format!("unknown argument `{other}`")),
        }
    }
    args.consent_executable = tammad::resolve_consent_executable(flag_consent, consent_env);
    Ok(args)
}

fn print_json(value: serde_json::Value) {
    println!("{value}");
}

/// `eprintln!` with secrets and personal details removed (an OS error names its path, which may
/// sit in a home folder).
macro_rules! eprintln_scrubbed {
    ($($arg:tt)*) => {
        eprintln!("{}", tammad::logging::scrub_text(&format!($($arg)*)))
    };
}

fn main() -> ExitCode {
    // First, before touching pipes, threads, logging, or state: host the internal OS sandbox
    // probe (`tammad tamma-sandbox-probe ...`) and shell launcher (`tammad tamma-sandbox-exec ...`).
    if let Some(code) = tammad::maybe_run_sandbox_subcommand() {
        std::process::exit(code);
    }
    // The very first thing, while this process is single-threaded: take the variable naming
    // Desktop's parent-death pipe, so no thread races its removal and no process this one starts
    // sees it. Its descriptor is adopted (or left alone) below, before any child is started.
    #[cfg(unix)]
    let desktop_pipe = tammad::parent_pipe::take_env();
    // First, before anything else starts: `agy` runs this program as its `BROWSER` while a
    // separate Antigravity account signs in (`TAMMA_AGY_SIGN_IN_LINK` set, the link as its one
    // argument). Then it only reports a sign-in link, or exits with a usage error and prints
    // nothing; it never starts, stops or reaches anything else.
    {
        use tamma_providers::drivers::antigravity_login::{helper_run, HelperRun, HELPER_ENV};
        let argv: Vec<OsString> = std::env::args_os().collect();
        match helper_run(&argv, std::env::var_os(HELPER_ENV).as_deref()) {
            HelperRun::NotHelper => {}
            HelperRun::Report(line) => {
                eprintln!("{line}");
                return ExitCode::SUCCESS;
            }
            HelperRun::Refuse => return ExitCode::from(EXIT_USAGE),
        }
    }
    // A panic message can name a path or an account: print it scrubbed.
    tammad::logging::install_panic_hook();
    // Lets that `BROWSER` name this program without a space (`C:\PROGRA~1\…`) on Windows.
    #[cfg(windows)]
    tamma_providers::drivers::antigravity_login::set_short_path_lookup(
        tammad::win_short_path::short_path,
    );
    // Read the local time zone while the process is still single-threaded: limit messages
    // print reset times in local time with no zone.
    tamma_providers::limits::capture_local_offset();
    let args = match parse_args() {
        Ok(a) => a,
        Err(msg) => {
            if !msg.is_empty() {
                eprintln_scrubbed!("error: {msg}");
            }
            eprintln_scrubbed!(
                "usage: tammad [run|status|stop] [--home DIR] [--log-stderr] [--consent-executable PATH]"
            );
            return ExitCode::from(EXIT_USAGE);
        }
    };
    if args.version {
        println!("tammad {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    let root = match StateRoot::resolve_from(
        args.home
            .clone()
            .or_else(|| std::env::var_os(tamma_core::paths::TAMMA_HOME_ENV).map(PathBuf::from)),
    ) {
        Ok(r) => r,
        Err(e) => {
            eprintln_scrubbed!("error: {e}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    let serves = !matches!(args.command.as_str(), "status" | "stop");
    // A Desktop service claims its parent-death pipe before any thread or child process starts
    // (finding tools below runs a login shell), making it close-on-exec. Any other run leaves the
    // descriptor alone.
    #[cfg(unix)]
    let parent_pipe = desktop_pipe
        .filter(|_| serves && args.desktop_child)
        .map(|value| tammad::parent_pipe::adopt(&value));
    // Before any thread starts (it sets this process's own TMPDIR): on macOS, an inherited
    // TMPDIR on a TCC-protected location (removable volume under `/Volumes/...`, `/Network/...`,
    // or Desktop/Documents/Downloads/CloudStorage) causes `sandboxd` to block indefinitely waiting
    // for TCC authorization when launched from an app bundle without that grant. Replace it with
    // Darwin's local boot-volume per-user temp directory.
    #[cfg(target_os = "macos")]
    let replaced_tmpdir_source = serves
        .then(tammad::macos_tmpdir::sanitize_process_tmpdir)
        .flatten();
    // Before any thread starts (it sets this process's own PATH): on a Mac started from the
    // Dock, find the person's tools as their terminal does.
    let tool_path = serves
        .then(|| tammad::tool_path::init(root.path()))
        .flatten();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln_scrubbed!("error: {e}");
            return ExitCode::from(EXIT_SOFTWARE);
        }
    };
    let (code, lock) = match args.command.as_str() {
        "status" => (runtime.block_on(remote(&root, "daemon.status")), None),
        "stop" => (runtime.block_on(remote(&root, "daemon.shutdown")), None),
        _ => {
            if let Err(e) = logging::init(&root, args.log_stderr) {
                eprintln_scrubbed!("warning: logging disabled: {e}");
            }
            #[cfg(target_os = "macos")]
            if let Some(source) = replaced_tmpdir_source {
                tracing::info!(
                    source,
                    "replaced TCC-protected TMPDIR with local macOS user temp directory"
                );
            }
            // Before any listener opens: the soft limit on open files raised (macOS starts a
            // process at 256), and what was got recorded with the listeners' share of it.
            tracing::info!(
                open_files = tamma_core::descriptors::open_files(),
                listener_budget = tamma_core::descriptors::listeners().limit(),
                "open file limit"
            );
            #[cfg(unix)]
            match parent_pipe {
                Some(Ok(pipe)) => tammad::parent_watch::adopt_pipe(pipe),
                Some(Err(bad)) => tracing::warn!(
                    reason = bad.reason(),
                    "the app's parent pipe is unusable; watching its process only"
                ),
                None => {}
            }
            tammad::tool_path::log_state(
                tool_path
                    .map(|c| c.refresh(tamma_core::tool_path::CACHE_AGE))
                    .as_ref(),
            );
            tammad::tool_path::start_watching();
            // `--experimental` is accepted harmlessly for backwards compatibility
            // with launch scripts (Fast decisions is controlled in Settings).
            let _ = &args.experimental;
            let user_session_secret = if args.user_session_stdin {
                use std::io::Read as _;
                let mut raw = String::new();
                if let Err(e) = std::io::stdin().take(512).read_to_string(&mut raw) {
                    eprintln_scrubbed!("error: failed to read user session secret from stdin: {e}");
                    return ExitCode::from(EXIT_USAGE);
                }
                match tammad::UserSessionSecret::from_raw(&raw) {
                    Ok(s) => Some(s),
                    Err(e) => {
                        eprintln_scrubbed!("error: {e}");
                        return ExitCode::from(EXIT_USAGE);
                    }
                }
            } else {
                None
            };
            if args.desktop_child {
                tammad::parent_watch::exit_if_drain_stalls(root.clone());
            }
            // `main` releases the state root once the runtime has stopped.
            let config = DaemonConfig::new(root)
                .with_lock_held_after_drain()
                .with_native_consent_executable(args.consent_executable)
                .with_user_session_secret(user_session_secret)
                .with_desktop_child(args.desktop_child);
            // A service Tamma Desktop launched stops with the app: a crashed or force-quit app
            // must not leave it holding the state root for an app that cannot sign in to it.
            // Command-line and unattended daemons never watch a parent.
            let config = if args.desktop_child {
                config.with_parent_watch(tammad::parent_watch::ParentProbe::expected_from_env())
            } else {
                config
            };
            runtime.block_on(run(config))
        }
    };
    // Dropping the runtime would wait for every blocking task, however long: a stopped daemon
    // whose provider turn was still blocked kept running after it released the state root.
    runtime.shutdown_timeout(EXIT_GRACE);
    // Only now, with nothing of this daemon left running, may a successor take the state root.
    if let Some(lock) = lock {
        lock.release();
    }
    code
}

async fn remote(root: &StateRoot, method: &str) -> ExitCode {
    let Some(info) = lock::read_pid_info(root) else {
        eprintln_scrubbed!("tammad is not running");
        return ExitCode::from(EXIT_UNAVAILABLE);
    };
    match Client::connect_and_hello(&info.endpoint, "tammad-cli").await {
        Ok(mut client) => match client.call(method, json!({})).await {
            Ok(v) => {
                print_json(v);
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln_scrubbed!("error: {e}");
                ExitCode::from(EXIT_SOFTWARE)
            }
        },
        Err(e) => {
            eprintln_scrubbed!("error: cannot reach tammad: {e}");
            ExitCode::from(EXIT_UNAVAILABLE)
        }
    }
}

/// Confirms the published instance answers `daemon.ping` and reports it. `None` while nothing
/// that answers is published yet.
async fn attach_published(root: &StateRoot) -> Option<ExitCode> {
    let info = lock::read_pid_info(root)?;
    tokio::time::timeout(Duration::from_secs(2), async {
        let mut client = Client::connect_and_hello(&info.endpoint, "tammad")
            .await
            .ok()?;
        client.call("daemon.ping", json!({})).await.ok()?;
        Some(())
    })
    .await
    .ok()??;
    print_json(json!({
        "status": "already_running",
        "pid": info.pid,
        "endpoint": info.endpoint,
        "store_id": info.store_id,
    }));
    Some(ExitCode::SUCCESS)
}

/// Starts the daemon, or attaches to the instance that holds the state root. While the lock is
/// held but no instance answers yet, keeps trying both: the holder may still be booting, may be
/// exiting (its lock is then free on the next try), or may be someone only probing the lock for
/// an instant (Tamma Desktop checks it is free before it starts its own).
async fn start_or_attach(config: DaemonConfig) -> Result<tammad::RunningDaemon, ExitCode> {
    let root = config.state_root.clone();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        match tammad::start(config.clone()).await {
            Ok(d) => return Ok(d),
            Err(StartError::AlreadyRunning { .. }) => {
                if let Some(code) = attach_published(&root).await {
                    return Err(code);
                }
            }
            Err(e) => {
                tracing::error!(error = %e, "startup failed");
                eprintln_scrubbed!("error: {e}");
                return Err(ExitCode::from(EXIT_SOFTWARE));
            }
        }
        if tokio::time::Instant::now() >= deadline {
            eprintln_scrubbed!("error: state root is locked but the daemon is not answering");
            return Err(ExitCode::from(EXIT_UNAVAILABLE));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match (
            signal(SignalKind::terminate()),
            signal(SignalKind::interrupt()),
        ) {
            (Ok(mut term), Ok(mut int)) => {
                tokio::select! {
                    _ = term.recv() => tracing::info!("SIGTERM received"),
                    _ = int.recv() => tracing::info!("SIGINT received"),
                }
            }
            _ => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
        tracing::info!("Ctrl-C received");
    }
}

/// Runs the daemon until it has drained. Returns the still-held state root lock, which `main`
/// releases once the runtime has stopped.
async fn run(config: DaemonConfig) -> (ExitCode, Option<lock::InstanceLock>) {
    let daemon = match start_or_attach(config).await {
        Ok(d) => d,
        Err(code) => return (code, None),
    };
    print_json(json!({
        "status": "ready",
        "pid": daemon.info.pid,
        "endpoint": daemon.info.endpoint,
        "store_id": daemon.info.store_id,
    }));
    let token = daemon.shutdown_token();
    // Test builds only: work on the blocking pool that outlives the drain, as a provider turn
    // blocked on its tool does (see `tests/process.rs`).
    #[cfg(debug_assertions)]
    if std::env::var_os("TAMMAD_TEST_STUCK_BLOCKING_WORK").is_some() {
        tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_secs(3600)));
    }
    tokio::select! {
        _ = shutdown_signal() => token.cancel(),
        _ = token.cancelled() => {}
    }
    // After a desktop relaunch there is no child handle: a Desktop service bounds its own stop
    // (on a thread of its own), so the app never needs to signal a numeric pid. Does nothing for
    // a command-line daemon.
    tammad::parent_watch::arm_exit_deadline();
    let lock = daemon.wait_holding_lock().await;
    (ExitCode::SUCCESS, lock)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn consent_executable_flag_env_and_precedence() {
        let a = parse_args_from(argv(&["run"]), None).unwrap();
        assert_eq!(a.consent_executable, None);

        let a = parse_args_from(
            argv(&[
                "--consent-executable",
                "/Applications/Tamma.app/Contents/MacOS/Tamma",
            ]),
            None,
        )
        .unwrap();
        assert_eq!(
            a.consent_executable,
            Some(PathBuf::from(
                "/Applications/Tamma.app/Contents/MacOS/Tamma"
            ))
        );

        let a = parse_args_from(argv(&["--consent-executable=/opt/tamma/desktop"]), None).unwrap();
        assert_eq!(
            a.consent_executable,
            Some(PathBuf::from("/opt/tamma/desktop"))
        );

        let env = Some(OsString::from("/from/env/desktop"));
        let a = parse_args_from(argv(&["run", "--log-stderr"]), env.clone()).unwrap();
        assert_eq!(
            a.consent_executable,
            Some(PathBuf::from("/from/env/desktop"))
        );
        assert!(a.log_stderr);

        let a = parse_args_from(argv(&["--consent-executable", "/flag/wins"]), env).unwrap();
        assert_eq!(a.consent_executable, Some(PathBuf::from("/flag/wins")));

        let a = parse_args_from(argv(&[]), Some(OsString::new())).unwrap();
        assert_eq!(a.consent_executable, None, "empty env is unset");

        assert!(parse_args_from(argv(&["--consent-executable"]), None).is_err());
        assert!(parse_args_from(argv(&["--bogus"]), None).is_err());
        assert!(parse_args_from(argv(&["-V"]), None).unwrap().version);

        // Legacy `--experimental=jev` launch flags stay accepted as a harmless no-op.
        let a = parse_args_from(argv(&["run", "--experimental=jev"]), None).unwrap();
        assert_eq!(a.experimental, vec!["jev"]);
        let a = parse_args_from(argv(&["run", "--experimental", "jev"]), None).unwrap();
        assert_eq!(a.experimental, vec!["jev"]);
    }

    #[test]
    fn consent_executable_reaches_daemon_config() {
        let dir = tempfile::tempdir().unwrap();
        let root = StateRoot::open(dir.path()).unwrap();
        let a =
            parse_args_from(argv(&["--consent-executable", "/opt/tamma/desktop"]), None).unwrap();
        let config = DaemonConfig::new(root).with_native_consent_executable(a.consent_executable);
        assert_eq!(
            config.native_consent_executable,
            Some(PathBuf::from("/opt/tamma/desktop"))
        );
    }
}
