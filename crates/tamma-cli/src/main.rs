//! `tamma` binary entry point. Argument parsing happens before any runtime, socket or state
//! root work so `--version` / `--help` stay well under the 15 ms cold-start budget.
#![cfg_attr(test, allow(clippy::disallowed_types))]

use std::process::ExitCode;

use clap::Parser as _;
use tamma_cli::cli::Cli;
use tamma_cli::format::sanitize;

fn main() -> ExitCode {
    // Host the internal OS sandbox probe/launcher when `tamma daemon run` is the daemon binary.
    if let Some(code) = tammad::maybe_run_sandbox_subcommand() {
        std::process::exit(code);
    }
    // Asked early, while whoever started this process is most likely still there: a debug build
    // started by a test keeps away from the real keychain.
    tamma_core::os_keychain::is_test_harness();
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let cli = match Cli::try_parse_from(&args) {
        Ok(cli) => cli,
        Err(e) if tamma_cli::cli::hides_parse_errors(&args, &e) => {
            // `tamma unattended` takes secrets: never echo what was typed.
            let err = tamma_cli::exit::CliError::usage(tamma_cli::cli::UNATTENDED_PARSE_ERROR);
            if args.iter().any(|a| a == "--json") {
                println!("{}", err.to_json());
            } else {
                eprintln!("error: {}", err.message);
            }
            return ExitCode::from(err.exit.code());
        }
        Err(e) => e.exit(),
    };
    let json = cli.json;
    match tamma_cli::run(cli) {
        Ok(None) => ExitCode::SUCCESS,
        Ok(Some(outcome)) => {
            if json {
                println!("{}", outcome.json);
            } else if !outcome.human.is_empty() {
                println!("{}", sanitize(&outcome.human, true));
            }
            ExitCode::from(outcome.exit.code())
        }
        Err(e) => {
            if json {
                println!("{}", e.to_json());
            } else {
                eprintln!("error: {}", sanitize(&e.message, true));
            }
            ExitCode::from(e.exit.code())
        }
    }
}
