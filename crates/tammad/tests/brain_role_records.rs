//! End-to-end role-recording consistency across Brain's `desktop-coding` flow (`design`, `red`,
//! `green`, `refactor`, `verify`, `self_review`) and Brain's `planner` / `reviewer` turns.
//!
//! Runs through the real daemon wiring (`MockBrain` → `DaemonExecutor` + `BrainDev` →
//! `Workflows` → `HubAgent` → `ActiveTurnRegistry` → `ProviderHub` → store A) with a distinct
//! account and model ranked per canonical role in [`CanonicalRole::ALL`].
//!
//! Asserts that for every turn, every role-bearing event (`DEVRUN.RUN.STEPPED`,
//! `WORKFLOW.INPUTS.RECORDED`, `ACT.SESSION.STARTED`, `DECISION.AUDIT.MADE`,
//! `PROVIDER_RUN.ROLE.RESOLVED`, `COST.TURN.RECORDED`) carries the exact same `role` — equal to
//! the owner's role whose model list actually picked the account/model — while Brain's raw step
//! role is preserved only as `brainRole`, coding stage labels live in `stage`, and no
//! conflicting `workRole` / `routingRole` fields or prompt-cell overrides appear.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use serde_json::{json, Value};
use tamma_brain_client::mock::{DevPolicy, MockBrain};
use tamma_core::act_events as act;
use tamma_providers::driver::{TokenUsage, TurnOutcome, UsageReported};
use tamma_providers::drivers::{InteractiveTurn, ScriptedFactory};
use tamma_providers::roles::CanonicalRole;
use tamma_workflows::devruns::{
    coding, DevBackend, DevDecision, Kind, LocalBackend, StartSpec, StepReceipt,
};
use tamma_workflows::requirements::RunContext;
use tammad::{Client, RunningDaemon};

const SEAT: &str = "h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s";

/// Brain coding policy backed by the local coding state machine, emitting each step's raw Brain
/// role on the wire (`planner` for `design`, `tester` for `red`/`verify`, `implementer`
/// for `green`/`refactor`/`self_review`).
#[derive(Debug)]
struct CodingPolicy;

fn local_coding() -> LocalBackend {
    LocalBackend {
        kind: Kind::Coding,
        wait_secs: 86_400,
        review_round_cap: coding::DEFAULT_REVIEW_ROUND_CAP,
    }
}

fn brain_role_for(stage: &str) -> &'static str {
    match stage {
        coding::DESIGN => "planner",
        coding::RED | coding::VERIFY => "tester",
        coding::RED_REVIEW => "reviewer",
        _ => "implementer",
    }
}

fn wire(d: DevDecision) -> Value {
    match d {
        DevDecision::Execute {
            stage_id,
            step_seq,
            brief,
            ..
        } => json!({
            "kind": "execute",
            "stage_id": stage_id,
            "step_seq": step_seq,
            "role": brain_role_for(&stage_id),
            "brief": brief,
        }),
        DevDecision::Await(w) => {
            let mut body = serde_json::to_value(&w).unwrap();
            body["step_seq"] = json!(0);
            if !body["expires_at_ms"].is_u64() {
                body["expires_at_ms"] = json!(4_102_444_800_000u64);
            }
            json!({"kind": "await_human", "body": body})
        }
        DevDecision::Complete { body } => json!({"kind": "complete", "body": body}),
        DevDecision::Escalate {
            stage_id,
            reason_code,
            message,
        } => json!({"kind": "escalate", "body": {
            "stage_id": stage_id,
            "reason_code": reason_code,
            "message": message,
        }}),
        DevDecision::Halt { message, .. } => {
            json!({"kind": "halt", "body": {"code": "step_budget_exhausted", "message": message}})
        }
    }
}

impl DevPolicy for CodingPolicy {
    fn start(&self, _workflow_id: &str, labels: &[String], now_ms: u64) -> (String, Value) {
        let ctx = RunContext {
            device_id: "srv".into(),
            thread_id: "srv".into(),
            project_id: None,
            request_id: None,
            origin: "issue".into(),
        };
        let spec = StartSpec {
            labels: labels.to_vec(),
            ..Default::default()
        };
        let a = local_coding()
            .start("srv", &ctx, &spec, now_ms as i64)
            .unwrap();
        (a.token, wire(a.decision))
    }

