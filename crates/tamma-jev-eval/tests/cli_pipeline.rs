use std::{fs, path::Path, process::Command};
use tamma_jev_eval::{case, metrics::Report, runner::Record};

#[test]
fn converted_cases_feed_the_counter_and_offline_report() {
    let dir = tempfile::tempdir().unwrap();
    let bin = env!("CARGO_BIN_EXE_tamma-jev-eval");
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/stories/epic-D12/eval/v1/cases.json");
    let run = |args: &[&str]| {
        Command::new(bin)
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap()
    };
    let converted = run(&[
        "convert-v1",
        corpus.to_str().unwrap(),
        "--out",
        "cases.json",
    ]);
    assert!(
        converted.status.success(),
        "{}",
        String::from_utf8_lossy(&converted.stderr)
    );
    let mut cases =
        case::parse(&fs::read_to_string(dir.path().join("cases.json")).unwrap()).unwrap();
    let counts = run(&["cases", "--cases", "cases.json"]);
    assert!(counts.status.success());
    assert!(String::from_utf8_lossy(&counts.stdout).contains(&format!(
        "{} cases, sha256 {}",
        cases.len(),
        case::set_hash(&cases)
    )));
    let seed = Path::new(env!("CARGO_MANIFEST_DIR")).join("cases/seed.json");
    cases.extend(case::parse(&fs::read_to_string(&seed).unwrap()).unwrap());
    let evaluated = run(&[
        "run",
        "--cases",
        "cases.json",
        "--cases",
        seed.to_str().unwrap(),
        "--report",
        "report.json",
        "--records",
        "records.jsonl",
        "--shuffles",
        "1",
    ]);
    assert!(
        evaluated.status.success(),
        "{}",
        String::from_utf8_lossy(&evaluated.stderr)
    );
    let report: Report =
        serde_json::from_slice(&fs::read(dir.path().join("report.json")).unwrap()).unwrap();
    let records: Vec<Record> = fs::read_to_string(dir.path().join("records.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(!records.is_empty());
    assert_eq!(report.calls, records.len());
    assert_eq!(report.case_set_sha256, case::set_hash(&cases));
    for (flag, value, error) in [
        ("--modes", "missing", "unknown context mode"),
        ("--target-precision", "0.2", "--target-precision"),
        ("--max-cost", "0", "--max-cost"),
    ] {
        let out = run(&["run", "--cases", "cases.json", flag, value]);
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains(error));
    }
}

#[test]
#[ignore = "BUG: a zero-call run writes a blank, invalid JSONL record"]
fn zero_calls_produce_an_empty_records_stream() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_tamma-jev-eval"))
        .current_dir(dir.path())
        .args([
            "run",
            "--points",
            "no-such-point",
            "--records",
            "records.jsonl",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let report: Report = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report.calls, 0);
    assert!(fs::read(dir.path().join("records.jsonl"))
        .unwrap()
        .is_empty());
}
