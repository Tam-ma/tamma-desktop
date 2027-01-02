//! Reproduces the u41d bug where `runner_report::run_with_report` eagerly created a
//! `tamma-report-*` directory in `TMPDIR` even for commands whose `plan` returns `None`
//! (such as `npm run test` wrapping `node --test` in Roombook) or reads stdout directly
//! (`cargo test`).
//!
//! Runs in its own integration test binary so mutating `TMPDIR` cannot race with other tests.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tamma_workflows::devruns::runner_report;
use tamma_workflows::ports::{CommandOutcome, CommandRunner};

#[derive(Debug)]
struct ObservingRunner {
    tmpdir: std::path::PathBuf,
    seen_report_dirs: Arc<Mutex<Vec<String>>>,
}

impl CommandRunner for ObservingRunner {
    fn run(&self, _cwd: &Path, _argv: &[String], _timeout: Duration) -> CommandOutcome {
        let entries: Vec<String> = std::fs::read_dir(&self.tmpdir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|name| name.starts_with("tamma-report-"))
            .collect();
        self.seen_report_dirs
            .lock()
            .expect("lock seen_report_dirs")
            .extend(entries);
        CommandOutcome {
            exit_code: Some(0),
            timed_out: false,
            output_tail: "ok\n".into(),
            full_output: None,
            report: None,
        }
    }

    fn is_confined(&self) -> bool {
        true
    }
}

#[test]
fn heuristic_and_stdout_runners_never_create_report_tempdir() {
    let isolated_tmp = tempfile::tempdir().expect("isolated tempdir");
    let project = tempfile::tempdir().expect("project tempdir");
    std::fs::write(
        project.path().join("package.json"),
        r#"{"name":"roombook","scripts":{"test":"node --test"}}"#,
    )
    .expect("write package.json");

    let vars: &[&str] = if cfg!(windows) {
        &["TMP", "TEMP", "TMPDIR"]
    } else {
        &["TMPDIR"]
    };
    let saved: Vec<(&str, Option<std::ffi::OsString>)> =
        vars.iter().map(|&k| (k, std::env::var_os(k))).collect();
    for &k in vars {
        std::env::set_var(k, isolated_tmp.path());
    }

    // 1. `npm run test` wrapping `node --test`: `plan` returns `None`, so `TMPDIR` is untouched.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let runner = ObservingRunner {
        tmpdir: isolated_tmp.path().to_path_buf(),
        seen_report_dirs: Arc::clone(&seen),
    };
    let out = runner_report::run_with_report(
        &runner,
        project.path(),
        &["npm".into(), "run".into(), "test".into()],
        Duration::from_secs(5),
    );
    assert!(out.passed());
    assert!(
        seen.lock().expect("lock seen").is_empty(),
        "npm run test wrapping node --test must not create a tamma-report-* tempdir"
    );

    // 2. `cargo test`: `Source::Output` reads stdout directly, so `TMPDIR` is untouched.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let runner = ObservingRunner {
        tmpdir: isolated_tmp.path().to_path_buf(),
        seen_report_dirs: Arc::clone(&seen),
    };
    let out = runner_report::run_with_report(
        &runner,
        project.path(),
        &["cargo".into(), "test".into()],
        Duration::from_secs(5),
    );
    assert!(out.passed());
    assert!(
        seen.lock().expect("lock seen").is_empty(),
        "cargo test must not create a tamma-report-* tempdir"
    );

    // 3. Direct `node --test`: `Source::File` DOES create a `tamma-report-*` tempdir while running
    //    and cleans it up on return.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let runner = ObservingRunner {
        tmpdir: isolated_tmp.path().to_path_buf(),
        seen_report_dirs: Arc::clone(&seen),
    };
    let out = runner_report::run_with_report(
        &runner,
        project.path(),
        &["node".into(), "--test".into()],
        Duration::from_secs(5),
    );
    assert!(out.passed());
    assert_eq!(
        seen.lock().expect("lock seen").len(),
        1,
        "direct node --test must create a tamma-report-* tempdir while running"
    );
    let leftover: Vec<_> = std::fs::read_dir(isolated_tmp.path())
        .expect("read isolated_tmp")
        .flatten()
        .collect();
    assert!(leftover.is_empty(), "report tempdir must be cleaned up");

    for (k, prev) in saved {
        match prev {
            Some(v) => std::env::set_var(k, v),
            None => std::env::remove_var(k),
        }
    }
}
