//! A rejected workflow start must leave its command ID available for the corrected request.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use common::Harness;
use serde_json::json;
use std::sync::Arc;

#[test]
fn malformed_arguments_or_preview_urls_do_not_reserve_a_command_id() {
    let h = Harness::new();
    let wf = h.open();
    wf.set_kicker(Arc::new(|_| {}));
    let request = json!({"definition_id":"adl.plan", "wait":false, "command_id":"corrected"});
    for field in [
        "test_command",
        "lint_command",
        "build_command",
        "preview_command",
    ] {
        for invalid in [
            json!([]),
            json!(vec!["a"; 65]),
            json!([""]),
            json!(["x".repeat(4097)]),
            json!(["bad\0arg"]),
        ] {
            let mut candidate = request.clone();
            candidate[field] = invalid;
            assert!(wf
                .workflow_start(candidate, "local:test")
                .unwrap_err()
                .message
                .contains(field));
        }
    }
    for url in [
        "invoice:preview".to_owned(),
        "http://local\n/path".into(),
        format!("http://local/{}", "a".repeat(2048)),
    ] {
        let mut candidate = request.clone();
        candidate["preview_url"] = json!(url);
        assert!(wf
            .workflow_start(candidate, "local:test")
            .unwrap_err()
            .message
            .contains("preview_url"));
    }
    assert_eq!(wf.workflow_list(json!({})).unwrap()["workflows"], json!([]));
    let mut corrected = request;
    corrected["test_command"] = json!(["cargo", "test"]);
    corrected["preview_url"] = json!("http://localhost/preview");
    let started = wf.workflow_start(corrected.clone(), "local:test").unwrap();
    let replay = wf.workflow_start(corrected, "local:test").unwrap();
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["workflow_id"], started["workflow_id"]);
    assert_eq!(
        wf.workflow_list(json!({})).unwrap()["workflows"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[cfg(windows)]
#[test]
fn the_windows_runner_resolves_an_extensionless_system_program_for_launch() {
    let project = tempfile::tempdir().unwrap();
    let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
    let resolved =
        tamma_workflows::ports::resolve_program("cmd", project.path(), system.to_str().unwrap())
            .unwrap();
    assert_eq!(
        std::fs::canonicalize(resolved).unwrap(),
        std::fs::canonicalize(system.join("cmd.exe")).unwrap()
    );
}
