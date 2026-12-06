//! How many `git` processes one tool approval starts.
//!
//! On a read-only step with pinned project checks, whether a declared check may run depends on
//! the checkout being clean at its pinned commit, and that check runs `git`. v0.1.46 ran it for
//! every place the approval path asked for the turn's test commands: 44 `git` processes for
//! one Bash approval, about a second each time on a busy machine (g46).
use super::*;
use crate::detect::git_spawns;
use std::path::Path;

fn git(root: &Path, args: &[&str]) {
    let ok = std::process::Command::new("git")
        .args([
            "-c",
            "user.email=dev@example.invalid",
            "-c",
            "user.name=dev",
        ])
        .args(args)
        .current_dir(root)
        .status()
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

fn rev_parse_head(root: &Path) -> String {
    let out = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(root)
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// A committed node project, its checks pinned at that commit as a read-only step pins them.
struct PinnedRun {
    _tmp: tempfile::TempDir,
    root: std::path::PathBuf,
    registry: ActiveTurnRegistry,
}

impl PinnedRun {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("test")).unwrap();
        std::fs::write(
            root.join("package.json"),
            r#"{"name":"rb","type":"module","scripts":{"test":"node --test","lint":"node scripts/lint.js"}}"#,
        )
        .unwrap();
        std::fs::write(root.join("src/server.js"), "export {}\n").unwrap();
        std::fs::write(root.join("test/a.test.js"), "export {}\n").unwrap();
        git(&root, &["init", "-q"]);
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "--no-verify", "-m", "base"]);
        Self {
            _tmp: tmp,
            root,
            registry: ActiveTurnRegistry::new(Arc::new(|_| {})),
        }
    }

    /// A verify step's turn: read-only, its declared checks pinned at the commit.
    fn verify_turn(&self, workflow: &str) -> TurnExecutionContext {
        let base = rev_parse_head(&self.root);
        let mut pin = crate::project_checks::ProjectChecks::live(&self.root, true).unwrap();
        pin.ignored_baseline =
            crate::project_checks::capture_clean_ignored_baseline(&self.root, &base);
        pin.base_oid = Some(base);
        let mut spec = serde_json::from_value::<TurnStartSpec>(json!({
            "workflow_id": workflow, "project_id": "proj", "input": "step",
        }))
        .unwrap()
        .turn_spec();
        spec.cwd = Some(self.root.clone());
        spec.approval_policy = crate::approvals::ReadPolicy {
            dial: 75,
            project_checks: Some(pin),
            declared_checks: true,
            worktree_edits: false,
            ..Default::default()
        };
        let (_turn, exec) = self
            .registry
            .register(
                Arc::new(tamma_decide::RulesEngine),
                &spec,
                None,
                true,
                Duration::from_millis(200),
                None,
                None,
            )
            .unwrap();
        exec
    }

    /// g46's recorded command: the project's tests and lint, in the run folder.
    fn checks_request(&self, id: &str) -> ApprovalRequest {
        let r = self.root.display();
        ApprovalRequest {
            request_id: id.into(),
            tool_name: "Bash".into(),
            input: json!({
                "command": format!(
                    "cd {r} && npm run test 2>&1 | tail -30; npm run lint 2>&1 | tail -5 | grep -E 'error|warn'"
                ),
                "description": "checks",
            }),
            tool_use_id: None,
            suggestions: None,
            tool_set: Some(crate::tool_actions::ToolSet::Claude),
        }
    }
}

/// Asked as the drivers ask: the approval event, then the decision.
fn approve(exec: &TurnExecutionContext, req: &ApprovalRequest) -> (ApprovalDecision, usize) {
    let before = git_spawns();
    exec.sink
        .on_event(TurnEvent::ApprovalRequested(req.clone()));
    let decision = exec.decide(req);
    (decision, git_spawns() - before)
}

#[test]
fn one_approval_checks_the_checkout_once() {
    let run = PinnedRun::new();
    let exec = run.verify_turn("wf-git-once");
    let (decision, spawns) = approve(&exec, &run.checks_request("g46-1"));
    assert!(
        matches!(decision, ApprovalDecision::AllowOnce),
        "the pinned checks run on a clean checkout: {decision:?}"
    );
    assert!(spawns <= 4, "{spawns} git processes for one approval");
}

#[test]
fn each_approval_checks_the_checkout_once() {
    let run = PinnedRun::new();
    let exec = run.verify_turn("wf-git-each");
    for id in ["g46-1", "g46-2"] {
        let (decision, spawns) = approve(&exec, &run.checks_request(id));
        assert_eq!(decision, ApprovalDecision::AllowOnce);
        assert!((1..=4).contains(&spawns), "{id}: {spawns} git processes");
    }
}

fn tool_call(exec: &TurnExecutionContext, call_id: &str, name: &str, input: serde_json::Value) {
    exec.sink.on_event(TurnEvent::ToolCallStarted {
        call_id: call_id.into(),
        name: name.into(),
        input,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    });
    exec.sink.on_event(TurnEvent::ToolCallCompleted {
        call_id: call_id.into(),
        output: String::new(),
        is_error: false,
        exit_code: Some(0),
    });
}

/// The guarantee the read-only checks rest on: an edit between two approvals is seen, whoever
/// made it.
#[test]
fn an_edit_made_outside_the_turn_is_seen_at_the_next_approval() {
    let run = PinnedRun::new();
    let exec = run.verify_turn("wf-git-outside");
    approve(&exec, &run.checks_request("g46-1"));
    std::fs::write(run.root.join("src/server.js"), "export const x = 1;\n").unwrap();
    let (decision, _) = approve(&exec, &run.checks_request("g46-2"));
    assert_ne!(decision, ApprovalDecision::AllowOnce, "changed checkout");
}

/// A call that may write, running alongside, between the approval event and its decision.
#[test]
fn a_call_that_ends_between_the_ask_and_the_decision_is_seen() {
    let run = PinnedRun::new();
    let exec = run.verify_turn("wf-git-between");
    let req = run.checks_request("g46-1");
    exec.sink
        .on_event(TurnEvent::ApprovalRequested(req.clone()));
    tool_call(
        &exec,
        "bash-1",
        "Bash",
        json!({"command": "touch src/left.js"}),
    );
    std::fs::write(run.root.join("src/left.js"), "").unwrap();
    assert_ne!(
        exec.decide(&req),
        ApprovalDecision::AllowOnce,
        "changed checkout"
    );
}

#[test]
fn after_a_call_has_ended_an_approval_still_checks_once() {
    let run = PinnedRun::new();
    let exec = run.verify_turn("wf-git-ended");
    tool_call(&exec, "bash-1", "Bash", json!({"command": "ls"}));
    let (decision, spawns) = approve(&exec, &run.checks_request("g46-1"));
    assert_eq!(decision, ApprovalDecision::AllowOnce);
    assert!(spawns <= 4, "{spawns} git processes for one approval");
}
