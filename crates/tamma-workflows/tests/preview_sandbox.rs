//! Regression tests for TAM-122: app preview command confinement and computer-only fallback.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{status, Harness};
use serde_json::{json, Value};
use tamma_computer_use::browser::{BackendKind, FakeBrowserBackend};
use tamma_computer_use::{memory_sink, Backends, ManualClock, NativeRuntime, RuntimeConfig};
use tamma_workflows::ports::ImplementPhase;
use tamma_workflows::visual_verify::ACTION_PREVIEW_COMMAND;

fn wait_for_computer_only_preview(wf: &tamma_workflows::Workflows, id: &str) -> Value {
    // Loaded Windows CI runners regularly take 11–18 s to reach `visual_verify` through
    // `adl.issue-to-pr` (`plan` + `implement` git worktree + `VisualPreviewWorktree::create`),
    // so allow up to 60 s while the workflow is actively running, and fail immediately if the
    // workflow leaves `"running"` without opening the card.
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        let inbox = wf
            .task_inbox(json!({"workflow_id": id, "state": "pending"}))
            .unwrap();
        if let Some(t) = inbox["tasks"].as_array().and_then(|a| {
            a.iter().find(|t| {
                t["action_key"] == ACTION_PREVIEW_COMMAND && t["subject"]["computer_only"] == true
            })
        }) {
            return t.clone();
        }
        let st = status(wf, id);
        if st["status"] != "running" {
            let all = wf
                .task_inbox(json!({"workflow_id": id, "state": "all"}))
                .unwrap();
            panic!(
                "workflow {id} stopped before opening computer_only preview card: status={st} tasks={all}"
            );
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    let st = status(wf, id);
    let all = wf
        .task_inbox(json!({"workflow_id": id, "state": "all"}))
        .unwrap();
    wf.close_load_gate();
    panic!(
        "expected pending computer_only preview card for {id} within 60s: status={st} tasks={all}"
    );
}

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
                "wait": false,
            }),
            "local:test",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap().to_owned();
    let wf_bg = wf.clone();
    let id_bg = id.clone();
    let driver = std::thread::spawn(move || wf_bg.drive(&id_bg));

    let task = wait_for_computer_only_preview(&wf, &id);
    assert!(
        !marker.exists(),
        "preview_command must NEVER execute unasked without a sandbox on a modified worktree"
    );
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

    // Declining on the computer skips screen checks on every OS without rejecting the run or
    // ever executing the preview command.
    wf.task_respond(
        json!({
            "task_id": tid,
            "expected_revision": rev,
            "command_id": "decline-nosb-preview",
            "response": "reject",
            "wait": false,
        }),
        "local:test",
    )
    .unwrap();
    let final_status = driver.join().unwrap().unwrap();
    assert_ne!(
        final_status, "rejected",
        "declining an unconfined preview must skip screen checks, not reject the run: {final_status}"
    );
    assert!(!marker.exists(), "declined preview must never execute");
    let after = status(&wf, &id);
    assert_eq!(
        after["visual_verify"]["skipped"], true,
        "declining no-sandbox preview must record skipped visual_verify: {after}"
    );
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
                "wait": false,
            }),
            "local:test",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap().to_owned();
    let wf_bg = wf.clone();
    let id_bg = id.clone();
    let driver = std::thread::spawn(move || wf_bg.drive(&id_bg));

    let task = wait_for_computer_only_preview(&wf, &id);
    assert!(
        !marker.exists(),
        "auto-detected preview script must NEVER execute unasked without a sandbox"
    );
    assert_eq!(task["action_key"], ACTION_PREVIEW_COMMAND);
    assert_eq!(
        task["subject"]["computer_only"], true,
        "no-sandbox auto-detected preview must be computer_only: {task}"
    );
    wf.task_respond(
        json!({
            "task_id": task["task_id"],
            "expected_revision": task["revision"],
            "command_id": "decline-auto-nosb",
            "response": "reject",
            "wait": false,
        }),
        "local:test",
    )
    .unwrap();
    let _ = driver.join().unwrap().unwrap();
    assert!(!marker.exists());
}

/// TAM-122 (Blocking #3): On a host with NO sandbox, there is NO "clean at base" exception for
/// previews: even when the checkout is identical to the base commit, explicit `preview_command`
/// always asks on this computer only (never auto-runs at dial 100), and when `person == false`
/// (nobody present) it skips cleanly without running the preview command.
#[test]
fn no_sandbox_preview_always_asks_and_skips_when_person_absent() {
    let (h, repo) = Harness::new().with_git();
    let fake = FakeBrowserBackend::new(BackendKind::HeadlessChromium);
    fake.set_console(vec![]);
    let rt = fake_native_runtime(&h.base.join("native-clean"), fake);
    let h = h.with_native(rt);
    h.runner.outcomes(&[false, true]);
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100, "surface": "settings"}), "local:test")
        .unwrap();

    // 1. With a person present, no-sandbox preview always asks computer-only at dial 100.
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
                "issue_id": "PREV-NO-CLEAN-EX",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "test_command": ["cargo", "test"],
                "preview_command": cmd,
                "visual_verify": {"mode": "enabled", "preview_start_timeout_secs": 3},
                "wait": false,
            }),
            "local:test",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap().to_owned();
    let wf_bg = wf.clone();
    let id_bg = id.clone();
    let driver = std::thread::spawn(move || wf_bg.drive(&id_bg));
    let task = wait_for_computer_only_preview(&wf, &id);
    assert_eq!(task["subject"]["computer_only"], true, "{task}");
    assert!(!marker.exists());
    wf.task_respond(
        json!({
            "task_id": task["task_id"],
            "expected_revision": task["revision"],
            "command_id": "decline-clean-preview",
            "response": "reject",
            "wait": false,
        }),
        "local:test",
    )
    .unwrap();
    let _ = driver.join().unwrap().unwrap();
    assert!(!marker.exists());

    // 2. With `person == false` (nobody at the computer), no-sandbox preview skips cleanly and
    //    never runs the command.
    let marker_unattended = h.base.join("unattended-preview-ran.txt");
    let cmd_unattended = vec![
        "/bin/sh".to_owned(),
        "-c".to_owned(),
        format!("touch '{}'; exit 1", marker_unattended.display()),
    ];
    h.runner.outcomes(&[false, true]);
    let started_unattended = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "PREV-UNATTENDED",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "person": false,
                "test_command": ["cargo", "test"],
                "preview_command": cmd_unattended,
                "visual_verify": {"mode": "enabled", "preview_start_timeout_secs": 3},
            }),
            "local:test",
        )
        .unwrap();
    let id_unattended = started_unattended["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let st_unattended = status(&wf, &id_unattended);
    assert!(
        !marker_unattended.exists(),
        "unattended no-sandbox preview must NEVER execute"
    );
    assert_eq!(
        st_unattended["visual_verify"]["skipped"], true,
        "unattended no-sandbox preview must skip screen checks: {st_unattended}"
    );
    assert_eq!(
        st_unattended["visual_verify"]["skip_reason"], "preview_sandbox_unavailable",
        "{st_unattended}"
    );
}
