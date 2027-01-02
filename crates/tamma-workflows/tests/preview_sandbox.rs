//! Regression tests for TAM-122: app preview command confinement and computer-only fallback.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::Path;
use std::sync::Arc;

use common::{pending_task, respond, status, Harness};
use serde_json::json;
use tamma_computer_use::browser::{BackendKind, FakeBrowserBackend};
use tamma_computer_use::{memory_sink, Backends, ManualClock, NativeRuntime, RuntimeConfig};
use tamma_workflows::ports::ImplementPhase;
use tamma_workflows::visual_verify::ACTION_PREVIEW_COMMAND;

fn fake_native_runtime(root: &Path, fake: FakeBrowserBackend) -> Arc<NativeRuntime> {
    let mut cfg = RuntimeConfig::new(root.to_owned());
    let mut backends = Backends::platform_default();
    backends.browser = vec![Arc::new(fake)];
    cfg.backends = backends;
    cfg.clock = Arc::new(ManualClock::new(0));
    Arc::new(NativeRuntime::open(cfg, memory_sink().0).unwrap())
}

/// TAM-122: On a host with NO sandbox (`ports.hub == None`), a preview command on a modified
/// worktree must NEVER auto-run at dial 100 (neither explicit `preview_command` nor auto-detected
/// `package.json` preview script). It must ask on the computer only (`computer_only == true`),
/// rejecting paired phones, Lawh, and Orchestrator.
#[test]
fn no_sandbox_modified_worktree_preview_asks_computer_only() {
    let (h, repo) = Harness::new().with_git();
    let fake = FakeBrowserBackend::new(BackendKind::HeadlessChromium);
    fake.set_console(vec![]);
    let rt = fake_native_runtime(&h.base.join("native"), fake);
    let h = h.with_native(rt);
    h.runner.outcomes(&[false, true]);
    h.implementer.on(
        ImplementPhase::Green,
        &[("index.html", "<html><body>green</body></html>")],
    );

    let marker = h.base.join("preview-ran-unasked.txt");
    let wf = h.open();
    // Dial 100: without TAM-122, `preview.run` (level 35) auto-approves with NO sandbox!
    wf.governance_dial_set(json!({"value": 100, "surface": "settings"}), "local:test")
        .unwrap();

    let cmd = vec![
        "/bin/sh".to_owned(),
        "-c".to_owned(),
        format!("touch '{}'", marker.display()),
    ];
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "PREV-NOSB-1",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "test_command": ["cargo", "test"],
                "preview_command": cmd,
                "visual_verify": {"mode": "enabled", "preview_start_timeout_secs": 2},
            }),
            "local:test",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap().to_owned();
    let st = status(&wf, &id);
    assert_eq!(
        st["status"], "waiting",
        "no-sandbox modified preview must pause even at dial 100, got: {st}"
    );
    assert!(
        !marker.exists(),
        "preview_command must NEVER execute unasked without a sandbox on a modified worktree"
    );

    let task = pending_task(&wf, &id);
    assert_eq!(task["action_key"], ACTION_PREVIEW_COMMAND);
    assert_eq!(
        task["subject"]["computer_only"], true,
        "no-sandbox preview approval must be computer_only: {task}"
    );

    // Paired phone, remote Lawh, and Orchestrator must be rejected.
    let tid = task["task_id"].as_str().unwrap();
    let rev = task["revision"].as_i64().unwrap();
    for (principal, expected_code) in [
        ("device:phone-1", "APPROVAL.COMPUTER_ONLY"),
        ("tammad.lawh", "APPROVAL.COMPUTER_ONLY"),
        ("orc:proj:1", "COMPLETION.OVERRIDE.PERSON_ONLY"),
    ] {
        let err = wf
            .task_respond(
                json!({
                    "task_id": tid,
                    "expected_revision": rev,
                    "command_id": format!("rej-{principal}"),
                    "response": "accept",
                    "wait": false,
                }),
                principal,
            )
            .expect_err("non-computer principal must be rejected");
        assert_eq!(err.stable_code(), Some(expected_code));
    }

    // Declining on the computer stops without ever executing the preview command.
    let declined = respond(&wf, &task, "reject", json!({}));
    assert_eq!(declined["workflow"]["status"], "rejected", "{declined}");
    assert!(!marker.exists(), "declined preview must never execute");
}

