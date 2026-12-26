#![allow(clippy::disallowed_types)]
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

#[test]
fn wrong_paths_and_malformed_inputs_reach_cli_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("invalid.json"), "{").unwrap();
    let commands: &[(&[&str], &str)] = &[
        (&["cases", "--cases", "absent"], "cannot read absent"),
        (&["cases", "--cases", "invalid.json"], "invalid"),
        (&["convert-v1", "absent"], "cannot read absent"),
        (&["convert-v1", "invalid.json"], "invalid JSON"),
        (
            &[
                "run",
                "--points",
                "no-such-point",
                "--report",
                "absent/report.json",
            ],
            "cannot write absent/report.json",
        ),
    ];
    for (args, message) in commands {
        let output = Command::new(env!("CARGO_BIN_EXE_tamma-jev-eval"))
            .current_dir(dir.path())
            .args(*args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(message),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn converted_choice_labels_restrict_the_options_in_point_order() {
    let corpus = serde_json::json!([{"point":"P4","operation_id":"review","options":["refuse","ask"],"baseline":"ask","outcome":"refuse"}]);
    let cases = case::convert_v1(&corpus).unwrap();
    let decoded = case::parse(&serde_json::to_string(&cases).unwrap()).unwrap();
    assert_eq!(decoded[0].allowed(), ["ask", "refuse"]);
    assert_eq!(decoded[0].expected.as_deref(), Some("refuse"));
}

#[cfg(debug_assertions)]
#[test]
fn live_run_without_key_refuses_real_keychain_in_tests() {
    let dir = tempfile::tempdir().unwrap();
    let cases: &[bool] = if cfg!(target_os = "macos") {
        &[false, true]
    } else {
        &[false]
    };
    for &strip_runner_env in cases {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tamma-jev-eval"));
        cmd.current_dir(dir.path())
            .args(["run", "--live", "--points", "no-such-point", "--state-root"])
            .arg(dir.path())
            .env_remove(tamma_jev_eval::key::KEY_ENV)
            .env_remove(tamma_core::os_keychain::TEST_NO_OS_KEYCHAIN_ENV);
        if strip_runner_env {
            cmd.env_remove("NEXTEST").env_remove("CARGO_TARGET_TMPDIR");
            for (key, _) in std::env::vars_os() {
                if key
                    .to_str()
                    .is_some_and(|k| k.starts_with("CARGO_BIN_EXE_"))
                {
                    cmd.env_remove(&key);
                }
            }
        } else if !tamma_core::os_keychain::has_test_runner_env(std::env::vars_os()) {
            cmd.env("CARGO_TARGET_TMPDIR", dir.path());
        }
        let output = cmd.output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success(),
            "strip_runner_env={strip_runner_env}: expected refusal, stdout={}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(
            stderr.contains("real OS keychain"),
            "strip_runner_env={strip_runner_env}: unexpected stderr: {stderr}"
        );
    }
}
