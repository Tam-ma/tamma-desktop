//! A shell request carrying Claude Code's `dangerouslyDisableSandbox` flag is never honoured by
//! Tamma: both Claude transports strip the flag unconditionally via `without_sandbox_escape`, and
//! Tamma's OS sandbox stays on. Therefore the gate classifies the request as the command it
//! carries (not `shell.run.unsandboxed` at level 101), while `ACT.SANDBOX.BYPASSED` (`honored:
//! false`, action `shell.run.unsandboxed`) still records every flagged attempt (TAM-96).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::json;
use tamma_core::act_events as act;
use tamma_providers::approvals::{
    disables_sandbox, without_sandbox_escape, ReadPolicy, SANDBOX_OFF_ACTION,
};
use tamma_providers::driver::{ApprovalRequest, TurnEvent};
use tamma_providers::turns::replay_turn;

fn bash(input: serde_json::Value) -> ApprovalRequest {
    ApprovalRequest {
        request_id: "req-sandbox-off".into(),
        tool_name: "Bash".into(),
        input,
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    }
}

fn policy(dial: u8, sandbox_verified: bool) -> ReadPolicy {
    ReadPolicy {
        own_scope: None,
        dial,
        worktree_edits: true,
        // The benchmark's confirmed lint command: alone it is `test.run` (30) and runs at 75.
        commands: vec![vec!["npm".into(), "run".into(), "lint".into()]],
        sandbox_verified,
        ..Default::default()
    }
}

#[test]
fn any_flag_but_false_or_null_is_detected_by_disables_sandbox() {
    // Any unclear value is still recognized so `ACT.SANDBOX.BYPASSED` records it and
    // `without_sandbox_escape` strips it before execution.
    for flag in [json!(true), json!("true"), json!(1), json!("yes")] {
        let input = json!({"command": "npm run lint", "dangerouslyDisableSandbox": flag});
        assert!(disables_sandbox(&bash(input.clone())), "{input}");
    }
    for input in [
        json!({"command": "npm run lint"}),
        json!({"command": "npm run lint", "dangerouslyDisableSandbox": false}),
        json!({"command": "npm run lint", "dangerouslyDisableSandbox": null}),
    ] {
        assert!(!disables_sandbox(&bash(input.clone())), "{input}");
    }
}

#[test]
fn a_sandbox_off_request_is_classified_as_the_command_it_carries() {
    let root = tempfile::tempdir().unwrap();
    for sandbox_verified in [false, true] {
        let p = policy(75, sandbox_verified);
        for command in [
            "npm run lint",
            "ls",
            "python3 -c 'print(1)'",
            "frobnicate --all",
        ] {
            let plain = bash(json!({"command": command}));
            let flagged = bash(json!({"command": command, "dangerouslyDisableSandbox": true}));
            let pd = p.classify_decision("proj", "run", Some(root.path()), &plain);
            let fd = p.classify_decision("proj", "run", Some(root.path()), &flagged);
            assert_eq!(
                fd.action.primary.action_id, pd.action.primary.action_id,
                "{command} (sandbox_verified={sandbox_verified})"
            );
            assert_eq!(
                fd.action.primary.level, pd.action.primary.level,
                "{command} (sandbox_verified={sandbox_verified})"
            );
            assert_eq!(
                fd.action.primary.force_human, pd.action.primary.force_human,
                "{command} (sandbox_verified={sandbox_verified})"
            );
            assert_eq!(
                fd.abstract_view.level, pd.abstract_view.level,
                "{command} (sandbox_verified={sandbox_verified})"
            );
            assert_ne!(
                fd.action.primary.action_id, SANDBOX_OFF_ACTION,
                "{command} must not be classified as {SANDBOX_OFF_ACTION}"
            );
            assert_eq!(
                p.allows(Some(root.path()), &flagged),
                p.allows(Some(root.path()), &plain),
                "{command} (sandbox_verified={sandbox_verified})"
            );
        }
        // Safe commands run at dial 75; unknown commands still ask for their own reason.
        assert!(p.allows(
            Some(root.path()),
            &bash(json!({"command": "npm run lint", "dangerouslyDisableSandbox": true}))
        ));
        assert!(p.allows(
            Some(root.path()),
            &bash(json!({"command": "ls", "dangerouslyDisableSandbox": true}))
        ));
        assert!(!p.allows(
            Some(root.path()),
            &bash(json!({"command": "frobnicate --all", "dangerouslyDisableSandbox": true}))
        ));
    }
}

#[test]
fn flagged_and_plain_commands_produce_the_same_decision_and_audit_across_dials() {
    let root = tempfile::tempdir().unwrap();
    let plain = bash(json!({"command": "npm run lint"}));
    let flagged = bash(json!({"command": "npm run lint", "dangerouslyDisableSandbox": true}));
    for dial in [0, 30, 75, 100] {
        let p = policy(dial, true);
        let (pd, pa) = p.decide_with_audit("proj", "run", Some(root.path()), &plain);
        let (fd, fa) = p.decide_with_audit("proj", "run", Some(root.path()), &flagged);
        assert_eq!(
            (
                fd.outcome,
                fd.escalate,
                fd.action_id,
                fd.level,
                fd.reason.code()
            ),
            (
                pd.outcome,
                pd.escalate,
                pd.action_id,
                pd.level,
                pd.reason.code()
            ),
            "dial {dial}"
        );
        assert_eq!(
            (fa.action_id, fa.level, fa.action_label),
            (pa.action_id, pa.level, pa.action_label),
            "dial {dial}"
        );
    }
    // Because the flag is stripped before execution, a remembered decision for the command
    // answers it with or without the flag: both have the same key.
    let key = |r: &ApprovalRequest| {
        let p = policy(0, true);
        p.memory_key(
            Some(root.path()),
            r,
            &p.classify_decision("", "", Some(root.path()), r),
        )
        .ok()
        .map(|k| k.key)
    };
    assert!(key(&plain).is_some());
    assert_eq!(key(&flagged), key(&plain));
}