    fn next_step(
        &self,
        _workflow_id: &str,
        state: &str,
        step_seq: u32,
        stage_id: &str,
        receipt: &Value,
        now_ms: u64,
    ) -> Option<(String, Value)> {
        let r: StepReceipt = serde_json::from_value(receipt.clone()).unwrap();
        let a = local_coding()
            .next_step(state, step_seq, stage_id, &r, now_ms as i64)
            .unwrap();
        (!a.stale).then(|| (a.token, wire(a.decision)))
    }

    fn respond(
        &self,
        _workflow_id: &str,
        state: &str,
        wait_id: &str,
        choice: &str,
        answer: Option<&str>,
        now_ms: u64,
    ) -> (String, Value) {
        let a = local_coding()
            .respond(state, wait_id, choice, answer, None, now_ms as i64)
            .unwrap();
        (a.token, wire(a.decision))
    }

    fn active(&self, _: &str, state: &str) -> Value {
        let s: Value = serde_json::from_str(state).unwrap_or_default();
        json!({"stage_id": s["stage"], "round": s["round"].as_u64().unwrap_or(0)})
    }
}

fn ok_checks(stage: &str) -> Value {
    json!(coding::required_checks(stage)
        .iter()
        .map(|id| json!({"id": id, "status": "done", "evidence": format!("checked {id} in worktree")}))
        .collect::<Vec<_>>())
}

fn turn_outcome(model: &str, output: Value) -> TurnOutcome {
    TurnOutcome {
        output: output.to_string(),
        native_thread_id: Some(format!("sess-{model}")),
        usage: TokenUsage {
            input_tokens: 120,
            output_tokens: 45,
            ..Default::default()
        },
        reported_cost_micros: None,
        reported_cost_is_incremental: false,
        headers: Vec::new(),
        usage_id: None,
        model: Some(model.into()),
        launched_model: None,
        aux_models: Vec::new(),
        model_usage: Vec::new(),
        usage_reported: Some(UsageReported::all()),
        usage_from_session_log: false,
        single_request: false,
        tool_activity: false,
    }
}

fn init_repo(repo: &Path) {
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/lib.rs"), "pub fn init() {}\n").unwrap();
    // Deterministic local test script: red fails when tests/greet.rs exists without src/greet.rs,
    // baseline and green pass.
    let script = repo.join("run_tests.sh");
    std::fs::write(
        &script,
        "#!/bin/sh\n\
         if [ -f tests/greet_test.rs ] && [ ! -f src/greet.rs ]; then\n\
           printf 'failures:\\n    greet_test::greets\\n    greet_test::greets_twice\\n\\ntest result: FAILED. 4 passed; 2 failed; 0 ignored\\n'\n\
           exit 101\n\
         elif [ -f tests/greet_test.rs ] && [ -f src/greet.rs ]; then\n\
           printf 'test result: ok. 6 passed; 0 failed; 0 ignored\\n'\n\
           exit 0\n\
         else\n\
           printf 'test result: ok. 4 passed; 0 failed; 0 ignored\\n'\n\
           exit 0\n\
         fi\n",
    )
    .unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
    };
    git(&["init", "-b", "main"]);
    git(&["config", "user.name", "Test"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["add", "."]);
    git(&["commit", "-m", "init"]);
}

async fn setup_roles(c: &mut Client) {
    let mut role_rankings = Vec::new();
    for r in CanonicalRole::ALL {
        let acct = format!("acct-{r}");
        let model = format!("model-{r}");
        c.call(
            "provider.account.register",
            json!({
                "instance_id": acct,
                "driver": "claude",
                "account": acct,
                "account_home": "isolated",
                "models": [model],
            }),
        )
        .await
        .unwrap();
        role_rankings.push(json!({
            "role": r.as_str(),
            "entries": [{"instance_id": acct, "model": model}],
        }));
    }
    c.call("provider.roles.set", json!({"roles": role_rankings}))
        .await
        .unwrap();
}

