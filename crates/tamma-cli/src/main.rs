//! `tamma` binary entry point. Argument parsing happens before any runtime, socket or state
//! root work so `--version` / `--help` stay well under the 15 ms cold-start budget.

use std::process::ExitCode;

use clap::Parser;
use tamma_cli::cli::Cli;

fn main() -> ExitCode {
    let cli = Cli::parse();
    let json = cli.json;
    match tamma_cli::run(cli) {
        Ok(None) => ExitCode::SUCCESS,
        Ok(Some(outcome)) => {
            if json {
                println!("{}", outcome.json);
            } else if !outcome.human.is_empty() {
                println!("{}", outcome.human);
            }
            ExitCode::from(outcome.exit.code())
        }
        Err(e) => {
            if json {
                println!("{}", e.to_json());
            } else {
                eprintln!("error: {e}");
            }
            ExitCode::from(e.exit.code())
        }
    }
}
