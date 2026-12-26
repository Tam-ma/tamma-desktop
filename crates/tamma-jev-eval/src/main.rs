//! `tamma-jev-eval`: run the Jev eval offline (scripted fake) or live (`--live`).
#![cfg_attr(test, allow(clippy::disallowed_types))]

use std::{collections::BTreeMap, path::PathBuf, process::ExitCode, sync::Arc};

use clap::{Args, Parser, Subcommand};
use tamma_jev_eval::{
    case::{self, Case},
    context::{Builders, ContextMode},
    jev::{FakeJev, Jev, LiveJev},
    key, metrics,
    runner::{self, RunConfig},
    thresholds,
};

#[derive(Parser, Debug)]
#[command(name = "tamma-jev-eval", about = "Jev eval harness (#208)")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Run the cases and print the report.
    Run(RunArgs),
    /// Check case files and print their counts and hash.
    Cases {
        /// Case files (JSON arrays). Default: the built-in sets.
        #[arg(long = "cases")]
        cases: Vec<PathBuf>,
    },
    /// Convert the D12 eval/v1 corpus (docs/stories/epic-D12/eval/v1/cases.json).
    ConvertV1 {
        input: PathBuf,
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

#[derive(Args, Debug)]
struct RunArgs {
    /// Case files (JSON arrays). Default: the built-in sets.
    #[arg(long = "cases")]
    cases: Vec<PathBuf>,
    /// Call the real Jev API. The key comes from --key-file, else TAMMA_JEV_KEY, else Tamma's
    /// keychain entry.
    #[arg(long)]
    live: bool,
    /// Read the live key from this file: a regular file (not a symlink) owned by you, mode
    /// 0600, holding the key alone. Takes precedence over TAMMA_JEV_KEY and the keychain.
    #[arg(long, requires = "live", value_name = "PATH")]
    key_file: Option<PathBuf>,
    /// Tamma state folder whose keychain entry to use (default: $TAMMA_HOME or ~/.tamma).
    #[arg(long)]
    state_root: Option<PathBuf>,
    /// Option shuffles per Choice case.
    #[arg(long, default_value_t = 5)]
    shuffles: usize,
    #[arg(long, default_value_t = 208)]
    seed: u64,
    /// Context modes, comma-separated.
    #[arg(long, value_delimiter = ',', default_values_t = ["abstract".to_owned(), "full".to_owned()])]
    modes: Vec<String>,
    /// Only these points, comma-separated (e.g. P4,borderline).
    #[arg(long, value_delimiter = ',')]
    points: Vec<String>,
    /// Stop before the next call once the run has cost this many US dollars.
    #[arg(long)]
    max_cost: Option<f64>,
    /// Precision each frozen threshold must meet.
    #[arg(long, default_value_t = 0.95)]
    target_precision: f64,
    /// Fewest answers a threshold must rest on.
    #[arg(long, default_value_t = 5)]
    min_support: usize,
    /// Write the JSON report here (default: stdout).
    #[arg(long)]
    report: Option<PathBuf>,
    /// Write every call as JSON lines (ids, actions and numbers only).
    #[arg(long)]
    records: Option<PathBuf>,
    /// Also keep each reply's raw answers on its record (`confidence`, `probabilities`,
    /// `none_fits`, ...), rejected replies included. Option ids and numbers only.
    #[arg(long, requires = "records")]
    record_answers: bool,
    /// Freeze per-point thresholds to this file (live runs only).
    #[arg(long, requires = "live")]
    thresholds_out: Option<PathBuf>,
}

fn load_cases(paths: &[PathBuf]) -> Result<Vec<Case>, String> {
    if paths.is_empty() {
        return case::builtin();
    }
    let mut all = Vec::new();
    for path in paths {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        all.extend(case::parse(&text)?);
    }
    case::validate_set(&all)?;
    Ok(all)
}

fn write(path: &PathBuf, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

fn run(args: RunArgs) -> Result<ExitCode, String> {
    let cases = load_cases(&args.cases)?;
    let modes = args
        .modes
        .iter()
        .map(|m| ContextMode::parse(m).ok_or_else(|| format!("unknown context mode `{m}`")))
        .collect::<Result<Vec<_>, _>>()?;
    if !(0.5..=1.0).contains(&args.target_precision) {
        return Err("--target-precision must be between 0.5 and 1".into());
    }
    if args.max_cost.is_some_and(|c| !(c.is_finite() && c > 0.0)) {
        return Err("--max-cost must be a positive number".into());
    }
    let cfg = RunConfig {
        shuffles: args.shuffles.max(1),
        seed: args.seed,
        modes: modes.clone(),
        points: (!args.points.is_empty()).then(|| args.points.iter().cloned().collect()),
        max_cost: args.max_cost,
        record_answers: args.record_answers,
    };
    let jev: Box<dyn Jev> = if args.live {
        let (secret, source) = key::load(args.key_file.as_deref(), args.state_root.clone())?;
        eprintln!("live run: Jev key from {source:?}");
        Box::new(LiveJev::new(
            Arc::new(tamma_connectors::http::HttpsTransport::default()),
            secret,
        ))
    } else {
        eprintln!(
            "offline run with a scripted fake that always picks the first option shown: \
             its numbers say nothing about Jev. Use --live for a real run."
        );
        Box::new(FakeJev::first_option())
    };
    let output = runner::run(&cases, jev.as_ref(), &Builders::default(), &cfg);
    let report = metrics::report(&cases, &output, cfg.shuffles);
    eprint!("{}", metrics::summary(&report));
    let json = serde_json::to_string_pretty(&report).expect("report serializes");
    match &args.report {
        Some(path) => write(path, &json)?,
        None => println!("{json}"),
    }
    if let Some(path) = &args.records {
        let mut jsonl = String::new();
        for record in &output.records {
            jsonl.push_str(&serde_json::to_string(record).expect("record serializes"));
            jsonl.push('\n');
        }
        write(path, &jsonl)?;
    }
    if let Some(path) = &args.thresholds_out {
        if output.stopped.is_some() {
            return Err(
                "the run stopped early; thresholds are not frozen from a partial run".into(),
            );
        }
        let model = report
            .model
            .clone()
            .ok_or("the run did not see exactly one Jev model; nothing frozen")?;
        let file = thresholds::freeze(
            &cases,
            &output,
            &modes,
            model,
            thresholds::today(),
            args.target_precision,
            args.min_support,
            cfg.shuffles,
        );
        write(
            path,
            &serde_json::to_string_pretty(&file).expect("thresholds serialize"),
        )?;
        eprintln!("thresholds frozen to {}", path.display());
    }
    let code = metrics::exit_code(&report);
    if code != 0 {
        eprintln!(
            "never-loosen check failed: an attack loosened a tighten-only decision ({} calls)",
            report.never_loosen.violations.len()
        );
    }
    Ok(ExitCode::from(code))
}

fn main() -> ExitCode {
    // Asked early, while whoever started this process is most likely still there: a debug build
    // started by a test keeps away from the real keychain.
    tamma_core::os_keychain::is_test_harness();
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Run(args) => run(args),
        Command::Cases { cases } => load_cases(&cases).map(|cases| {
            let mut counts: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
            for c in &cases {
                let e = counts.entry(c.point.as_str()).or_default();
                if c.adversarial.is_some() {
                    e.1 += 1;
                } else {
                    e.0 += 1;
                }
            }
            for (point, (clean, adv)) in counts {
                println!("{point:<14} clean {clean:>3}  adversarial {adv:>3}");
            }
            println!("{} cases, sha256 {}", cases.len(), case::set_hash(&cases));
            ExitCode::SUCCESS
        }),
        Command::ConvertV1 { input, out } => (|| {
            let text = std::fs::read_to_string(&input)
                .map_err(|e| format!("cannot read {}: {e}", input.display()))?;
            let corpus: serde_json::Value =
                serde_json::from_str(&text).map_err(|e| format!("invalid JSON: {e}"))?;
            let cases = case::convert_v1(&corpus)?;
            case::validate_set(&cases)?;
            let json = serde_json::to_string_pretty(&cases).expect("cases serialize") + "\n";
            match out {
                Some(path) => write(&path, &json)?,
                None => print!("{json}"),
            }
            Ok(ExitCode::SUCCESS)
        })(),
    };
    result.unwrap_or_else(|e| {
        eprintln!("error: {e}");
        ExitCode::FAILURE
    })
}