async fn read_all_events(home: &Home) -> Vec<tamma_core::StoredEvent> {
    let store = tamma_store::Store::open(&home.root, tamma_store::StoreConfig::default()).unwrap();
    let mut after = tamma_core::Seq::ZERO;
    let mut all = Vec::new();
    loop {
        let page = store
            .read_page(&tamma_store::EventQuery::after(after))
            .unwrap();
        all.extend(page.events);
        if !page.has_more || page.next_after_seq <= after {
            break;
        }
        after = page.next_after_seq;
    }
    all
}

fn active_worktree(repo: &Path, workflow_id: &str) -> PathBuf {
    let out = std::process::Command::new("git")
        .current_dir(repo)
        .args(["worktree", "list", "--porcelain"])
        .output()
        .unwrap();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            let pb = PathBuf::from(p.trim());
            if pb.file_name().and_then(|n| n.to_str()) == Some(workflow_id) {
                return pb;
            }
        }
    }
    panic!(
        "no worktree for {workflow_id} in {}",
        String::from_utf8_lossy(&out.stdout)
    );
}

/// Runs Brain's `tamma-ai.issue-to-pr` cycle (`plan` as `planner` → `desktop-coding` child across
/// `design`, `red`, `green`, `refactor`, `verify`, `self_review` → `review` as `reviewer`) with
/// distinct accounts ranked per owner work role, and asserts every role-bearing event for every
/// turn (and `workflow.timing`) carries the exact same `role` matching the role whose model list
/// ran the turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_role_bearing_event_for_brain_coding_and_review_records_the_real_role() {
    let mock = MockBrain::start(SEAT, "ROLE-RECORDS-MOCK").await.unwrap();
    mock.set_dev_policy(Arc::new(CodingPolicy));
    mock.enable_coding_child_with_review("issue-to-pr");

    let home = Home::new();
    home.seed_finished_tutorial();
    let repo = home.dir.path().join("roombook");
    init_repo(&repo);

    let factory = ScriptedFactory::new();
    // 1. Parent cycle step 1 (`Role::Planner` -> `architect` -> `acct-architect`).
    //    `ScriptedAccount` drains `interactive` before `turn_queue`, so `plan` and `design` both
    //    use `next_interactive_turn` in execution order, followed by `verify` and `self_review`.
    factory
        .account("acct-architect")
        .next_interactive_turn(InteractiveTurn {
            text_after: json!({"summary": "Plan: add greet helper."}).to_string(),
            ..Default::default()
        });
    // 2. Child coding `design` (`Role::Planner` -> `architect` -> `acct-architect`).
    //    Also request a file write on this read-only step so the Orchestrator router emits
    //    `DECISION.AUDIT.MADE` with `routing.askedBy`.
    let design_reply = json!({
        "status": "succeeded",
        "document": "# Design notes\nAdd greet(name) returning hello.",
        "checks": ok_checks(coding::DESIGN),
    });
    factory
        .account("acct-architect")
        .next_interactive_turn(InteractiveTurn {
            text_before: String::new(),
            approval_tool: Some("Write".into()),
            approval_input: Some(json!({
                "file_path": "src/disallowed.rs",
                "content": "// read-only step must not write",
            })),
            wait_for_steer: false,
            text_after: design_reply.to_string(),
            ..Default::default()
        });
    // 3. Child coding `verify` and `self_review` (`Role::Planner` -> `architect`).
    factory.account("acct-architect").next_turn(turn_outcome(
        "model-architect",
        json!({
            "status": "succeeded",
            "document": "Verification passed.",
            "checks": ok_checks(coding::VERIFY),
        }),
    ));
    factory.account("acct-architect").next_turn(turn_outcome(
        "model-architect",
        json!({
            "status": "succeeded",
            "review_approved": true,
            "document": "Self-review approved.",
            "checks": ok_checks(coding::SELF_REVIEW),
        }),
    ));

    // Child coding `red`, `green`, `refactor` (editing stages -> `implementer` -> `developer` ->
    // `acct-developer`).
    let dev_turn = Arc::new(Mutex::new(0u32));
    for _ in 0..3 {
        let dev_turn = dev_turn.clone();
        let repo_root = repo.clone();
        factory
            .account("acct-developer")
            .next_turn_from(move |req| {
                let cwd = active_worktree(&repo_root, &req.workflow_id);
                let mut n = dev_turn.lock().unwrap();
                *n += 1;
                match *n {
                    1 => {
                        std::fs::create_dir_all(cwd.join("tests")).unwrap();
                        std::fs::write(
                            cwd.join("tests/greet_test.rs"),
                            "#[test]\nfn greets() { assert_eq!(greet(), \"hi\"); }\n\
                         #[test]\nfn greets_twice() { assert_eq!(greet(), greet()); }\n",
                        )
                        .unwrap();
                        turn_outcome(
                            "model-developer",
                            json!({
                                "status": "succeeded",
                                "fail_reason": "assertion",
                                "document": "Red tests written.",
                                "checks": ok_checks(coding::RED),
                            }),
                        )
                    }
                    2 => {
                        std::fs::create_dir_all(cwd.join("src")).unwrap();
                        std::fs::write(
                            cwd.join("src/greet.rs"),
                            "pub fn greet(name: &str) -> String { format!(\"hello {name}\") }\n",
                        )
                        .unwrap();
                        turn_outcome(
                            "model-developer",
                            json!({
                                "status": "succeeded",
                                "document": "Green implementation complete.",
                                "checks": ok_checks(coding::GREEN),
                            }),
                        )
                    }
                    _ => turn_outcome(
                        "model-developer",
                        json!({
                            "status": "succeeded",
                            "document": "Refactored cleanly.",
                            "checks": ok_checks(coding::REFACTOR),
                        }),
                    ),
                }
            });
    }

    // Review turn (`reviewer` -> `acct-reviewer`).
    factory.account("acct-reviewer").next_turn(turn_outcome(
        "model-reviewer",
        json!({"verdict": "approve", "issues": []}),
    ));

    let mut cfg = home.config();
    cfg.workspace_roots = vec![repo.clone()];
    cfg.brain.url_override = Some(mock.url());
    cfg.providers.factory = factory.clone();
    cfg.workflows.devruns.enabled = true;
    cfg.workflows.requirements.gate_work = false;
    let d: RunningDaemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&d).await;

    c.call(
        "thread.create",
        json!({
            "project_id": "roombook",
            "repo_path": repo,
            "title": "roombook",
            "command_id": "bind-roombook",
        }),
    )
    .await
    .unwrap();
    confirm_test_command(&mut c, &repo, &["sh", "./run_tests.sh"]).await;
    c.call("brain.configure", json!({"tamma_ai_enabled": true}))
        .await
        .unwrap();
    c.call("brain.workflow_consent", json!({})).await.unwrap();
    c.call(
        "brain.auth.set_session",
        json!({"seat_jwt": SEAT, "auto_register_device": true}),
    )
    .await
    .unwrap();
    c.call("governance.dial.set", json!({"value": 95}))
        .await
        .unwrap();
    setup_roles(&mut c).await;

    // Run Brain's `tamma-ai.issue-to-pr`: parent `plan` (planner -> architect) -> `desktop-coding`
    // child (`design`, `red`, `green`, `refactor`, `verify`, `self_review`) -> parent `review`
    // (reviewer -> reviewer).
    let started = c
        .call(
            "workflow.start",
            json!({
                "definition_id": "tamma-ai.issue-to-pr",
                "project_id": "roombook",
                "repo_path": repo,
                "brief": "Add greet helper for roombook",
                "base_ref": "main",
                "test_command": ["sh", "./run_tests.sh"],
                "lint_command": ["git", "diff", "--check"],
                "wait": false,
            }),
        )
        .await
        .unwrap();
    let workflow_id = started["workflow_id"].as_str().unwrap().to_owned();

    let wf_done = tokio::time::timeout(Duration::from_secs(45), async {
        loop {
            let inbox = c.call("task.inbox", json!({})).await.unwrap();
            if let Some(tasks) = inbox["tasks"].as_array() {
                for task in tasks {
                    if task["state"] == "pending" {
                        let task_id = task["task_id"].as_str().unwrap();
                        let rev = task["revision"].as_i64().unwrap_or(0);
                        let _ = c
                            .call(
                                "task.respond",
                                json!({
                                    "task_id": task_id,
                                    "expected_revision": rev,
                                    "command_id": format!("accept-{task_id}"),
                                    "response": "accept",
                                    "wait": false,
                                }),
                            )
                            .await;
                    }
                }
            }
            let st = c
                .call("workflow.status", json!({"workflow_id": workflow_id}))
                .await
                .unwrap();
            if st["status"] != "running" {
                break st;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    let br = c
        .call("brain.run.status", json!({"run_id": "run-1"}))
        .await
        .unwrap();
    assert_eq!(
        wf_done["outputs"]["cloud_review"]["verdict"],
        "approve",
        "brain run did not finish through review:\nwf={wf_done}\nbrain={br}\nreports={:?}",
        mock.receipts()
    );

    // Read `workflow.timing` before shutting down to assert the timing reader surfaces the
    // exact same canonical roles and `brain_role` values with no role mismatch flags.
    let timing = c
        .call("workflow.timing", json!({"workflow_id": workflow_id}))
        .await
        .unwrap();

    let events = read_all_events(&home).await;
    d.shutdown().await;

    let of = |ty: &str| -> Vec<&Value> {
        events
            .iter()
            .filter(|e| e.event_type.as_str() == ty)
            .map(|e| &e.payload)
            .collect()
    };

    let resolved = of(tamma_providers::events::ROLE_RESOLVED);
    let costs = of(tamma_providers::events::TURN_USAGE_RECORDED);
    let sessions = of(act::SESSION_STARTED);
    let inputs = of(tamma_workflows::inputs::EVENT);
    let stepped = of("DEVRUN.RUN.STEPPED");
    let audits = of(tamma_decide::decision::DECISION_MADE_EVENT);

    // 1. Check every Brain `desktop-coding` stage across ALL role-bearing events.
    //    `design` specifically proves the s3 bug is fixed: `role` is `"architect"` everywhere
    //    (matching `acct-architect`), never `"developer"` and never `"planner"`; `"planner"`
    //    stays only in `brainRole` and `"design"` in `stage`.
    let expected_coding = [
        (coding::DESIGN, "architect", "acct-architect", "planner"),
        (coding::RED, "developer", "acct-developer", "tester"),
        (coding::GREEN, "developer", "acct-developer", "implementer"),
        (
            coding::REFACTOR,
            "developer",
            "acct-developer",
            "implementer",
        ),
        (coding::VERIFY, "architect", "acct-architect", "tester"),
        (
            coding::SELF_REVIEW,
            "architect",
            "acct-architect",
            "implementer",
        ),
    ];

    for (stage, expected_role, expected_acct, expected_brain_role) in expected_coding {
        let r = resolved
            .iter()
            .find(|e| e["stage"] == stage)
            .unwrap_or_else(|| {
                panic!("missing PROVIDER_RUN.ROLE.RESOLVED for {stage}: {resolved:#?}")
            });
        assert_eq!(r["role"], expected_role, "ROLE.RESOLVED {stage}: {r}");
        assert_eq!(
            r["accountId"], expected_acct,
            "ROLE.RESOLVED account {stage}: {r}"
        );
        assert_eq!(
            r["brainRole"], expected_brain_role,
            "ROLE.RESOLVED brainRole {stage}: {r}"
        );
        assert!(
            r.get("workRole").is_none(),
            "no conflicting workRole on {stage}: {r}"
        );
        assert!(
            r.get("routingRole").is_none(),
            "no conflicting routingRole on {stage}: {r}"
        );

        let cost = costs
            .iter()
            .find(|e| e["stage"] == stage)
            .unwrap_or_else(|| panic!("missing COST.TURN.RECORDED for {stage}: {costs:#?}"));
        assert_eq!(
            cost["role"], expected_role,
            "COST.TURN.RECORDED {stage}: {cost}"
        );
        assert_eq!(
            cost["account_id"], expected_acct,
            "COST.TURN.RECORDED account {stage}: {cost}"
        );
        assert_eq!(
            cost["brainRole"], expected_brain_role,
            "COST.TURN.RECORDED brainRole {stage}: {cost}"
        );
        assert!(
            cost.get("work_role").is_none(),
            "no conflicting work_role on {stage}: {cost}"
        );
        assert!(
            cost.get("routing_role").is_none(),
            "no conflicting routing_role on {stage}: {cost}"
        );

        let sess = sessions
            .iter()
            .find(|e| e["stage"] == stage)
            .unwrap_or_else(|| panic!("missing ACT.SESSION.STARTED for {stage}: {sessions:#?}"));
        assert_eq!(
            sess["role"], expected_role,
            "ACT.SESSION.STARTED {stage}: {sess}"
        );
        assert_eq!(
            sess["brainRole"], expected_brain_role,
            "ACT.SESSION.STARTED brainRole {stage}: {sess}"
        );

        let inp = inputs
            .iter()
            .find(|e| e["stage_id"] == stage)
            .unwrap_or_else(|| panic!("missing WORKFLOW.INPUTS.RECORDED for {stage}: {inputs:#?}"));
        assert_eq!(
            inp["role"], expected_role,
            "WORKFLOW.INPUTS.RECORDED {stage}: {inp}"
        );
        assert_eq!(
            inp["brainRole"], expected_brain_role,
            "WORKFLOW.INPUTS.RECORDED brainRole {stage}: {inp}"
        );
        assert_eq!(
            inp["live_turn_id"], cost["live_turn_id"],
            "WORKFLOW.INPUTS.RECORDED and COST.TURN.RECORDED must share live_turn_id on {stage}"
        );

        // `design` is the initial spawned step (`DEVRUN.RUN.STARTED`), while every subsequent
        // step emits `DEVRUN.RUN.STEPPED`.
        if stage != coding::DESIGN {
            let st = stepped
                .iter()
                .find(|e| e["stage"] == stage)
                .unwrap_or_else(|| panic!("missing DEVRUN.RUN.STEPPED for {stage}: {stepped:#?}"));
            assert_eq!(
                st["role"], expected_role,
                "DEVRUN.RUN.STEPPED {stage}: {st}"
            );
            assert_eq!(
                st["brainRole"], expected_brain_role,
                "DEVRUN.RUN.STEPPED brainRole {stage}: {st}"
            );
        }
    }

    // 2. `DECISION.AUDIT.MADE` on `design` carries `role == "architect"` (never `"developer"` and
    //    never `"planner"`), `brainRole == "planner"`, and `stage == "design"`.
    let design_audit = audits
        .iter()
        .find(|e| e.pointer("/routing/askedBy/stage") == Some(&json!(coding::DESIGN)))
        .unwrap_or_else(|| panic!("missing DECISION.AUDIT.MADE for design: {audits:#?}"));
    assert_eq!(
        design_audit.pointer("/routing/askedBy/role"),
        Some(&json!("architect")),
        "DECISION.AUDIT.MADE askedBy.role: {design_audit}"
    );
    assert_eq!(
        design_audit.pointer("/routing/askedBy/brainRole"),
        Some(&json!("planner")),
        "DECISION.AUDIT.MADE askedBy.brainRole: {design_audit}"
    );

    // 3. Check the parent Brain `plan` (`planner` -> `architect`) and `review` (`reviewer` ->
    //    `reviewer`) turns across all role-bearing events.
    for (stage, expected_role, expected_acct, expected_brain_role) in [
        ("plan", "architect", "acct-architect", "planner"),
        ("review", "reviewer", "acct-reviewer", "reviewer"),
    ] {
        let r = resolved
            .iter()
            .find(|e| e["stage"] == stage)
            .unwrap_or_else(|| panic!("missing {stage} PROVIDER_RUN.ROLE.RESOLVED: {resolved:#?}"));
        assert_eq!(r["role"], expected_role, "ROLE.RESOLVED {stage}: {r}");
        assert_eq!(r["accountId"], expected_acct, "ROLE.RESOLVED {stage}: {r}");
        assert_eq!(
            r["brainRole"], expected_brain_role,
            "ROLE.RESOLVED brainRole {stage}: {r}"
        );
        assert!(r.get("workRole").is_none(), "{r}");
        assert!(r.get("routingRole").is_none(), "{r}");

        let cost = costs
            .iter()
            .find(|e| e["stage"] == stage)
            .unwrap_or_else(|| panic!("missing {stage} COST.TURN.RECORDED: {costs:#?}"));
        assert_eq!(
            cost["role"], expected_role,
            "COST.TURN.RECORDED {stage}: {cost}"
        );
        assert_eq!(cost["account_id"], expected_acct, "{cost}");
        assert_eq!(cost["brainRole"], expected_brain_role, "{cost}");
        assert!(cost.get("work_role").is_none(), "{cost}");
        assert!(cost.get("routing_role").is_none(), "{cost}");

        if let Some(sess) = sessions.iter().find(|e| e["stage"] == stage) {
            assert_eq!(
                sess["role"], expected_role,
                "ACT.SESSION.STARTED {stage}: {sess}"
            );
            assert_eq!(sess["brainRole"], expected_brain_role, "{sess}");
        }

        let inp = inputs
            .iter()
            .find(|e| e["stage_id"] == stage)
            .unwrap_or_else(|| panic!("missing {stage} WORKFLOW.INPUTS.RECORDED: {inputs:#?}"));
        assert_eq!(
            inp["role"], expected_role,
            "WORKFLOW.INPUTS.RECORDED {stage}: {inp}"
        );
        assert_eq!(inp["brainRole"], expected_brain_role, "{inp}");
        assert_eq!(
            inp["live_turn_id"], cost["live_turn_id"],
            "WORKFLOW.INPUTS.RECORDED and COST.TURN.RECORDED must share live_turn_id on {stage}"
        );
    }

    // 4. Verify `workflow.timing` surfaces the exact same role & brain_role for every turn with
    //    no role mismatch flags.
    let timing_turns = timing["turns"].as_array().expect("timing turns array");
    assert_eq!(
        timing_turns.len(),
        8,
        "plan + 6 coding stages + review: {timing_turns:#?}"
    );
    for (stage, expected_role, expected_acct, expected_brain_role) in [
        ("plan", "architect", "acct-architect", "planner"),
        (coding::DESIGN, "architect", "acct-architect", "planner"),
        (coding::RED, "developer", "acct-developer", "tester"),
        (coding::GREEN, "developer", "acct-developer", "implementer"),
        (
            coding::REFACTOR,
            "developer",
            "acct-developer",
            "implementer",
        ),
        (coding::VERIFY, "architect", "acct-architect", "tester"),
        (
            coding::SELF_REVIEW,
            "architect",
            "acct-architect",
            "implementer",
        ),
        ("review", "reviewer", "acct-reviewer", "reviewer"),
    ] {
        let prefix = format!("{stage}-");
        let t = timing_turns
            .iter()
            .find(|t| {
                t["step"]
                    .as_str()
                    .is_some_and(|s| s == stage || s.starts_with(&prefix))
            })
            .unwrap_or_else(|| panic!("missing timing turn for {stage}: {timing_turns:#?}"));
        assert_eq!(t["role"], expected_role, "timing role {stage}: {t}");
        assert_eq!(
            t["inputs_role"], expected_role,
            "timing inputs_role {stage}: {t}"
        );
        assert_eq!(
            t["brain_role"], expected_brain_role,
            "timing brain_role {stage}: {t}"
        );
        assert_eq!(t["account"], expected_acct, "timing account {stage}: {t}");
        assert!(
            t["work_role"].is_null(),
            "no work_role on fresh turn {stage}: {t}"
        );
        assert!(
            t["routing_role"].is_null(),
            "no routing_role on fresh turn {stage}: {t}"
        );
        assert!(t["role_flag"].is_null(), "no role_flag on {stage}: {t}");
    }
}