#[test]
fn an_allowed_request_keeps_the_sandbox_on() {
    let input = json!({
        "command": "npm run lint",
        "description": "Run the linter",
        "dangerouslyDisableSandbox": true,
    });
    let kept = without_sandbox_escape(&input);
    assert_eq!(
        kept,
        json!({"command": "npm run lint", "description": "Run the linter"})
    );
    assert!(!disables_sandbox(&bash(kept)));
    // Unclear non-boolean values are stripped too.
    let odd = json!({"command": "npm test", "dangerouslyDisableSandbox": "true"});
    assert_eq!(without_sandbox_escape(&odd), json!({"command": "npm test"}));
    // An ordinary request is passed through untouched.
    let plain = json!({"command": "ls", "timeout": 5000});
    assert_eq!(without_sandbox_escape(&plain), plain);
}

#[test]
fn flagged_call_still_records_act_sandbox_bypassed_honored_false() {
    let root = tempfile::tempdir().unwrap();
    let events = replay_turn(Some(root.path().to_path_buf()), false, |emit| {
        emit(TurnEvent::ToolCallStarted {
            call_id: "call-1".into(),
            name: "Bash".into(),
            input: json!({
                "command": "npm test",
                "dangerouslyDisableSandbox": true,
            }),
            tool_set: None,
        });
        emit(TurnEvent::ToolCallCompleted {
            call_id: "call-1".into(),
            output: "ok".into(),
            is_error: false,
            exit_code: Some(0),
        });
    });
    let bypassed = events
        .iter()
        .find(|e| e.event_type == act::SANDBOX_BYPASSED)
        .expect("flagged tool call must still emit ACT.SANDBOX.BYPASSED");
    assert_eq!(bypassed.payload["actionId"], SANDBOX_OFF_ACTION);
    assert_eq!(bypassed.payload["honored"], json!(false));
    assert_eq!(bypassed.payload["toolCallId"], "call-1");
}

/// Roombook v0.1.48 regression (TAM-96, seq 2047 & seq 2622): the agent set
/// `dangerouslyDisableSandbox: true` on `npm test`. Because Tamma strips the flag and keeps the
/// sandbox on (`ACT.SANDBOX.BYPASSED` `honored: false`), the flagged command must classify as the
/// command it carries (`test.run` / level <= 75, no ask at dial 75), never `shell.run.unsandboxed`
/// at level 101.
#[test]
fn the_recorded_flagged_npm_test_commands_are_classified_as_the_command_they_carry() {
    let root = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let worktree = tamma_core::paths::canonicalize(root.path()).unwrap();
    let tmp = tamma_core::paths::canonicalize(scratch.path()).unwrap();
    let p = ReadPolicy {
        own_scope: None,
        dial: 75,
        worktree_edits: true,
        commands: vec![vec!["npm".into(), "test".into()]],
        scratch_dir: Some(tmp.clone()),
        sandbox_verified: true,
        ..Default::default()
    };
    // Written with `/`, as Git Bash takes it on Windows too: the line leaves it unquoted, where
    // bash reads a `\` as an escape.
    let tmp_str = tmp.to_string_lossy().replace('\\', "/");
    for template in [
        "npm test > {TMP}/out.txt 2>&1 ; echo $? ; grep -E 'fail' {TMP}/out.txt ; grep -c 'ok' {TMP}/out.txt",
        "npm test 2>&1 | tail -10",
    ] {
        let cmd = template.replace("{TMP}", &tmp_str);
        let plain = bash(json!({ "command": cmd }));
        let flagged = bash(json!({ "command": cmd, "dangerouslyDisableSandbox": true }));
        let (plain_dec, _) = p.decide_with_audit("proj", "run", Some(&worktree), &plain);
        let (flagged_dec, _) = p.decide_with_audit("proj", "run", Some(&worktree), &flagged);
        assert_eq!(
            (
                flagged_dec.action_id.as_str(),
                flagged_dec.level,
                flagged_dec.escalate
            ),
            (
                plain_dec.action_id.as_str(),
                plain_dec.level,
                plain_dec.escalate
            ),
            "{template}"
        );
        assert_ne!(flagged_dec.action_id, SANDBOX_OFF_ACTION, "{template}");
        // The redirect then read is spared the write-then-read floor only where the sandbox is
        // proven to contain the check (macOS and Linux, the matcher's `check_in_run`).
        let floored =
            template.contains("grep") && !cfg!(any(target_os = "macos", target_os = "linux"));
        assert_eq!(flagged_dec.level <= 75, !floored, "{template}: {flagged_dec:?}");
        assert_eq!(flagged_dec.escalate, floored, "{template}: {flagged_dec:?}");
        assert_eq!(p.allows(Some(&worktree), &flagged), !floored, "{template}");
    }
}