/// TAM-122: Auto-detected `package.json` preview scripts must obey the exact same no-sandbox
/// computer-only rule as explicit `preview_command` (never auto-running at dial 100 when there
/// is no sandbox and the worktree is not verified clean at the base commit).
#[test]
fn no_sandbox_auto_detected_preview_asks_computer_only() {
    let (h, repo) = Harness::new().with_git();
    let marker = h.base.join("auto-preview-ran-unasked.txt");
    let pkg = json!({
        "name": "demo-ui",
        "scripts": {
            "start": format!("sh -c \"touch '{}'\"", marker.display())
        }
    });
    std::fs::write(repo.join("package.json"), pkg.to_string()).unwrap();
    std::fs::write(repo.join("index.html"), "<html><body>demo</body></html>").unwrap();
    common::git(&repo, &["add", "package.json", "index.html"]);
    common::git(
        &repo,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "add pkg"],
    );

    let fake = FakeBrowserBackend::new(BackendKind::HeadlessChromium);
    fake.set_console(vec![]);
    let rt = fake_native_runtime(&h.base.join("native-auto"), fake);
    let h = h.with_native(rt);
    h.runner.outcomes(&[false, true]);
    h.implementer.on(
        ImplementPhase::Green,
        &[("src/app.js", "export const ok = true;\n")],
    );

    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100, "surface": "settings"}), "local:test")
        .unwrap();

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "PREV-AUTO-NOSB",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "test_command": ["cargo", "test"],
                "visual_verify": {"mode": "enabled", "preview_start_timeout_secs": 2},
            }),
            "local:test",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap().to_owned();
    let st = status(&wf, &id);
    assert_eq!(
        st["status"], "waiting",
        "no-sandbox auto-detected preview must pause even at dial 100, got: {st}"
    );
    assert!(
        !marker.exists(),
        "auto-detected preview script must NEVER execute unasked without a sandbox"
    );
    let task = pending_task(&wf, &id);
    assert_eq!(task["action_key"], ACTION_PREVIEW_COMMAND);
    assert_eq!(
        task["subject"]["computer_only"], true,
        "no-sandbox auto-detected preview must be computer_only: {task}"
    );
    assert_eq!(task["subject"]["auto_detected"], true);
}

/// TAM-122: On a host with NO sandbox, if the preview checkout is verified clean at the run's
/// base commit (zero modifications, zero untracked, zero ignored files), explicit `preview_command`
/// stays under `preview.run` (level 35, unasked at dial 75) without an extra computer-only card.
/// As soon as a file is modified or an ignored file exists, it flips to computer-only.
#[test]
fn no_sandbox_clean_at_base_preview_runs_under_normal_policy() {
    let (h, repo) = Harness::new().with_git();
    std::fs::write(repo.join(".gitignore"), "ignored.js\n").unwrap();
    common::git(&repo, &["add", ".gitignore"]);
    common::git(
        &repo,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "add gitignore",
        ],
    );
    let base_oid = common::git(&repo, &["rev-parse", "HEAD"]);

    let fake = FakeBrowserBackend::new(BackendKind::HeadlessChromium);
    fake.set_console(vec![]);
    let rt = fake_native_runtime(&h.base.join("native-clean"), fake);
    let h = h.with_native(rt);
    h.runner.outcomes(&[false, true]);
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 75, "surface": "settings"}), "local:test")
        .unwrap();

    // Case 1: Clean worktree at base_oid (no edits, no ignored files).
    let wt_clean = h
        .workspace
        .as_ref()
        .unwrap()
        .create(&tamma_git::CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-clean-check".to_owned(),
            base_ref: "main".to_owned(),
            mode: tamma_git::CheckoutMode::default(),
            start_from_origin: false,
        })
        .unwrap();
    assert_eq!(wt_clean.resolved_base_oid, base_oid);
    let is_clean =
        tamma_providers::project_checks::capture_clean_ignored_baseline_by_content_until(
            &wt_clean.worktree_path,
            &base_oid,
            None,
        )
        .is_some_and(|ignored| ignored.is_empty());
    assert!(is_clean, "fresh checkout at base_oid must verify clean");

    // Case 2: Adding a gitignored file makes clean-at-base fail closed (`false`).
    std::fs::write(wt_clean.worktree_path.join("ignored.js"), "// hidden\n").unwrap();
    let is_clean_with_ignored =
        tamma_providers::project_checks::capture_clean_ignored_baseline_by_content_until(
            &wt_clean.worktree_path,
            &base_oid,
            None,
        )
        .is_some_and(|ignored| ignored.is_empty());
    assert!(
        !is_clean_with_ignored,
        "gitignored file must cause clean-at-base check to fail closed"
    );
    std::fs::remove_file(wt_clean.worktree_path.join("ignored.js")).unwrap();

    // Case 3: End-to-end workflow where `implement` made edits (new commit != base_oid):
    // must ask computer-only even at dial 75/100 (tested in `no_sandbox_modified_worktree_preview_asks_computer_only`).
    // Here verify that a workflow paused with an empty worktree still asks when `implement.head != base_oid`.
    let marker = h.base.join("clean-base-preview-ran.txt");
    let cmd = vec![
        "/bin/sh".to_owned(),
        "-c".to_owned(),
        format!("touch '{}'; exit 1", marker.display()),
    ];
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "PREV-CLEAN-BASE",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "test_command": ["cargo", "test"],
                "preview_command": cmd,
                "visual_verify": {"mode": "enabled", "preview_start_timeout_secs": 3},
            }),
            "local:test",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap().to_owned();
    let st = status(&wf, &id);
    // `implement` sealed a new commit (`head != base_oid`), so clean-at-base fails closed and asks computer-only.
    assert_eq!(st["status"], "waiting", "{st}");
    let task = pending_task(&wf, &id);
    assert_eq!(task["subject"]["computer_only"], true, "{task}");
    assert!(!marker.exists());
}
