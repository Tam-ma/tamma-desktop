//! `tammad` binary.
//!
//! ```text
//! tammad [run] [--home DIR] [--log-stderr]   start (or attach to) the daemon
//! tammad status [--home DIR]                 print daemon.status as JSON
//! tammad stop [--home DIR]                   request a graceful shutdown
//! ```
//!
//! `--home` overrides `$TAMMA_HOME` (default `~/.tamma`). When another instance already owns the
//! state root, `run` verifies it is attachable, prints its metadata and exits successfully.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use serde_json::json;
use tamma_core::StateRoot;
use tammad::{lock, logging, Client, DaemonConfig, StartError};

const EXIT_USAGE: u8 = 64;
const EXIT_UNAVAILABLE: u8 = 69;
const EXIT_SOFTWARE: u8 = 70;

struct Args {
    command: String,
    home: Option<PathBuf>,
    log_stderr: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        command: "run".into(),
        home: None,
        log_stderr: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "run" | "status" | "stop" => args.command = arg,
            "--home" => args.home = Some(it.next().ok_or("--home needs a directory")?.into()),
            "--log-stderr" => args.log_stderr = true,
            "-h" | "--help" => return Err(String::new()),
            "-V" | "--version" => {
                println!("tammad {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument `{other}`")),
        }
    }
    Ok(args)
}

fn print_json(value: serde_json::Value) {
    println!("{value}");
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(msg) => {
            if !msg.is_empty() {
                eprintln!("error: {msg}");
            }
            eprintln!("usage: tammad [run|status|stop] [--home DIR] [--log-stderr]");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    let root = match StateRoot::resolve_from(
        args.home
            .clone()
            .or_else(|| std::env::var_os(tamma_core::paths::TAMMA_HOME_ENV).map(PathBuf::from)),
    ) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(EXIT_SOFTWARE);
        }
    };
    match args.command.as_str() {
        "status" => runtime.block_on(remote(&root, "daemon.status")),
        "stop" => runtime.block_on(remote(&root, "daemon.shutdown")),
        _ => {
            if let Err(e) = logging::init(&root, args.log_stderr) {
                eprintln!("warning: logging disabled: {e}");
            }
            runtime.block_on(run(root))
        }
    }
}

async fn remote(root: &StateRoot, method: &str) -> ExitCode {
    let Some(info) = lock::read_pid_info(root) else {
        eprintln!("tammad is not running");
        return ExitCode::from(EXIT_UNAVAILABLE);
    };
    match Client::connect_and_hello(&info.endpoint, "tammad-cli").await {
        Ok(mut client) => match client.call(method, json!({})).await {
            Ok(v) => {
                print_json(v);
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::from(EXIT_SOFTWARE)
            }
        },
        Err(e) => {
            eprintln!("error: cannot reach tammad: {e}");
            ExitCode::from(EXIT_UNAVAILABLE)
        }
    }
}

/// Confirms an existing instance answers `daemon.ping`, retrying while it finishes booting.
async fn attach_existing(root: &StateRoot) -> ExitCode {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(info) = lock::read_pid_info(root) {
            if let Ok(mut client) = Client::connect_and_hello(&info.endpoint, "tammad").await {
                if client.call("daemon.ping", json!({})).await.is_ok() {
                    print_json(json!({
                        "status": "already_running",
                        "pid": info.pid,
                        "endpoint": info.endpoint,
                        "store_id": info.store_id,
                    }));
                    return ExitCode::SUCCESS;
                }
            }
        }
        if tokio::time::Instant::now() >= deadline {
            eprintln!("error: state root is locked but the daemon is not answering");
            return ExitCode::from(EXIT_UNAVAILABLE);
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

async fn run(root: StateRoot) -> ExitCode {
    let daemon = match tammad::start(DaemonConfig::new(root.clone())).await {
        Ok(d) => d,
        Err(StartError::AlreadyRunning { .. }) => return attach_existing(&root).await,
        Err(e) => {
            tracing::error!(error = %e, "startup failed");
            eprintln!("error: {e}");
            return ExitCode::from(EXIT_SOFTWARE);
        }
    };
    print_json(json!({
        "status": "ready",
        "pid": daemon.info.pid,
        "endpoint": daemon.info.endpoint,
        "store_id": daemon.info.store_id,
    }));
    let token = daemon.shutdown_token();
    tokio::select! {
        _ = shutdown_signal() => token.cancel(),
        _ = token.cancelled() => {}
    }
    daemon.wait().await;
    ExitCode::SUCCESS
}
