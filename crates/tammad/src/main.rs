//! `tammad` binary.
//!
//! ```text
//! tammad [run] [--home DIR] [--log-stderr] [--consent-executable PATH]
//!             [--desktop-child] [--user-session-stdin]
//!                                            start (or attach to) the daemon
//! tammad status [--home DIR]                 print daemon.status as JSON
//! tammad stop [--home DIR]                   request a graceful shutdown
//! tammad store-smoke [--home DIR] [--flow ID] [--store-timeout SECS] [--turn-timeout SECS]
//!                                            the release gate against the flow store
//! ```
//!
//! `store-smoke` (`tammad::store_smoke`) runs this daemon on a new, empty home (`--home` or
//! `$TAMMA_HOME`; never `~/.tamma`) against the flow store it would use (`$TAMMA_FLOWS_URL`, else
//! the built-in one), with a scripted agent, and exits 1 unless every prompt and flow meant for
//! this version is taken and a planning run's first prompted turn gets the store's prompt.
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
/// `store-smoke` found the store unfit for this version.
const EXIT_GATE: u8 = 1;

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
    /// `store-smoke`: the flow its run starts, and its waits in seconds.
    smoke_flow: Option<String>,
    smoke_store_wait: Option<u64>,
    smoke_turn_wait: Option<u64>,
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
        smoke_flow: None,
        smoke_store_wait: None,
        smoke_turn_wait: None,
    };
    let mut flag_consent = None;
    let mut it = argv.into_iter();
    while let Some(raw) = it.next() {
        let arg = raw.to_string_lossy().into_owned();
        match arg.as_str() {
            "run" | "status" | "stop" | "store-smoke" => args.command = arg,
            "--flow" => {
                let flow = it.next().ok_or("--flow needs a workflow definition id")?;
                args.smoke_flow = Some(flow.to_string_lossy().into_owned());
            }
            "--store-timeout" => args.smoke_store_wait = Some(seconds(it.next(), &arg)?),
            "--turn-timeout" => args.smoke_turn_wait = Some(seconds(it.next(), &arg)?),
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

/// A flag's value as a whole number of seconds above 0.
fn seconds(value: Option<OsString>, flag: &str) -> Result<u64, String> {
    value
        .and_then(|v| v.to_str()?.parse::<u64>().ok())
        .filter(|s| *s > 0)
        .ok_or_else(|| format!("{flag} needs a number of seconds above 0"))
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
                "usage: tammad [run|status|stop|store-smoke] [--home DIR] [--log-stderr] [--consent-executable PATH]"
            );
            return ExitCode::from(EXIT_USAGE);
        }
    };
    if args.version {
        println!("tammad {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    if args.command == "store-smoke" {
        return run_store_smoke(&args, std::env::var_os(tamma_core::paths::TAMMA_HOME_ENV));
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
                tammad::macos_tmpdir::log_replacement(source);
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

/// `tammad store-smoke`. `home_env` is `$TAMMA_HOME`; `--home` wins over it. Prints variable
/// names, never their values: CI logs are public.
fn run_store_smoke(args: &Args, home_env: Option<OsString>) -> ExitCode {
    use tammad::flow_store::{FlowStoreConfig, ADDRESS_ENV};
    use tammad::store_smoke::{self, SmokeConfig};

    let named_by = if args.home.is_some() {
        "--home".to_owned()
    } else {
        tamma_core::paths::TAMMA_HOME_ENV.to_owned()
    };
    let Some(home) = args
        .home
        .clone()
        .or_else(|| home_env.filter(|h| !h.is_empty()).map(PathBuf::from))
        .filter(|h| h.is_absolute())
    else {
        eprintln_scrubbed!(
            "error: store-smoke needs --home or {} naming a new, empty folder by its full path",
            tamma_core::paths::TAMMA_HOME_ENV
        );
        return ExitCode::from(EXIT_USAGE);
    };
    if let Err(f) = store_smoke::check_fresh(&home) {
        eprintln_scrubbed!("error: {f}");
        return ExitCode::from(EXIT_USAGE);
    }
    let root = match std::fs::create_dir_all(&home)
        .map_err(|e| e.to_string())
        .and_then(|()| StateRoot::open(&home).map_err(|e| e.to_string()))
    {
        Ok(root) => root,
        Err(e) => {
            eprintln_scrubbed!("error: {e}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    if let Err(e) = logging::init(&root, args.log_stderr) {
        eprintln_scrubbed!("warning: logging disabled: {e}");
    }
    let address = std::env::var(ADDRESS_ENV)
        .ok()
        .filter(|a| !a.trim().is_empty());
    println!(
        "env: home from {named_by}; {ADDRESS_ENV} {}",
        if address.is_some() {
            "set"
        } else {
            "not set (the built-in store and keys)"
        },
    );
    let mut cfg = SmokeConfig::new(home, FlowStoreConfig::from_env(address));
    if let Some(flow) = &args.smoke_flow {
        cfg.flow = flow.clone();
    }
    if let Some(s) = args.smoke_store_wait {
        cfg.store_wait = Duration::from_secs(s);
    }
    if let Some(s) = args.smoke_turn_wait {
        cfg.turn_wait = Duration::from_secs(s);
    }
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
    let result = runtime.block_on(store_smoke::run(cfg, &|line| println!("{line}")));
    runtime.shutdown_timeout(EXIT_GRACE);
    match result {
        Ok(passed) => {
            print_json(json!({
                "status": "passed",
                "seq": passed.store.seq,
                "prompts_listed": passed.store.prompts_listed,
                "prompts_taken": passed.store.prompts_taken,
                "flows": passed.store.flows,
                "stage": passed.stage,
                "prompt": passed.prompt_key,
                "prompt_sha256": passed.prompt_sha256,
                "received_sha256": passed.received_sha256,
            }));
            ExitCode::SUCCESS
        }
        Err(failures) => {
            // The last line is what a CI report reads: codes and counts only.
            let codes: Vec<&str> = failures.iter().map(|f| f.code).collect();
            let mut refusals = std::collections::BTreeMap::<&str, usize>::new();
            for code in failures.iter().filter_map(|f| f.refusal) {
                *refusals.entry(code).or_default() += 1;
            }
            print_json(json!({"status": "failed", "failures": codes, "refusals": refusals}));
            ExitCode::from(EXIT_GATE)
        }
    }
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

    /// The smoke never runs on a home that was used: not one named nowhere, not a relative one,
    /// not one with anything in it.
    #[test]
    fn store_smoke_needs_a_new_empty_home_by_its_full_path() {
        let usage = format!("{:?}", ExitCode::from(EXIT_USAGE));
        let refused = |code: ExitCode| format!("{code:?}") == usage;
        let args = |home: Option<&str>| {
            let mut v = vec!["store-smoke".to_owned()];
            if let Some(h) = home {
                v.extend(["--home".to_owned(), h.to_owned()]);
            }
            parse_args_from(v.into_iter().map(OsString::from), None).unwrap()
        };
        assert!(refused(run_store_smoke(&args(None), None)));
        assert!(refused(run_store_smoke(&args(Some("relative/home")), None)));
        let used = tempfile::tempdir().unwrap();
        std::fs::write(used.path().join("daemon.pid"), "1").unwrap();
        let home = used.path().to_string_lossy().into_owned();
        assert!(refused(run_store_smoke(&args(Some(&home)), None)));
        // `$TAMMA_HOME` names it the same way, and is refused the same way.
        assert!(refused(run_store_smoke(
            &args(None),
            Some(OsString::from(&home))
        )));
        let names: Vec<_> = std::fs::read_dir(used.path()).unwrap().flatten().collect();
        assert_eq!(names.len(), 1, "a refused home is left as it was");
    }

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

        let a = parse_args_from(
            argv(&[
                "store-smoke",
                "--flow",
                "adl.plan",
                "--store-timeout",
                "30",
                "--turn-timeout",
                "9",
            ]),
            None,
        )
        .unwrap();
        assert_eq!(a.command, "store-smoke");
        assert_eq!(a.smoke_flow.as_deref(), Some("adl.plan"));
        assert_eq!((a.smoke_store_wait, a.smoke_turn_wait), (Some(30), Some(9)));
        for bad in ["0", "-1", "soon"] {
            assert!(parse_args_from(argv(&["store-smoke", "--turn-timeout", bad]), None).is_err());
        }
        assert!(parse_args_from(argv(&["store-smoke", "--store-timeout"]), None).is_err());
        assert!(parse_args_from(argv(&["store-smoke", "--flow"]), None).is_err());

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
