//! A shell request that asks to turn the sandbox off (Claude Code's
//! `dangerouslyDisableSandbox: true`) is its own action, `shell.run.unsandboxed`: level 101,
//! locked, never answered by the dial, an "allow for this session" grant or an override, and
//! never confused with the ordinary command it carries. Tamma keeps its own sandbox on: an
//! approved request runs with the flag removed.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::json;
use tamma_decide::decision::{DecisionOutcome, ReasonCode, ALWAYS_HUMAN};
use tamma_providers::approvals::{
    disables_sandbox, session_grant_key, without_sandbox_escape, ReadPolicy,
};
use tamma_providers::driver::ApprovalRequest;

const UNSANDBOXED: &str = "shell.run.unsandboxed";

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
fn any_flag_but_false_or_null_counts_as_a_sandbox_off_request() {
    // An unclear value is asked about as the stricter action, never run at the dial.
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
fn a_sandbox_off_request_is_classified_as_its_own_action_not_the_command_it_carries() {
    let root = tempfile::tempdir().unwrap();
    for sandbox_verified in [false, true] {
        let p = policy(75, sandbox_verified);
        // Without the flag the confirmed lint command is ordinary `test.run` and runs.
        let plain = bash(json!({"command": "npm run lint"}));
        let d = p.classify_decision("proj", "run", Some(root.path()), &plain);
        assert_eq!(d.action.primary.action_id, "test.run");
        assert!(p.allows(Some(root.path()), &plain));

        for command in [
            "npm run lint",
            "ls",
            "python3 -c 'print(1)'",
            "frobnicate --all",
        ] {
            let req = bash(json!({"command": command, "dangerouslyDisableSandbox": true}));
            let d = p.classify_decision("proj", "run", Some(root.path()), &req);
            assert_eq!(d.action.primary.action_id, UNSANDBOXED, "{command}");
            assert_eq!(d.action.primary.level, Some(ALWAYS_HUMAN), "{command}");
            assert!(d.action.primary.force_human, "{command}");
            assert_eq!(d.abstract_view.level, ALWAYS_HUMAN, "{command}");
            assert!(!p.allows(Some(root.path()), &req), "{command}");
        }
    }
}

#[test]
fn no_dial_runs_it_and_the_audit_names_the_sandbox_off_action() {
    let root = tempfile::tempdir().unwrap();
    let req = bash(json!({"command": "npm run lint", "dangerouslyDisableSandbox": true}));
    for dial in [0, 75, 100] {
        let (d, audit) =
            policy(dial, true).decide_with_audit("proj", "run", Some(root.path()), &req);
        assert_eq!(d.outcome, DecisionOutcome::Escalate, "dial {dial}");
        assert!(d.escalate, "dial {dial}");
        assert_eq!(d.action_id, UNSANDBOXED, "dial {dial}");
        assert_eq!(d.level, ALWAYS_HUMAN, "dial {dial}");
        // Level 101: no dial value reaches it.
        assert_eq!(d.reason.code(), ReasonCode::AlwaysHuman, "dial {dial}");
        assert_eq!(audit.action_id, UNSANDBOXED, "dial {dial}");
        assert_eq!(audit.level, ALWAYS_HUMAN, "dial {dial}");
        assert_eq!(
            audit.action_label,
            "Run a command without the sandbox, where it can read and change files outside the project."
        );
    }
}

#[test]
fn an_always_or_session_rule_for_the_ordinary_command_never_covers_it() {
    let root = tempfile::tempdir().unwrap();
    let p = policy(75, true);
    let plain = bash(json!({"command": "npm run lint"}));
    let off = bash(json!({"command": "npm run lint", "dangerouslyDisableSandbox": true}));

    // The ordinary command can be remembered for the session...
    let plain_key = session_grant_key(&plain).expect("an ordinary command has a grant key");
    assert!(p.session_grant_applies(Some(root.path()), &plain));
    // ...but the sandbox-off request has no grant key at all, so nothing remembered matches
    // it, and the policy re-checks it every time.
    assert_eq!(session_grant_key(&off), None);
    assert_ne!(Some(plain_key), session_grant_key(&off));
    assert!(!p.session_grant_applies(Some(root.path()), &off));
    // Not even at the top of the dial.
    assert!(!policy(100, true).session_grant_applies(Some(root.path()), &off));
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
    // An ordinary request is passed through untouched.
    let plain = json!({"command": "ls", "timeout": 5000});
    assert_eq!(without_sandbox_escape(&plain), plain);
}
