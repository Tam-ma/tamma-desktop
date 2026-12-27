//! End-to-end integration tests for Tamma's completion decision (`WORKFLOW.COMPLETION.CHECKED`),
//! shared `DecisionModule` (`DecisionKind::Completion`) governance, per-project Tamma ownership,
//! abstract-only Jev inputs, and standalone Tamma AI runs.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use common::{git, Harness};
use serde_json::{json, Value};
use tamma_decide::{Answer, DecisionEngine, DecisionPoint, DecisionState, Evaluation};
use tamma_workflows::decision::DECISION_MADE_EVENT;
use tamma_workflows::documents::DocumentTypeKey as K;
use tamma_workflows::ports::{
    ChatModel, ChatReply, ChatRequest, EffectRequest, Forge, ImplementPhase, PortError, Scripted,
    ToolCall,
};
use tamma_workflows::{WorkflowEvent, Workflows};

const SECRET_CANARY: &str = "CANARY_COMPLETION_SECRET_ASK_991";

/// Minimal local-merge forge that performs a real `git merge --ff-only` into the base branch,
/// matching `workflow_forge.rs` in local-only mode.
#[derive(Debug)]
struct LocalMergeForge(Arc<tamma_git::Workspace>);

impl Forge for LocalMergeForge {
    fn skip(&self, req: &EffectRequest) -> Result<Option<Value>, PortError> {
        if matches!(
            req.action_key.as_str(),
            "effect:git.push" | "effect:forge.pr.create"
        ) {
            return Ok(Some(json!({
                "mode": "local",
                "skipped": req.action_key,
                "reason": "skipped — no remote",
            })));
        }
        Ok(None)
    }

    fn reconcile(&self, _effect_key: &str) -> Option<Value> {
        None
    }

    fn try_has_remote(&self, _repo: &std::path::Path) -> Result<bool, PortError> {
        Ok(false)
    }

    fn perform(&self, req: &EffectRequest) -> Result<Value, PortError> {
        assert!(
            matches!(
                req.action_key.as_str(),
                "effect:forge.pr.merge" | "effect:git.merge.base"
            ),
            "unexpected action_key {}",
            req.action_key
        );
        let repo = req.repo_path.as_deref().unwrap();
        let head = req.head.as_deref().unwrap();
        let tree = git(repo, &["rev-parse", &format!("{head}^{{tree}}")]);
        self.0
            .materialize_commit(req.worktree_id.as_deref().unwrap(), head, &tree)
            .unwrap();
        let base = req
            .base_branch
            .as_deref()
            .unwrap_or("refs/heads/main")
            .trim_start_matches("refs/heads/");
        git(repo, &["merge", "--ff-only", head]);
        Ok(json!({
            "mode": "local",
            "merged": true,
            "base": base,
            "head": head,
        }))
    }
}

/// Capturing Jev test engine that verifies it ONLY sees abstract `DecisionState::Module`
/// metadata (never concrete briefs, diffs, or secrets) and returns a scripted answer.
#[derive(Debug)]
struct CapturingJev {
    escalate: bool,
    choice: String,
    seen: Mutex<Vec<String>>,
}

impl CapturingJev {
    fn new(escalate: bool, choice: &str) -> Arc<Self> {
        Arc::new(Self {
            escalate,
            choice: choice.to_owned(),
            seen: Mutex::new(Vec::new()),
        })
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

impl DecisionEngine for CapturingJev {
    fn decision_module_act_enabled(&self) -> bool {
        true
    }

    fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation {
        let serialized = serde_json::to_string(state).unwrap();
        self.seen.lock().unwrap().push(serialized);
        let mut answers = BTreeMap::new();
        answers.insert(
            "escalate".into(),
            Answer::Choice {
                choice: if self.escalate {
                    "escalate".into()
                } else {
                    "proceed".into()
                },
                confidence: 0.95,
                probabilities: BTreeMap::from([(
                    if self.escalate {
                        "escalate".into()
                    } else {
                        "proceed".into()
                    },
                    0.95,
                )]),
            },
        );
        answers.insert(
            "choice".into(),
            Answer::Choice {
                choice: self.choice.clone(),
                confidence: 0.95,
                probabilities: BTreeMap::from([(self.choice.clone(), 0.95)]),
            },
        );
        Evaluation {
            point_id: point.id.clone(),
            inputs_hash: "fake".into(),
            answers,
            option_order: BTreeMap::new(),
            chosen_action: if self.escalate {
                "escalate".into()
            } else {
                self.choice.clone()
            },
            engine: "jev".into(),
            fallback_reason: None,
            model: Some("jev-test".into()),
            latency_ms: 5,
            input_tokens: 20,
            output_tokens: None,
            cost_usd: 0.0,
        }
    }
}

/// Completion-aware test chat model that parses the supplied `Evidence:\n{...}` JSON and
/// returns one group per source in order, with configurable landing_goal, missing item, or
/// unfinished plan task.
#[derive(Debug)]
struct CompletionChat {
    landing_goal: String,
    missing_item: Option<String>,
    fail_task_index: Option<usize>,
}

impl CompletionChat {
    fn all_done() -> Arc<Self> {
        Arc::new(Self {
            landing_goal: "local_merge".into(),
            missing_item: None,
            fail_task_index: None,
        })
    }
}

impl ChatModel for CompletionChat {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        let (_, raw) = req
            .prompt
            .split_once("Evidence:\n")
            .ok_or_else(|| PortError::fatal("missing Evidence payload"))?;
        let ev: Value = serde_json::from_str(raw).unwrap();
        // The check before merge: this test is about the completion check after it, so
        // every asked item reads as done here.
        if ev.get("change_diff").is_some() {
            let groups: Vec<Value> = ev["sources"]
                .as_array()
                .unwrap()
                .iter()
                .map(|_| json!([{"text": "Requested change", "done": true}]))
                .collect();
            return Ok(ChatReply {
                models: Default::default(),
                text: json!({"sources": groups}).to_string(),
                tool_calls: vec![],
                provider_instance_id: None,
                output_tokens: 1,
            });
        }
        let sources = ev["sources"].as_array().unwrap();
        let mut groups: Vec<Vec<Value>> = sources
            .iter()
            .enumerate()
            .map(|(idx, s)| {
                let text = s.as_str().unwrap_or("User requirement");
                let mut items = vec![json!({"text": text, "done": true})];
                if idx == 0 {
                    if let Some(missing) = &self.missing_item {
                        items.push(json!({"text": missing, "done": false}));
                    }
                }
                items
            })
            .collect();
        if groups.is_empty() {
            groups.push(vec![json!({"text": "Request", "done": true})]);
        }
        let task_count = ev["plan_tasks"].as_array().map_or(0, Vec::len);
        let tasks: Vec<bool> = (0..task_count)
            .map(|i| self.fail_task_index != Some(i))
            .collect();
        Ok(ChatReply {
            models: Default::default(),
            text: json!({
                "landing_goal": self.landing_goal,
                "sources": groups,
                "tasks": tasks,
            })
            .to_string(),
            tool_calls: vec![],
            provider_instance_id: Some("tamma-chat".into()),
            output_tokens: 32,
        })
    }
}

fn open_with_local_forge(
    h: &Harness,
    decisions: Option<Arc<dyn DecisionEngine>>,
    chat: Option<Arc<dyn ChatModel>>,
) -> Workflows {
    let mut cfg = h.config();
    if let Some(workspace) = &h.workspace {
        cfg.ports.forge = Arc::new(LocalMergeForge(workspace.clone()));
    }
    if let Some(d) = decisions {
        cfg.ports.decisions = d;
    }
    if let Some(c) = chat {
        cfg.ports.chat = c;
    }
    let events = h.events.clone();
    common::open_after_tutorial(
        cfg,
        Arc::new(move |e: &WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap()
}

/// Accepts the plan card a run below plan acceptance's level (45) waits on.
fn accept_the_plan(wf: &Workflows, id: &str) {
    let task = common::pending_task(wf, id);
    assert_eq!(task["title"], "Accept the plan", "{task}");
    common::respond(wf, &task, "accept", json!({}));
}

/// Confirms the merge a run below its level waits on.
fn accept_the_merge(wf: &Workflows, id: &str) {
    let task = common::pending_task(wf, id);
    assert_eq!(task["kind"], "action", "{task}");
    common::respond(wf, &task, "accept", json!({}));
}

fn start_local_adl(wf: &Workflows, repo: &Path, project_id: &str, brief: &str) -> Value {
    wf.set_project_config(Arc::new(|_| {
        Ok(json!({
            "test_command": ["cargo", "test"],
            "confirmed_commands": [["cargo", "test"]],
        }))
    }));
    wf.workflow_start(
        json!({
            "definition_id": "adl.issue-to-pr",
            "issue_id": "ISSUE-COMP-1",
            "project_id": project_id,
            "repo_path": repo.to_string_lossy(),
            "brief": brief,
            "test_command": ["cargo", "test"],
        }),
        "local:test",
    )
    .unwrap()
}

/// A run that went through all its stages ends `completed` only when its completion check
/// verified it all done; otherwise it is held as not done, waiting for the person.
fn assert_ended(s: &Value) {
    if s["completion_check"]["verdict"] == "all_done" {
        assert_eq!(s["status"], "completed", "{s}");
    } else {
        assert_eq!(s["status"], "escalated", "{s}");
        assert_eq!(s["escalation"]["code"], "not_done", "{s}");
        assert!(
            s["escalation"]["message"]
                .as_str()
                .is_some_and(|m| m.starts_with("Not done: ")),
            "{s}"
        );
    }
}

#[test]
fn all_preconditions_and_tamma_check_passing_produces_all_done_and_abstract_audit() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_local_forge(&h, None, Some(CompletionChat::all_done()));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    // The brief asks for a regression test: the change adds one, counted from its diff.
    h.implementer.on(
        ImplementPhase::Green,
        &[
            ("src/lib.rs", "pub fn ok() {}\n"),
            (
                "tests/pagination.rs",
                "#[test]\nfn pagination_regression() {\n    assert_eq!(1 + 1, 2);\n}\n",
            ),
        ],
    );
    // Red fails, Green passes, post-merge base test passes.
    h.runner.outcomes(&[false, true, true]);

    let status = start_local_adl(
        &wf,
        &repo,
        "shop",
        &format!("Fix pagination and add regression test ({SECRET_CANARY})."),
    );

    assert_ended(&status);
    let check = &status["completion_check"];
    assert_eq!(check["verdict"], "all_done", "{check}");
    assert_eq!(check["missing_items"], json!([]));
    assert!(check.get("next_step").is_none());
    assert!(check["decided_by"]
        .as_str()
        .is_some_and(|p| p.starts_with("orc:shop:")));
    assert!(check["summary"]
        .as_str()
        .is_some_and(|s| s.contains("Merged into main") && s.contains("1 of 1 check passing")));

    let checked_events = h.events_of(tamma_workflows::completion::EVENT);
    assert_eq!(checked_events.len(), 1);
    assert_eq!(checked_events[0]["verdict"], "all_done");

    // The completion check got the change, its checks, the reviews and the stage results
    // (ids and kinds only in the event).
    let inputs = h.events_of(tamma_workflows::inputs::EVENT);
    let completion = inputs
        .iter()
        .find(|e| e["stage_key"] == "completion")
        .expect("completion input set");
    let kinds: Vec<&str> = completion["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["kind"].as_str().unwrap())
        .collect();
    for want in [
        "request",
        "plan",
        "diff",
        "checks",
        "review_history",
        "stage_result",
    ] {
        assert!(
            kinds.contains(&want),
            "completion ran without {want}: {completion}"
        );
    }
    assert!(!completion.to_string().contains(SECRET_CANARY));

    // Shared DecisionModule audit event for DecisionKind::Completion must exist and leak NO canary.
    let audits = h.events_of(DECISION_MADE_EVENT);
    let comp_audit = audits
        .iter()
        .find(|a| a["decisionKind"] == "completion")
        .expect("completion audit event");
    assert_eq!(comp_audit["projectId"], "shop");
    assert_eq!(comp_audit["outcome"], "proceed");
    assert_eq!(comp_audit["choice"], "done");
    for a in &audits {
        let raw = serde_json::to_string(a).unwrap();
        assert!(
            !raw.contains(SECRET_CANARY),
            "secret/brief canary leaked into decision audit: {raw}"
        );
    }
}

#[test]
fn partially_delivered_ask_with_all_preconditions_passing_gives_no_stamp_and_lists_missing() {
    let (h, repo) = Harness::new().with_git();
    let chat = Arc::new(CompletionChat {
        landing_goal: "local_merge".into(),
        missing_item: Some("Keep the RangeError".into()),
        fail_task_index: None,
    });
    let wf = open_with_local_forge(&h, None, Some(chat));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.runner.outcomes(&[false, true, true]);

    let status = start_local_adl(&wf, &repo, "shop", "Fix pageCount and keep the RangeError.");

    assert_ended(&status);
    let check = &status["completion_check"];
    assert_eq!(check["verdict"], "not_finished", "{check}");
    let failed_ids: Vec<&str> = check["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["ok"] == false)
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert_eq!(failed_ids, vec!["ask_completed"], "{check}");
    assert_eq!(check["missing_items"], json!(["Keep the RangeError"]));
    assert_eq!(check["next_step"]["action"], "continue");
    assert_eq!(check["next_step"]["label"], "Continue");
}

#[derive(Debug)]
struct SortRequirementsChat;

impl ChatModel for SortRequirementsChat {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        let (instructions, raw) = req
            .prompt
            .split_once("Evidence:\n")
            .ok_or_else(|| PortError::fatal("missing Evidence payload"))?;
        let evidence: Value = serde_json::from_str(raw).unwrap();
        let sources = evidence["sources"].as_array().unwrap();
        assert_eq!(sources.len(), 4, "{sources:?}");
        assert_eq!(sources[0], "Add sort controls.");
        assert!(sources[1]
            .as_str()
            .unwrap()
            .starts_with("Approved requirements:"));
        let clarification: Value = serde_json::from_str(sources[2].as_str().unwrap()).unwrap();
        assert_eq!(
            clarification["answer"]["answers"][0]["answer"],
            "Use Sort A→Z and choose a data-testid."
        );
        let acceptance: Value = serde_json::from_str(sources[3].as_str().unwrap()).unwrap();
        assert_eq!(acceptance["answer"]["feedback"], "Keep the sort stable.");
        assert!(instructions.contains("supporting context"));
        assert!(instructions.contains("wording variations settled by the approved requirements"));
        CompletionChat::all_done().reply(req)
    }
}

#[test]
fn completion_uses_requirements_and_clarifications_without_gate_confirmations_or_retry_notes() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_local_forge(&h, None, Some(Arc::new(SortRequirementsChat)));
    wf.governance_dial_set(json!({"value": 0}), "local:test")
        .unwrap();
    h.implementer.on(
        ImplementPhase::Green,
        &[(
            "tests/sort.rs",
            "#[test]\nfn ac1_sort_labels() { assert_eq!(true, true); }\n",
        )],
    );
    h.runner.outcomes(&[false, true, true, true]);
    let started = start_local_adl(&wf, &repo, "shop", "Add sort controls.");
    let id = started["workflow_id"].as_str().unwrap();
    let db = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    db.execute_batch(
        "INSERT INTO requirements_runs (run_id, workflow_id, engine, project_id, thread_id,
            wire_thread_id, origin, status, phase, stage, waiting_for, max_rounds,
            started_at_ms, updated_at_ms)
         VALUES ('req-sort', 'adl.requirements', 'local', 'shop', 'orc:shop', 't', 'chat',
            'completed', 'done', 'approve', 'none', 3, 0, 0);
         INSERT INTO requirements_data (run_id, request, document)
         VALUES ('req-sort', 'sort', '## Acceptance criteria

         - AC-1: The Sort A to Z button has data-testid=sort-a-to-z.');",
    )
    .unwrap();
    db.execute(
        "UPDATE workflows SET params = json_set(params, '$.requirements', json(?2)) WHERE workflow_id = ?1",
        rusqlite::params![id, json!({"state": "accepted", "run_id": "req-sort", "engine": "local"}).to_string()],
    ).unwrap();
    for (gate, subject, response) in [
        (
            "clarification",
            "plan",
            json!({"decision": "accept", "answers": [
                {"questionId": "labels", "answer": "Use Sort A→Z and choose a data-testid."}
            ]}),
        ),
        (
            "test_command",
            "project",
            json!({"decision": "accept", "feedback": "npm test"}),
        ),
        (
            "acceptance",
            "approve",
            json!({"decision": "accept", "feedback": "  ", "answers": []}),
        ),
        ("user_escalation", "plan", json!({"decision": "accept"})),
        (
            "acceptance",
            "stable-sort",
            json!({"decision": "accept", "feedback": "Keep the sort stable."}),
        ),
        (
            "user_escalation",
            "not_done",
            json!({"decision": "request_revision", "feedback": "Please look again."}),
        ),
    ] {
        db.execute(
            "INSERT INTO bookmarks (bookmark_id, workflow_id, generation, gate, subject_id,
             subject_revision, attempt, request, response_schema, opened_at, closed_at, consumed_by, response)
             VALUES (?1, ?2, 0, ?3, ?4, 'seed', 1, '{}', 'seed', '2000', '2000', 'local:test', ?5)",
            rusqlite::params![format!("seed-{gate}-{subject}"), id, gate, subject, response.to_string()],
        ).unwrap();
    }
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    for _ in 0..8 {
        let task = common::pending_task(&wf, id);
        if task.is_null() || task["subject"]["kind"] == "not_done" {
            break;
        }
        common::respond(&wf, &task, "accept", json!({}));
    }
    let after = common::status(&wf, id);
    assert_eq!(after["completion_check"]["verdict"], "all_done", "{after}");
    assert!(failed_check_ids(&after["completion_check"]).is_empty());
}

#[derive(Debug)]
struct CompletionRepairChat {
    fail_task: bool,
    feedback: Option<&'static str>,
}

impl ChatModel for CompletionRepairChat {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        let (_, raw) = req
            .prompt
            .split_once("Evidence:\n")
            .ok_or_else(|| PortError::fatal("missing Evidence payload"))?;
        let ev: Value = serde_json::from_str(raw).unwrap();
        // The check before merge: this test is about the completion check after it, so
        // every asked item reads as done here.
        if ev.get("change_diff").is_some() {
            let groups: Vec<Value> = ev["sources"]
                .as_array()
                .unwrap()
                .iter()
                .map(|_| json!([{"text": "Requested change", "done": true}]))
                .collect();
            return Ok(ChatReply {
                models: Default::default(),
                text: json!({"sources": groups}).to_string(),
                tool_calls: vec![],
                provider_instance_id: None,
                output_tokens: 1,
            });
        }
        let evidence = ev;
        let diff = evidence["merged_diff"].as_str().unwrap();
        // The second check still sees the first change.
        assert!(diff.contains("pub fn page_count()"), "{diff}");
        let needs_repair = !diff.contains("pub fn range_error()");
        let sources = evidence["sources"].as_array().unwrap();
        let follow_up = self.feedback.filter(|_| !needs_repair);
        assert_eq!(
            sources.len(),
            1 + usize::from(follow_up.is_some()),
            "{sources:?}"
        );
        if let Some(note) = follow_up {
            assert_eq!(sources[1], note);
        }
        CompletionChat {
            landing_goal: "local_merge".into(),
            missing_item: (needs_repair && !self.fail_task).then(|| "Keep the RangeError".into()),
            fail_task_index: (needs_repair && self.fail_task).then_some(0),
        }
        .reply(req)
    }
}

#[test]
fn checking_again_repairs_landed_ask_and_task_gaps_even_without_feedback() {
    for (failed, feedback) in [
        ("ask_completed", Some("Keep the original error text.")),
        ("ask_completed", None),
        ("tasks", None),
    ] {
        let (h, repo) = Harness::new().with_git();
        let chat = Arc::new(CompletionRepairChat {
            fail_task: failed == "tasks",
            feedback,
        });
        let wf = open_with_local_forge(&h, None, Some(chat));
        wf.governance_dial_set(json!({"value": 100}), "local:test")
            .unwrap();
        h.implementer.set_route("original-author", "original-model");
        h.implementer.on(
            ImplementPhase::Green,
            &[
                ("src/lib.rs", "pub fn page_count() {}\n"),
                (
                    "tests/pages.rs",
                    "#[test]\nfn pagination() { assert_eq!(true, true); }\n",
                ),
            ],
        );
        h.implementer.on(
            ImplementPhase::Fix,
            &[("src/errors.rs", "pub fn range_error() {}\n")],
        );
        h.runner
            .outcomes(&[false, true, true, true, true, true, true]);
        let first = start_local_adl(
            &wf,
            &repo,
            "shop",
            "Fix pagination, add a regression test and keep the RangeError.",
        );
        assert_eq!(
            first["escalation"]["failed_checks"],
            json!([failed]),
            "{first}"
        );
        let id = first["workflow_id"].as_str().unwrap();
        let old_head = git(&repo, &["rev-parse", "HEAD"]);
        h.implementer.set_route("repair-author", "repair-model");
        let task = common::pending_task(&wf, id);
        let response = common::respond(
            &wf,
            &task,
            "request_revision",
            json!({"feedback": feedback}),
        );
        let after = common::status(&wf, id);
        assert_eq!(response["workflow"]["status"], "completed", "{after}");
        assert_eq!(after["completion_check"]["verdict"], "all_done", "{after}");
        assert_eq!(git(&repo, &["rev-parse", "HEAD^"]), old_head);
        let calls = h.implementer.calls();
        assert_eq!(
            calls.iter().map(|c| c.phase).collect::<Vec<_>>(),
            [
                ImplementPhase::Red,
                ImplementPhase::Green,
                ImplementPhase::Fix
            ]
        );
        assert_ne!(calls[1].worktree_path, calls[2].worktree_path);
        let diagnosis = calls[2].diagnosis.as_ref().unwrap();
        assert!(
            diagnosis["issues"][0]["description"]
                .as_str()
                .unwrap()
                .contains(if failed == "tasks" {
                    "Plan tasks not finished: P1 Mutex."
                } else {
                    "RangeError"
                }),
            "{diagnosis}"
        );
        assert_eq!(diagnosis["personFeedback"].as_str(), feedback);
        let reviews: Vec<_> = h
            .agent
            .calls()
            .into_iter()
            .filter(|call| call.stage_id.as_deref() == Some("diff_review"))
            .collect();
        assert_eq!(reviews.len(), 2, "{reviews:?}");
        let original = &reviews[0];
        assert_eq!(original.review_authors, ["original-author"]);
        assert_eq!(original.review_author_models, ["original-model"]);
        let repair = &reviews[1];
        assert_eq!(repair.review_authors, ["repair-author", "original-author"]);
        assert_eq!(
            repair.review_author_models,
            ["repair-model", "original-model"]
        );
        let stages: Vec<_> = h
            .events_of("WORKFLOW.STAGE.COMPLETED")
            .into_iter()
            .filter(|event| event["generation"] == after["generation"])
            .map(|event| event["stage_id"].as_str().unwrap().to_owned())
            .collect();
        assert!(stages.starts_with(&["implement".into()]), "{stages:?}");
        assert!(
            stages.iter().any(|stage| stage == "diff_review"),
            "{stages:?}"
        );
        assert_eq!(stages.last().map(String::as_str), Some("merge"));
    }
}

#[test]
fn base_branch_test_failure_after_merge_blocks_done_with_rerun_tests_button() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_local_forge(&h, None, Some(CompletionChat::all_done()));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    // Red fails, Green passes in worktree, the pre-merge check passes on the head, then the
    // post-merge base test FAILS.
    h.runner.outcomes(&[false, true, true, false]);

    let status = start_local_adl(&wf, &repo, "shop", "Fix pageCount.");
    assert_ended(&status);
    let check = &status["completion_check"];
    assert_eq!(check["verdict"], "not_finished", "{check}");
    assert_eq!(check["next_step"]["action"], "rerun_tests");
    assert_eq!(check["next_step"]["label"], "Re-run tests");
}

#[test]
fn unaddressed_review_comment_blocks_done_with_singular_button_label() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_local_forge(&h, None, Some(CompletionChat::all_done()));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.runner.outcomes(&[false, true, true]);
    // The diff review approves but leaves one major issue unanswered.
    h.agent.push(
        K::Review,
        Scripted::Review {
            verdict: "approve".into(),
            issues: vec![],
        },
    );
    h.agent.push(
        K::Review,
        Scripted::Review {
            verdict: "approve".into(),
            issues: vec![json!({
                "id": "note-1",
                "severity": "major",
                "category": "style",
                "description": "Rename temporary variable.",
                "proposedAction": "Use a clearer name."
            })],
        },
    );

    let status = start_local_adl(&wf, &repo, "shop", "Fix pageCount.");
    assert_ended(&status);
    let check = &status["completion_check"];
    assert_eq!(check["verdict"], "not_finished", "{check}");
    assert_eq!(check["summary"], "1 review comment still needs a response.");
    assert_eq!(check["next_step"]["action"], "address_review");
    assert_eq!(check["next_step"]["label"], "Address 1 review comment");
}

#[test]
fn unfinished_plan_task_and_mismatched_landing_goal_each_block_done() {
    // 1. Unfinished plan task.
    let (h, repo) = Harness::new().with_git();
    let chat1 = Arc::new(CompletionChat {
        landing_goal: "local_merge".into(),
        missing_item: None,
        fail_task_index: Some(1),
    });
    let wf = open_with_local_forge(&h, None, Some(chat1));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.runner.outcomes(&[false, true, true]);
    let status = start_local_adl(&wf, &repo, "shop", "Fix pageCount.");
    assert_ended(&status);
    assert!(status["completion_check"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["id"] == "tasks" && c["ok"] == false));

    // 2. User asked for a PR, but only a local merge happened.
    let (h2, repo2) = Harness::new().with_git();
    let chat2 = Arc::new(CompletionChat {
        landing_goal: "pr_open".into(),
        missing_item: None,
        fail_task_index: None,
    });
    let wf2 = open_with_local_forge(&h2, None, Some(chat2));
    wf2.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h2.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h2.runner.outcomes(&[false, true, true]);
    let status2 = start_local_adl(&wf2, &repo2, "shop", "Open a PR for pageCount.");
    assert_ended(&status2);
    assert!(status2["completion_check"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["id"] == "landed" && c["ok"] == false));
}

#[test]
fn jev_only_sees_abstract_inputs_and_can_only_tighten_completion() {
    // 1. All checks pass -> acting Jev sees abstract state only and tightens `done` -> `not_finished`.
    let (h, repo) = Harness::new().with_git();
    let jev = CapturingJev::new(false, "not_finished");
    let wf = open_with_local_forge(&h, Some(jev.clone()), Some(CompletionChat::all_done()));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.runner.outcomes(&[false, true, true]);

    let status = start_local_adl(&wf, &repo, "shop", &format!("Fix bug ({SECRET_CANARY})"));
    assert_ended(&status);
    assert_eq!(status["completion_check"]["verdict"], "not_finished");
    let seen = jev.seen();
    assert!(!seen.is_empty(), "Jev should have evaluated completion");
    for wire in &seen {
        assert!(
            !wire.contains(SECRET_CANARY),
            "Jev must never see concrete brief/secret text: {wire}"
        );
    }

    // 2. When a check fails, acting Jev attempting to choose `done` cannot override `not_finished`.
    let (h2, repo2) = Harness::new().with_git();
    let jev_looser = CapturingJev::new(false, "done");
    let wf2 = open_with_local_forge(&h2, Some(jev_looser), Some(CompletionChat::all_done()));
    wf2.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h2.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    // The pre-merge check passes; the post-merge one fails.
    h2.runner.outcomes(&[false, true, true, false]);
    let status2 = start_local_adl(&wf2, &repo2, "shop", "Fix bug");
    assert_ended(&status2);
    assert_eq!(status2["completion_check"]["verdict"], "not_finished");
}

#[test]
fn standalone_tamma_ai_runs_are_checked_locally_even_when_the_server_says_completed() {
    let h = Harness::new();
    let wf = h.open();
    // The server marking a standalone run completed is not evidence: with no project folder
    // holding the run's work, Tamma has nothing to check, so the run is not done.
    let completed = wf
        .standalone_completion("run-completed-1", "completed", None)
        .unwrap()
        .expect("a server-completed standalone run is checked too");
    assert_eq!(completed["verdict"], "not_finished");
    let failed: Vec<&str> = completed["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["ok"] != true)
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert_eq!(failed, ["tests_on_head"], "{completed}");
    assert_eq!(
        wf.recorded_brain_completion("run-completed-1").unwrap(),
        Some(completed.clone())
    );
    let not_done = h.events_of("WORKFLOW.RUN.NOT_DONE");
    assert_eq!(not_done.len(), 1, "{not_done:?}");
    assert_eq!(not_done[0]["workflow_id"], "brain-run-completed-1");
    assert_eq!(not_done[0]["server_status"], "completed");
    // A standalone Tamma AI run has no workflow row: something called it directly.
    assert_eq!(not_done[0]["origin"], "direct");
    assert_eq!(
        h.events_of(tamma_workflows::completion::EVENT)[0]["origin"],
        "direct"
    );
    assert_eq!(not_done[0]["failed_checks"], json!(failed));
    assert_eq!(
        not_done[0]["message"],
        format!("Not done: {}", failed.join(", "))
    );
    // Checking again returns the same verdict and emits nothing new.
    assert_eq!(
        wf.standalone_completion("run-completed-1", "completed", None)
            .unwrap(),
        Some(completed)
    );
    assert_eq!(h.events_of("WORKFLOW.RUN.NOT_DONE").len(), 1);

    let check = wf
        .standalone_completion("run-remote-1", "failed", None)
        .unwrap()
        .expect("failed standalone run should record a completion check");
    assert_eq!(check["workflow_id"], "brain-run-remote-1");
    assert_eq!(check["verdict"], "not_finished");
    assert!(check["audit_id"].as_str().is_some());
    // A run that did not complete is failed, not "not done": no not-done event.
    assert_eq!(h.events_of("WORKFLOW.RUN.NOT_DONE").len(), 1);

    let recorded = wf.recorded_brain_completion("run-remote-1").unwrap();
    assert_eq!(recorded, Some(check));

    let audits = h.events_of(DECISION_MADE_EVENT);
    assert!(audits
        .iter()
        .any(|a| a["decisionKind"] == "completion" && a["runId"] == "brain-run-remote-1"));
}

/// A standalone run's work in the project folder is done only when the project's confirmed
/// commands pass on it there; a command whose file the run changed waits for a person.
#[test]
fn a_standalone_run_is_done_only_when_the_confirmed_commands_pass_on_its_work() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let config = |test: Value| {
        Arc::new(move |_: &Path| {
            Ok(json!({"test_command": test.clone(), "confirmed_commands": [["node", "check.js"]]}))
        })
    };
    // No confirmed test command: nothing to verify.
    wf.set_project_config(config(json!(["node", "other.js"])));
    let none = wf
        .standalone_completion("run-a", "completed", Some(&repo))
        .unwrap()
        .unwrap();
    assert_eq!(none["verdict"], "not_finished", "{none}");
    assert!(none.to_string().contains("Nothing to verify"), "{none}");

    // The run's work passes the confirmed command: done, and no not-done event.
    wf.set_project_config(config(json!(["node", "check.js"])));
    std::fs::write(repo.join("feature.txt"), "work\n").unwrap();
    h.runner.outcomes(&[true]);
    let done = wf
        .standalone_completion("run-b", "completed", Some(&repo))
        .unwrap()
        .unwrap();
    assert_eq!(done["verdict"], "all_done", "{done}");
    assert_eq!(h.runner.calls().last().unwrap().0, repo);
    let not_done = h.events_of("WORKFLOW.RUN.NOT_DONE");
    assert!(
        not_done.iter().all(|e| e["run_id"] != "run-b"),
        "{not_done:?}"
    );

    // It fails there: not done.
    h.runner.outcomes(&[false]);
    let failing = wf
        .standalone_completion("run-c", "completed", Some(&repo))
        .unwrap()
        .unwrap();
    assert_eq!(failing["verdict"], "not_finished", "{failing}");
    assert!(h
        .events_of("WORKFLOW.RUN.NOT_DONE")
        .iter()
        .any(|e| e["run_id"] == "run-c" && e["failed_checks"] == json!(["tests_on_head"])));

    // The run edited the check script itself: not run, waits for a person.
    std::fs::write(repo.join("check.js"), "process.exit(0)\n").unwrap();
    let calls = h.runner.calls().len();
    let edited = wf
        .standalone_completion("run-d", "completed", Some(&repo))
        .unwrap()
        .unwrap();
    assert_eq!(edited["verdict"], "not_finished", "{edited}");
    assert_eq!(h.runner.calls().len(), calls, "the edited check is not run");
    // Nothing local leaks into the events: no folder path.
    let path = repo.to_string_lossy().into_owned();
    assert!(h
        .events_of("WORKFLOW.RUN.NOT_DONE")
        .iter()
        .chain(h.events_of("WORKFLOW.COMPLETION.CHECKED").iter())
        .all(|e| !e.to_string().contains(&path)));
}

#[derive(Debug)]
struct RawChat {
    reply: std::result::Result<String, String>,
}

impl ChatModel for RawChat {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        // These tests exercise the post-merge completion check; let the pre-merge check pass so
        // the run reaches the post-merge check where `self.reply` is evaluated.
        if let Some((_, raw)) = req.prompt.split_once("Evidence:\n") {
            if let Ok(ev) = serde_json::from_str::<Value>(raw) {
                if ev.get("change_diff").is_some() {
                    let groups: Vec<Value> = ev["sources"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|_| json!([{"text": "Requested change", "done": true}]))
                        .collect();
                    return Ok(ChatReply {
                        models: Default::default(),
                        text: json!({"sources": groups}).to_string(),
                        tool_calls: vec![],
                        provider_instance_id: Some("tamma-chat".into()),
                        output_tokens: 1,
                    });
                }
            }
        }
        match &self.reply {
            Ok(text) => Ok(ChatReply {
                models: Default::default(),
                text: text.clone(),
                tool_calls: vec![],
                provider_instance_id: Some("tamma-chat".into()),
                output_tokens: 4,
            }),
            Err(msg) => Err(PortError::fatal(msg.clone())),
        }
    }
}

#[test]
fn malformed_and_failing_chat_replies_fail_closed_without_stamp() {
    for reply in [
        Ok("Looks good to me!".to_owned()),
        Ok(String::new()),
        Err("provider offline".to_owned()),
    ] {
        let (h, repo) = Harness::new().with_git();
        let wf = open_with_local_forge(&h, None, Some(Arc::new(RawChat { reply })));
        wf.governance_dial_set(json!({"value": 100}), "local:test")
            .unwrap();
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true]);
        let status = start_local_adl(&wf, &repo, "shop", "Fix pageCount.");
        assert_ended(&status);
        assert_eq!(status["completion_check"]["verdict"], "not_finished");
        assert!(status["completion_check"]["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "ask_completed" && c["ok"] == false));
    }
}

#[test]
fn read_only_plan_workflow_completes_and_earns_all_done_via_tamma() {
    let h = Harness::new();
    let wf = open_with_local_forge(&h, None, Some(CompletionChat::all_done()));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let status = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "shop",
                "brief": "Plan pagination fix."
            }),
            "local:test",
        )
        .unwrap();
    assert_ended(&status);
    let check = &status["completion_check"];
    assert_eq!(check["verdict"], "all_done", "{check}");
    assert_eq!(check["summary"], "Plan accepted");
    assert!(check["checks"]
        .as_array()
        .unwrap()
        .iter()
        .all(|c| c["ok"] == true));
}

#[test]
fn dirty_main_checkout_does_not_block_local_post_merge_verification() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_local_forge(&h, None, Some(CompletionChat::all_done()));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.runner.outcomes(&[false, true, true]);
    // Leave an untracked scratch file in the main working checkout.
    std::fs::write(repo.join("UNTRACKED_SCRATCH.txt"), "local notes\n").unwrap();

    let status = start_local_adl(&wf, &repo, "shop", "Fix pageCount.");
    assert_ended(&status);
    assert_eq!(
        status["completion_check"]["verdict"], "all_done",
        "{status}"
    );
    assert!(repo.join("UNTRACKED_SCRATCH.txt").exists());
}

#[derive(Debug)]
struct PrMergeForge {
    real_merge_commit: bool,
}

impl Forge for PrMergeForge {
    fn reconcile(&self, _effect_key: &str) -> Option<Value> {
        None
    }

    fn perform(&self, req: &EffectRequest) -> Result<Value, PortError> {
        let repo = req.repo_path.as_deref().unwrap();
        let head = req.head.as_deref().unwrap();
        let base = req
            .base_branch
            .as_deref()
            .unwrap_or("refs/heads/main")
            .trim_start_matches("refs/heads/");
        match req.action_key.as_str() {
            "effect:git.push" => Ok(json!({"mode": "github", "head": head})),
            "effect:forge.pr.create" => Ok(json!({
                "mode": "github",
                "pr": {
                    "number": 7,
                    "state": "open",
                    "merged": false,
                    "head_sha": head,
                    "base_ref": base,
                }
            })),
            "effect:forge.pr.merge" => {
                let merge_sha = if self.real_merge_commit {
                    git(repo, &["merge", "--no-ff", "--no-edit", head]);
                    git(repo, &["rev-parse", &format!("refs/heads/{base}")])
                } else {
                    "ffffffffffffffffffffffffffffffffffffffff".to_owned()
                };
                Ok(json!({
                    "mode": "github",
                    "merged": true,
                    "merge_sha": merge_sha,
                    "base": base,
                    "head": head,
                    "pr": {
                        "number": 7,
                        "state": "merged",
                        "merged": true,
                        "merge_sha": merge_sha,
                        "head_sha": head,
                        "base_ref": base,
                    }
                }))
            }
            other => Err(PortError::fatal(format!("unexpected action {other}"))),
        }
    }
}

#[test]
fn pr_mode_verifies_landed_merge_commit_and_fails_closed_when_unresolvable() {
    // 1. Real merge commit whose post-merge tests FAIL -> not_finished with Re-run tests.
    let (h, repo) = Harness::new().with_git();
    let mut cfg = h.config();
    cfg.ports.forge = Arc::new(PrMergeForge {
        real_merge_commit: true,
    });
    cfg.ports.chat = Arc::new(CompletionChat {
        landing_goal: "pr_merge".into(),
        missing_item: None,
        fail_task_index: None,
    });
    let events = h.events.clone();
    let wf = common::open_after_tutorial(
        cfg,
        Arc::new(move |e: &WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    // Red fails, Green passes on PR head, the pre-merge check passes on it, post-merge
    // verification on merge_sha FAILS.
    h.runner.outcomes(&[false, true, true, false]);
    let s1 = start_local_adl(&wf, &repo, "shop", "Merge a PR for pageCount.");
    assert_ended(&s1);
    assert_eq!(s1["completion_check"]["verdict"], "not_finished", "{s1}");
    assert_eq!(s1["completion_check"]["next_step"]["action"], "rerun_tests");
    assert!(s1["completion_check"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["id"] == "tests_on_base" && c["ok"] == false));
    let landed = git(&repo, &["rev-parse", "main"]);
    assert_ne!(s1["outputs"]["implement"]["head"], landed);
    let evidence_dir = wf
        .run_evidence(s1["workflow_id"].as_str().unwrap())
        .unwrap();
    let done: Value = serde_json::from_str(
        &std::fs::read_to_string(evidence_dir.join("done-evidence.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(done["revision"], landed);

    // 2. Unresolvable merge_sha -> fails closed (never falls back to PR head).
    let (h2, repo2) = Harness::new().with_git();
    let mut cfg2 = h2.config();
    cfg2.ports.forge = Arc::new(PrMergeForge {
        real_merge_commit: false,
    });
    cfg2.ports.chat = Arc::new(CompletionChat {
        landing_goal: "pr_merge".into(),
        missing_item: None,
        fail_task_index: None,
    });
    let events2 = h2.events.clone();
    let wf2 = common::open_after_tutorial(
        cfg2,
        Arc::new(move |e: &WorkflowEvent| {
            events2.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf2.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h2.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h2.runner.outcomes(&[false, true, true]);
    let s2 = start_local_adl(&wf2, &repo2, "shop", "Merge a PR for pageCount.");
    assert_ended(&s2);
    assert_eq!(s2["completion_check"]["verdict"], "not_finished", "{s2}");
    assert!(s2["completion_check"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["id"] == "tests_on_base" && c["ok"] == false));
}

/// GitHub forge whose base branch on `origin` gains someone else's commit (writing `file`)
/// once the pull request is open, before the merge.
#[derive(Debug)]
struct MovingBaseForge {
    other: std::path::PathBuf,
    file: &'static str,
    merges: Mutex<usize>,
}

impl Forge for MovingBaseForge {
    fn reconcile(&self, _effect_key: &str) -> Option<Value> {
        None
    }

    fn perform(&self, req: &EffectRequest) -> Result<Value, PortError> {
        let head = req.head.as_deref().unwrap();
        match req.action_key.as_str() {
            "effect:git.push" => Ok(json!({"mode": "github", "head": head})),
            "effect:forge.pr.create" => {
                git(&self.other, &["pull", "-q", "origin", "main"]);
                let path = self.other.join(self.file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, "someone else\n").unwrap();
                git(&self.other, &["add", "-A"]);
                git(
                    &self.other,
                    &["commit", "-q", "--no-verify", "-m", "other work"],
                );
                git(&self.other, &["push", "-q", "origin", "HEAD:main"]);
                Ok(
                    json!({"mode": "github", "pr": {"number": 7, "state": "open", "merged": false, "head_sha": head, "base_ref": "main"}}),
                )
            }
            "effect:forge.pr.merge" => {
                *self.merges.lock().unwrap() += 1;
                Err(PortError::fatal("the test stops at the merge"))
            }
            other => Err(PortError::fatal(format!("unexpected action {other}"))),
        }
    }
}

/// A run whose base branch moved while its pull request was open: `file` is what the other
/// commit writes. Returns the run, the merge calls and the runner's call count.
fn run_with_moving_base(file: &'static str, outcomes: &[bool]) -> (Value, usize, usize) {
    let (h, repo) = Harness::new().with_git();
    let origin = repo.parent().unwrap().join("origin.git");
    git(
        repo.parent().unwrap(),
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            origin.to_str().unwrap(),
        ],
    );
    git(
        &repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&repo, &["push", "-q", "origin", "main"]);
    let other = repo.parent().unwrap().join("other");
    git(
        repo.parent().unwrap(),
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    git(&other, &["config", "user.name", "Other"]);
    git(&other, &["config", "user.email", "other@example.invalid"]);
    git(&other, &["config", "commit.gpgsign", "false"]);
    let forge = Arc::new(MovingBaseForge {
        other,
        file,
        merges: Mutex::new(0),
    });
    let mut cfg = h.config();
    cfg.ports.forge = forge.clone();
    cfg.ports.chat = Arc::new(CompletionChat {
        landing_goal: "pr_merge".into(),
        missing_item: None,
        fail_task_index: None,
    });
    let events = h.events.clone();
    let wf = common::open_after_tutorial(
        cfg,
        Arc::new(move |e: &WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.runner.outcomes(outcomes);
    let s = start_local_adl(&wf, &repo, "shop", "Merge a PR for pageCount.");
    let merges = *forge.merges.lock().unwrap();
    (s, merges, h.runner.calls().len())
}

#[test]
fn a_base_that_moved_before_a_github_merge_is_checked_merged_with_the_change() {
    // Someone else's commit lands on main while the PR is open. The checks run again on the
    // change merged with it, and when they fail nothing is merged.
    let (s, merges, calls) = run_with_moving_base("NOTES.md", &[false, true, true, false]);
    assert_eq!(merges, 0, "{s}");
    assert_eq!(calls, 4, "the merged result was checked: {s}");
    assert_eq!(s["status"], "escalated", "{s}");
    assert_eq!(s["escalation"]["code"], "not_done", "{s}");
    let premerge = &s["outputs"]["premerge_check"];
    assert_eq!(premerge["passed"], false, "{s}");
    assert!(premerge["base"].is_string(), "{premerge}");
    assert_eq!(
        premerge["failed_checks"],
        json!(["tests_on_head"]),
        "{premerge}"
    );
    // Something was already pushed: no automatic fix round, straight to the person.
    assert!(s["outputs"]["fix_rounds"].is_null(), "{s}");

    // When the merged result passes, the merge goes ahead.
    let (s, merges, _) = run_with_moving_base("NOTES.md", &[false, true, true, true]);
    assert_eq!(merges, 1, "{s}");
    assert_eq!(s["outputs"]["premerge_check"]["passed"], true, "{s}");

    // When the two don't merge cleanly, the run waits for the person without merging.
    let (s, merges, calls) = run_with_moving_base("src/lib.rs", &[false, true, true]);
    assert_eq!(merges, 0, "{s}");
    assert_eq!(calls, 3, "{s}");
    assert_eq!(s["escalation"]["code"], "not_done", "{s}");
    assert_eq!(
        s["outputs"]["premerge_check"]["failed_checks"],
        json!(["base_current"]),
        "{s}"
    );
}

#[test]
fn interrupted_cancel_and_fail_emit_not_finished_completion_check() {
    // 1. Cancelled workflow.
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_local_forge(&h, None, Some(CompletionChat::all_done()));
    wf.governance_dial_set(json!({"value": 0}), "local:test")
        .unwrap();
    let s = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "shop",
                "repo_path": repo.to_string_lossy(),
                "brief": "Plan something."
            }),
            "local:test",
        )
        .unwrap();
    let id = s["workflow_id"].as_str().unwrap().to_owned();
    wf.workflow_cancel(json!({"workflow_id": id}), "local:test")
        .unwrap();
    let cancelled = wf.workflow_status(json!({"workflow_id": id})).unwrap();
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(cancelled["completion_check"]["verdict"], "not_finished");
    assert!(cancelled["completion_check"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["id"] == "end_state" && c["ok"] == false));

    // 2. Failed workflow (missing repository folder).
    let (h2, _repo2) = Harness::new().with_git();
    let wf2 = open_with_local_forge(&h2, None, Some(CompletionChat::all_done()));
    wf2.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let failed = wf2
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "project_id": "shop",
                "brief": "Fix without configured repository."
            }),
            "local:test",
        )
        .unwrap();
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["completion_check"]["verdict"], "not_finished");
    assert!(failed["completion_check"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["id"] == "end_state" && c["ok"] == false));

    // 3. Rejected workflow (person rejects plan acceptance gate).
    let (h3, repo3) = Harness::new().with_git();
    let wf3 = open_with_local_forge(&h3, None, Some(CompletionChat::all_done()));
    wf3.governance_dial_set(json!({"value": 0}), "local:test")
        .unwrap();
    let waiting = wf3
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "shop",
                "repo_path": repo3.to_string_lossy(),
                "brief": "Plan rejected by person."
            }),
            "local:test",
        )
        .unwrap();
    assert_eq!(waiting["status"], "waiting");
    let wf3_id = waiting["workflow_id"].as_str().unwrap();
    let task = common::pending_task(&wf3, wf3_id);
    common::respond(&wf3, &task, "reject", json!({"reason": "Stop here."}));
    let rejected = wf3.workflow_status(json!({"workflow_id": wf3_id})).unwrap();
    assert_eq!(rejected["status"], "rejected");
    assert_eq!(rejected["completion_check"]["verdict"], "not_finished");
    assert!(rejected["completion_check"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["id"] == "end_state" && c["ok"] == false));
}

#[derive(Debug)]
struct SteerCheckChat {
    seen_sources: Mutex<Vec<Vec<String>>>,
    undelivered_needle: Option<String>,
}

impl ChatModel for SteerCheckChat {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        let (_, raw) = req
            .prompt
            .split_once("Evidence:\n")
            .ok_or_else(|| PortError::fatal("missing Evidence payload"))?;
        let ev: Value = serde_json::from_str(raw).unwrap();
        let sources: Vec<String> = ev["sources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap_or_default().to_owned())
            .collect();
        self.seen_sources.lock().unwrap().push(sources.clone());
        let groups: Vec<Vec<Value>> = sources
            .iter()
            .map(|s| {
                let done = self
                    .undelivered_needle
                    .as_deref()
                    .is_none_or(|needle| !s.contains(needle));
                vec![json!({"text": s, "done": done})]
            })
            .collect();
        let task_count = ev["plan_tasks"].as_array().map_or(0, Vec::len);
        Ok(ChatReply {
            models: Default::default(),
            text: json!({
                "landing_goal": "local_merge",
                "sources": groups,
                "tasks": vec![true; task_count],
            })
            .to_string(),
            tool_calls: vec![],
            provider_instance_id: Some("tamma-chat".into()),
            output_tokens: 16,
        })
    }
}

#[test]
fn steer_deduplication_and_undelivered_mid_task_steer_block_stamp() {
    let (h, repo) = Harness::new().with_git();
    let chat = Arc::new(SteerCheckChat {
        seen_sources: Mutex::new(Vec::new()),
        undelivered_needle: Some("Add retry cap".into()),
    });
    let wf = open_with_local_forge(&h, None, Some(chat.clone()));
    wf.governance_dial_set(json!({"value": 0}), "local:test")
        .unwrap();
    wf.set_project_config(Arc::new(|_| {
        Ok(json!({
            "test_command": ["node", "test.js"],
            "confirmed_commands": [["node", "test.js"]]
        }))
    }));
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "shop",
                "repo_path": repo.to_string_lossy(),
                "brief": "Plan pagination fix."
            }),
            "local:test",
        )
        .unwrap();
    let wf_id = started["workflow_id"].as_str().unwrap().to_owned();
    // Simulate desktop sending the same steer through BOTH `provider.turn.steer`
    // (`record_turn_input`) AND `orc.steer.mirror` (`orc_messages` steer channel).
    wf.record_turn_input(&wf_id, "steer-1", "Add retry cap")
        .unwrap();
    wf.orc_steer_mirror(json!({
        "project_id": "shop",
        "sub_thread_id": format!("{wf_id}:plan"),
        "text": "Add retry cap",
    }))
    .unwrap();

    // Start a second concurrent waiting workflow in the same project, then send an
    // untargeted project chat message — neither concurrent run should absorb it.
    let other = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "shop",
                "repo_path": repo.to_string_lossy(),
                "brief": "Plan unrelated work."
            }),
            "local:test",
        )
        .unwrap();
    assert_eq!(other["status"], "waiting");
    let _ = wf.orc_project_chat(
        json!({"project_id": "shop", "text": "Unrelated chatter for another thread"}),
        "local:test",
        None,
    );

    // Raise dial and accept pending tasks on `wf_id` to reach completion.
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    loop {
        let st = wf.workflow_status(json!({"workflow_id": wf_id})).unwrap();
        if st["status"] == "completed" || st["escalation"]["code"] == "not_done" {
            assert_ended(&st);
            assert_eq!(st["completion_check"]["verdict"], "not_finished", "{st}");
            assert_eq!(
                st["completion_check"]["missing_items"],
                json!(["Add retry cap"]),
                "{st}"
            );
            break;
        }
        let inbox = wf.task_inbox(json!({"workflow_id": wf_id})).unwrap();
        let task = &inbox["tasks"].as_array().unwrap()[0];
        wf.task_respond(
            json!({
                "task_id": task["task_id"],
                "expected_revision": task["revision"],
                "command_id": format!("accept-{}", task["task_id"]),
                "response": "accept",
            }),
            "local:test",
        )
        .unwrap();
    }

    let seen = chat.seen_sources.lock().unwrap();
    let sources = seen.last().unwrap();
    assert_eq!(
        sources.iter().filter(|s| *s == "Add retry cap").count(),
        1,
        "double-captured steer must be deduped: {sources:?}"
    );
    assert!(
        !sources
            .iter()
            .any(|s| s.contains("Unrelated chatter for another thread")),
        "untargeted chat must not leak across concurrent runs: {sources:?}"
    );
}

#[test]
fn cached_base_test_results_skip_redundant_rerun_until_forced() {
    let (h, repo) = Harness::new().with_git();
    let chat = Arc::new(CompletionChat {
        landing_goal: "local_merge".into(),
        missing_item: Some("Keep the RangeError".into()),
        fail_task_index: None,
    });
    let wf = open_with_local_forge(&h, None, Some(chat));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    // 1. Red (fail), 2. Green (pass), 3. Pre-merge check on the head (pass), 4. Post-merge
    // base verification (pass). 5. Forced retest (pass) — ONLY consumed when
    // `force_retest: true`.
    h.runner.outcomes(&[false, true, true, true, true]);
    let s1 = start_local_adl(&wf, &repo, "shop", "Fix pageCount and keep the RangeError.");
    assert_ended(&s1);
    assert_eq!(s1["completion_check"]["verdict"], "not_finished", "{s1}");
    let wf_id = s1["workflow_id"].as_str().unwrap().to_owned();
    let calls_after_first = h.runner.calls().len();
    assert_eq!(calls_after_first, 4);

    // Legacy persisted runs can be completed with a non-final completion report and
    // have no open not-done card. Exercise re-verification and caching for those runs.
    let db = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let restore_legacy_status = || {
        db.execute("UPDATE bookmarks SET closed_at = opened_at WHERE workflow_id = ?1 AND closed_at IS NULL", [&wf_id]).unwrap();
        db.execute(
            "UPDATE tasks SET state = 'cancelled' WHERE workflow_id = ?1 AND state = 'pending'",
            [&wf_id],
        )
        .unwrap();
        db.execute(
            "UPDATE workflows SET status = 'completed', escalation = NULL WHERE workflow_id = ?1",
            [&wf_id],
        )
        .unwrap();
    };
    restore_legacy_status();

    // Resume without force_retest on the same commit -> hits cache, 0 extra runner calls.
    let s2 = wf
        .workflow_resume(json!({"workflow_id": wf_id}), "local:test")
        .unwrap();
    assert_ended(&s2);
    assert_eq!(
        h.runner.calls().len(),
        calls_after_first,
        "unchanged verified commit must reuse cached test results"
    );

    // Resume with force_retest: true -> busts cache and re-runs the command.
    restore_legacy_status();
    let s3 = wf
        .workflow_resume(
            json!({"workflow_id": wf_id, "force_retest": true}),
            "local:test",
        )
        .unwrap();
    assert_ended(&s3);
    assert_eq!(
        h.runner.calls().len(),
        calls_after_first + 1,
        "force_retest must re-run verification commands"
    );

    // S6: advancing the clock past the 5-minute TTL expires the cached pass even without
    // `force_retest: true`.
    h.runner.outcomes(&[true]);
    h.clock.advance(301_000);
    restore_legacy_status();
    let s4 = wf
        .workflow_resume(json!({"workflow_id": wf_id}), "local:test")
        .unwrap();
    assert_ended(&s4);
    assert_eq!(
        h.runner.calls().len(),
        calls_after_first + 2,
        "expired cache must re-run verification commands"
    );
}

#[derive(Debug)]
struct MutatingOnceChat {
    wf: Mutex<std::sync::Weak<Workflows>>,
    check: &'static str,
    calls: Mutex<usize>,
}

impl ChatModel for MutatingOnceChat {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        if req.text != self.check {
            return CompletionChat::all_done().reply(req);
        }
        let mut count = self.calls.lock().unwrap();
        *count += 1;
        if *count == 1 {
            let wf = self.wf.lock().unwrap().upgrade().unwrap();
            wf.record_turn_input(&req.message_id, "mid-check-1", "Also log metrics")
                .unwrap();
        } else {
            assert!(req.prompt.contains("Also log metrics"));
        }
        CompletionChat::all_done().reply(req)
    }
}

#[test]
fn drive_loop_persists_test_cache_when_sources_change_mid_completion() {
    change_sources_during("Completion check");
}

#[test]
fn a_new_request_during_review_discards_the_early_verdict() {
    change_sources_during("Check before merge");
}

fn change_sources_during(check: &'static str) {
    let (h, repo) = Harness::new().with_git();
    let chat = Arc::new(MutatingOnceChat {
        wf: Mutex::new(std::sync::Weak::new()),
        check,
        calls: Mutex::new(0),
    });
    let wf = Arc::new(open_with_local_forge(&h, None, Some(chat.clone())));
    *chat.wf.lock().unwrap() = Arc::downgrade(&wf);
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    // Red, Green, the pre-merge check and 1 post-merge run — a redundant 2nd post-merge run
    // would bump the runner call count above 4.
    h.runner.outcomes(&[false, true, true, true]);

    let status = start_local_adl(&wf, &repo, "shop", "Fix pageCount.");
    assert_ended(&status);
    assert_eq!(
        status["completion_check"]["verdict"], "all_done",
        "{status}"
    );
    assert_eq!(
        *chat.calls.lock().unwrap(),
        2,
        "drive_step must re-run Tamma after sources changed mid-check"
    );
    assert_eq!(
        h.runner.calls().len(),
        4,
        "test cache persisted on sources change must avoid a redundant suite re-run"
    );
}

#[derive(Debug)]
struct BareOriginPrMergeForge {
    bare: std::path::PathBuf,
}

impl Forge for BareOriginPrMergeForge {
    fn reconcile(&self, _effect_key: &str) -> Option<Value> {
        None
    }

    fn perform(&self, req: &EffectRequest) -> Result<Value, PortError> {
        let repo = req.repo_path.as_deref().unwrap();
        let head = req.head.as_deref().unwrap();
        let base = req
            .base_branch
            .as_deref()
            .unwrap_or("refs/heads/main")
            .trim_start_matches("refs/heads/");
        match req.action_key.as_str() {
            "effect:git.push" => {
                git(
                    repo,
                    &["push", "origin", &format!("{head}:refs/heads/pr-branch")],
                );
                Ok(json!({"mode": "github", "head": head}))
            }
            "effect:forge.pr.create" => Ok(json!({
                "mode": "github",
                "pr": {
                    "number": 9,
                    "state": "open",
                    "merged": false,
                    "head_sha": head,
                    "base_ref": base,
                }
            })),
            "effect:forge.pr.merge" => {
                // Land a real merge commit on `origin`'s `refs/heads/main`, omit `merge_sha`
                // from the receipt, and leave a stale/unrelated `FETCH_HEAD` in `repo`.
                let base_oid = git(&self.bare, &["rev-parse", &format!("refs/heads/{base}")]);
                let tree = git(&self.bare, &["rev-parse", &format!("{head}^{{tree}}")]);
                let merge_oid = git(
                    &self.bare,
                    &[
                        "-c",
                        "user.name=GitHub",
                        "-c",
                        "user.email=merge@example.invalid",
                        "-c",
                        "commit.gpgsign=false",
                        "commit-tree",
                        &tree,
                        "-p",
                        &base_oid,
                        "-p",
                        head,
                        "-m",
                        "Merge pull request #9",
                    ],
                );
                git(
                    &self.bare,
                    &["update-ref", &format!("refs/heads/{base}"), &merge_oid],
                );
                // Corrupt `FETCH_HEAD` with an unrelated commit so reading `FETCH_HEAD` would fail.
                std::fs::write(
                    repo.join(".git/FETCH_HEAD"),
                    format!("{base_oid}\t\tbranch 'unrelated' of origin\n"),
                )
                .unwrap();
                Ok(json!({
                    "mode": "github",
                    "merged": true,
                    "base": base,
                    "head": head,
                    "pr": {
                        "number": 9,
                        "state": "merged",
                        "merged": true,
                        "head_sha": head,
                        "base_ref": base,
                    }
                }))
            }
            other => Err(PortError::fatal(format!("unexpected action {other}"))),
        }
    }
}

#[test]
fn pr_mode_without_merge_sha_reads_remote_tracking_ref_not_fetch_head() {
    let (h, repo) = Harness::new().with_git();
    let bare = h.tmp.path().join("origin.git");
    git(&repo, &["clone", "--bare", ".", bare.to_str().unwrap()]);
    git(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);

    let mut cfg = h.config();
    cfg.ports.forge = Arc::new(BareOriginPrMergeForge { bare: bare.clone() });
    cfg.ports.chat = Arc::new(CompletionChat {
        landing_goal: "pr_merge".into(),
        missing_item: None,
        fail_task_index: None,
    });
    let events = h.events.clone();
    let wf = common::open_after_tutorial(
        cfg,
        Arc::new(move |e: &WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.runner.outcomes(&[false, true, true]);

    let status = start_local_adl(&wf, &repo, "shop", "Merge PR #9.");
    assert_ended(&status);
    assert_eq!(
        status["completion_check"]["verdict"], "all_done",
        "{status}"
    );
    let remote_main = git(&bare, &["rev-parse", "refs/heads/main"]);
    let tracked_main = git(&repo, &["rev-parse", "refs/remotes/origin/main"]);
    assert_eq!(tracked_main, remote_main);
    assert_eq!(
        status["outputs"]["completion_test_cache"]["revision"],
        remote_main
    );
}

#[test]
fn visual_verify_blocking_finding_prevents_stamp_in_completion_check() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_local_forge(&h, None, Some(CompletionChat::all_done()));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.runner.outcomes(&[false, true, true, true]);
    let s = start_local_adl(&wf, &repo, "shop", "Update the header parser.");
    assert_ended(&s);
    assert_eq!(s["completion_check"]["verdict"], "all_done", "{s}");
    let wf_id = s["workflow_id"].as_str().unwrap().to_owned();

    // Inject an unaccepted blocking visual_verify finding into the persisted workflow outputs
    // and re-run completion verification via workflow_resume.
    let db_path = h
        .base
        .join("state")
        .join("workflows")
        .join("workflows.sqlite");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let raw_outputs: String = conn
        .query_row(
            "SELECT outputs FROM workflows WHERE workflow_id = ?1",
            [&wf_id],
            |r| r.get(0),
        )
        .unwrap();
    let mut outputs: Value = serde_json::from_str(&raw_outputs).unwrap();
    outputs.as_object_mut().unwrap().remove("completion_check");
    outputs["visual_verify"] = json!({
        "passed": false,
        "skipped": false,
        "summary": "App screen checks found 1 problem.",
        "blocks_completion": true,
        "findings_accepted": false,
        "acceptances": [],
        "role": "tester",
        "backend": "headless_chromium",
        "headless": true,
        "checks": {
            "layout": {"passed": false, "issue_count": 1},
            "console_errors": {"passed": true, "issue_count": 0},
            "broken_links": {"passed": true, "issue_count": 0},
            "broken_images": {"passed": true, "issue_count": 0},
            "interactions": {"passed": true, "issue_count": 0},
            "contrast": {"passed": true, "issue_count": 0}
        },
        "findings": [{
            "id": "vf-1",
            "check": "layout",
            "severity": "blocking",
            "message": "[initial] overlap (button#a <> button#b): elements overlap by 40x20px",
            "accepted": false
        }],
        "screenshots": [],
        "artifacts_dir_rel": "artifacts/test/visual-verify",
        "governed_actions": ["agent-action:visual-verify"]
    });
    conn.execute(
        "UPDATE workflows SET status = 'running', outputs = ?2 WHERE workflow_id = ?1",
        rusqlite::params![&wf_id, serde_json::to_string(&outputs).unwrap()],
    )
    .unwrap();
    drop(conn);

    // Re-evaluating completion with an unaccepted visual blocker must withhold the stamp.
    let blocked = wf
        .workflow_resume(json!({"workflow_id": wf_id}), "local:test")
        .unwrap();
    assert_eq!(
        blocked["completion_check"]["verdict"], "not_finished",
        "blocking visual finding must prevent all_done stamp: {blocked}"
    );
    let checks = blocked["completion_check"]["checks"].as_array().unwrap();
    assert!(
        checks
            .iter()
            .any(|c| c["id"] == "visual_verify" && c["ok"] == false),
        "expected failing visual_verify check in completion preconditions: {checks:?}"
    );

    // Once the user explicitly accepts the finding, completion_check passes again.
    wf.accept_visual_findings(
        json!({
            "workflow_id": wf_id,
            "finding_ids": ["vf-1"],
            "reason": "Verified acceptable overlap"
        }),
        "user:owner",
    )
    .unwrap();
    let unblocked = wf
        .workflow_resume(json!({"workflow_id": wf_id}), "local:test")
        .unwrap();
    assert_eq!(
        unblocked["completion_check"]["verdict"], "all_done",
        "accepted visual finding should allow completion stamp: {unblocked}"
    );
    let checks2 = unblocked["completion_check"]["checks"].as_array().unwrap();
    assert!(
        checks2
            .iter()
            .any(|c| c["id"] == "visual_verify" && c["ok"] == true),
        "expected passing visual_verify check after acceptance: {checks2:?}"
    );
}

fn review_issue(id: &str, severity: &str) -> Value {
    json!({
        "id": id,
        "severity": severity,
        "category": "style",
        "description": "Optional polish.",
        "proposedAction": "Consider tidying this."
    })
}

fn failed_check_ids(check: &Value) -> Vec<String> {
    check["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["ok"] == false)
        .map(|c| c["id"].as_str().unwrap().to_owned())
        .collect()
}

/// An approved plan with a minor finding and an approved diff with a nit can both
/// proceed to a local merge and finish.
#[test]
fn approved_reviews_with_minor_and_nit_findings_reach_all_done() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_local_forge(&h, None, Some(CompletionChat::all_done()));
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.runner.outcomes(&[false, true, true]);
    h.agent.push(
        K::Review,
        Scripted::Review {
            verdict: "approve".into(),
            issues: vec![review_issue("verify-files-list", "minor")],
        },
    );
    h.agent.push(
        K::Review,
        Scripted::Review {
            verdict: "approve".into(),
            issues: vec![review_issue("ISSUE-1", "nit")],
        },
    );

    let started = start_local_adl(&wf, &repo, "shop", "Fix pageCount.");
    let id = started["workflow_id"].as_str().unwrap().to_owned();
    let mut st = common::status(&wf, &id);
    let mut merge_approved = false;
    for _ in 0..32 {
        if st["status"] != "waiting" {
            break;
        }
        let task = common::pending_task(&wf, &id);
        merge_approved |= task["action_key"] == "effect:git.merge.base";
        common::respond(&wf, &task, "accept", json!({}));
        st = common::status(&wf, &id);
    }
    assert!(merge_approved, "the person approved the merge at dial 75");
    assert_ended(&st);
    assert_eq!(st["outputs"]["merge"]["mode"], "local", "{st}");
    assert_eq!(st["outputs"]["merge"]["merged"], true, "{st}");
    assert_eq!(
        git(&repo, &["rev-parse", "main"]),
        st["outputs"]["implement"]["head"].as_str().unwrap()
    );

    assert_eq!(
        h.events_of(tamma_workflows::completion::EVENT).len(),
        1,
        "one completion check"
    );
    let check = &st["completion_check"];
    assert_eq!(check["verdict"], "all_done", "{check}");
    assert_eq!(failed_check_ids(check), Vec::<String>::new(), "{check}");
    assert!(check.get("next_step").is_none(), "{check}");

    // The check ran after the merge was recorded, never before it.
    let order: Vec<(String, Value)> = h
        .events
        .lock()
        .unwrap()
        .iter()
        .map(|e| (e.event_type.clone(), e.payload.clone()))
        .collect();
    let merged_at = order
        .iter()
        .position(|(ty, p)| {
            ty == "WORKFLOW.EFFECT.COMPLETED" && p["action_key"] == "effect:forge.pr.merge"
        })
        .expect("merge recorded");
    let stage_done_at = order
        .iter()
        .position(|(ty, p)| ty == "WORKFLOW.STAGE.COMPLETED" && p["stage_id"] == "merge")
        .expect("merge stage completed");
    let checked_at = order
        .iter()
        .position(|(ty, _)| ty == tamma_workflows::completion::EVENT)
        .expect("completion checked");
    assert!(
        merged_at < stage_done_at && stage_done_at < checked_at,
        "{order:?}"
    );
}

/// Jev P5 acting: it classifies the first issue of a review as blocking and asks for another
/// round, even when the review approved with that issue as a nit. Every other point gets the
/// normal rule.
#[derive(Debug)]
struct EscalateNitP5;

impl DecisionEngine for EscalateNitP5 {
    fn configure(&self, point: &mut DecisionPoint) {
        if point.id == "P5" {
            point.mode = tamma_decide::DecisionMode::Act;
        }
    }

    fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation {
        let mut e = tamma_decide::RulesEngine.evaluate(point, state);
        if point.id == "P5" && point.questions.contains_key("severity_0") {
            e.answers.insert(
                "severity_0".into(),
                Answer::Choice {
                    choice: "blocking".into(),
                    confidence: 0.95,
                    probabilities: BTreeMap::from([("blocking".into(), 0.95)]),
                },
            );
            e.chosen_action = "review_again".into();
        }
        e
    }
}

/// The scripted implementer, whose fix summary answers review comments as `<id> - <reply>`
/// lines when given one.
#[derive(Debug)]
struct AnsweringImplementer {
    inner: Arc<tamma_workflows::ports::ScriptedImplementer>,
    answer: Option<&'static str>,
    completion_repair_only: bool,
}

impl tamma_workflows::ports::Implementer for AnsweringImplementer {
    fn implement(
        &self,
        req: &tamma_workflows::ports::ImplementRequest,
    ) -> Result<tamma_workflows::ports::ImplementReport, PortError> {
        let mut report = self.inner.implement(req)?;
        if req.phase == ImplementPhase::Fix
            && (!self.completion_repair_only
                || req.diagnosis.as_ref().is_some_and(|review| {
                    review["issues"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|issue| issue["review_id"].is_string())
                }))
        {
            if let Some(answer) = self.answer {
                report.summary = format!("{}\n{answer}", report.summary);
            }
        }
        Ok(report)
    }
}

/// An approved diff review with one nit that Jev P5 escalated to blocking: the run went back
/// for a fix round, and the stored review still says `approve` / `nit`. The nit is not
/// accepted: it needs the fix's answer.
fn run_with_escalated_nit(answer: Option<&'static str>) -> Value {
    escalated_nit_fixture(answer, false).2
}

fn escalated_nit_fixture(
    answer: Option<&'static str>,
    completion_repair_only: bool,
) -> (Harness, Workflows, Value) {
    escalated_nit_fixture_with(answer, completion_repair_only, CompletionChat::all_done())
}

fn escalated_nit_fixture_with(
    answer: Option<&'static str>,
    completion_repair_only: bool,
    chat: Arc<dyn ChatModel>,
) -> (Harness, Workflows, Value) {
    let (h, repo) = Harness::new().with_git();
    let mut cfg = h.config();
    cfg.ports.forge = Arc::new(LocalMergeForge(h.workspace.clone().unwrap()));
    cfg.ports.decisions = Arc::new(EscalateNitP5);
    cfg.ports.chat = chat;
    cfg.ports.implementer = Arc::new(AnsweringImplementer {
        inner: h.implementer.clone(),
        answer,
        completion_repair_only,
    });
    let wf = common::open_after_tutorial(cfg, Arc::new(|_: &WorkflowEvent| Ok(()))).unwrap();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.implementer.on(
        ImplementPhase::Fix,
        &[("src/lib.rs", "pub fn ok() { /* tidied */ }\n")],
    );
    h.runner.outcomes(&[false, true]);
    h.agent.push(
        K::Review,
        Scripted::Review {
            verdict: "approve".into(),
            issues: vec![],
        },
    );
    h.agent.push(
        K::Review,
        Scripted::Review {
            verdict: "approve".into(),
            issues: vec![review_issue("n-1", "nit")],
        },
    );
    h.agent.push(
        K::Review,
        Scripted::Review {
            verdict: "approve".into(),
            issues: vec![],
        },
    );
    let st = start_local_adl(&wf, &repo, "shop", "Fix pageCount.");
    assert_ended(&st);
    let fixes = st["outputs"]["implement"]["fixes"].as_array().unwrap();
    assert_eq!(fixes.len(), 1, "P5 sent the approved review back: {st}");
    assert_eq!(st["outputs"]["merge"]["merged"], true, "{st}");
    (h, wf, st)
}

#[test]
fn an_escalated_nit_left_unanswered_blocks_completion() {
    let st = run_with_escalated_nit(None);
    let check = &st["completion_check"];
    assert_eq!(check["verdict"], "not_finished", "{check}");
    assert_eq!(check["summary"], "1 review comment still needs a response.");
    assert_eq!(check["next_step"]["action"], "address_review");
}

#[test]
fn an_escalated_nit_answered_by_the_fix_reaches_all_done() {
    let st = run_with_escalated_nit(Some("n-1 - Tidied the helper as suggested."));
    let check = &st["completion_check"];
    assert_eq!(check["verdict"], "all_done", "{check}");
    assert_eq!(failed_check_ids(check), Vec::<String>::new(), "{check}");
}

#[test]
fn changes_requested_reach_implementer_before_review_acceptance_and_clear_the_gate() {
    let (h, repo) = Harness::new().with_git();
    let mut cfg = h.config();
    cfg.ports.forge = Arc::new(LocalMergeForge(h.workspace.clone().unwrap()));
    cfg.ports.chat = CompletionChat::all_done();
    cfg.ports.implementer = Arc::new(AnsweringImplementer {
        inner: h.implementer.clone(),
        answer: Some("R9 - Kept equal results in their original order."),
        completion_repair_only: false,
    });
    let wf = common::open_after_tutorial(cfg, Arc::new(|_: &WorkflowEvent| Ok(()))).unwrap();
    // Dial 44 sits just below review acceptance (45): a person accepts the review (and the plan
    // and merge, which share or exceed that level). Per-document acceptors were removed.
    wf.governance_dial_set(json!({"value": 44}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("sort.txt", "original\n")]);
    h.implementer
        .on(ImplementPhase::Fix, &[("sort.txt", "stable\n")]);
    h.runner.outcomes(&[false, true]);
    h.agent.push(
        K::Review,
        Scripted::Review {
            verdict: "approve".into(),
            issues: vec![],
        },
    );
    let issue = json!({"id":"R9", "severity":"major", "category":"correctness",
        "description":"Keep equal results in their original order.", "proposedAction":"Use stable sorting."});
    h.agent.push(
        K::Review,
        Scripted::Review {
            verdict: "request_changes".into(),
            issues: vec![issue, review_issue("note", "nit")],
        },
    );
    let first = start_local_adl(&wf, &repo, "shop", "Sort equal results stably.");
    let id = first["workflow_id"].as_str().unwrap();
    accept_the_plan(&wf, id);
    let fixes = h.implementer.calls();
    let fix = fixes
        .iter()
        .find(|call| call.phase == ImplementPhase::Fix)
        .expect("the failing review goes back to implementation before a person is asked");
    assert_eq!(
        fix.diagnosis.as_ref().unwrap()["issues"][0]["description"],
        "Keep equal results in their original order."
    );
    // Only the approving review reaches the person: the changes requested went to the
    // implementer first.
    let task = common::pending_task(&wf, id);
    assert_eq!(task["kind"], "acceptance", "{task}");
    assert_eq!(task["subject"]["verdict"], "approve", "{task}");
    common::respond(&wf, &task, "accept", json!({}));
    accept_the_merge(&wf, id);
    let done = common::status(&wf, id);
    assert_eq!(done["completion_check"]["verdict"], "all_done", "{done}");
    assert_eq!(
        done["outputs"]["implement"]["fixes"][0]["addressedComments"][0]["issueId"],
        "R9"
    );
}

fn assert_completion_cards_reenter_for_every_failed_gate(action: &str, feedback: Option<&str>) {
    let mut failures = Vec::new();
    for gate in [
        "end_state",
        "tasks",
        "review",
        "tests_on_base",
        "tests_on_head",
        "landed",
        "nothing_waiting",
        "ask_completed",
        "visual_verify",
        "tests_kept",
        "test_count",
        "acceptance",
        "run_command",
        "decision_gate",
        "base_current",
        "premerge",
        "branch_pushed",
    ] {
        let h = Harness::new();
        let wf = open_with_local_forge(
            &h,
            None,
            Some(Arc::new(CompletionChat {
                landing_goal: "document".into(),
                missing_item: Some("Include examples".into()),
                fail_task_index: None,
            })),
        );
        wf.governance_dial_set(json!({"value": 100}), "local:test")
            .unwrap();
        let started = wf
            .workflow_start(
                json!({"definition_id": "adl.plan", "project_id": "shop", "input": {"original_request": "Plan pagination and include examples."}}),
                "local:test",
            )
            .unwrap();
        let id = started["workflow_id"].as_str().unwrap();
        let task = common::pending_task(&wf, id);
        assert_eq!(task["subject"]["kind"], "not_done", "{started}");
        let db =
            rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
        // Inject each gate as the reported failure. Real lifecycle turns and completion
        // verification run after either response path.
        db.execute(
            "UPDATE bookmarks SET request = json_set(request, '$.failed_checks', json(?2))
             WHERE bookmark_id = ?1",
            rusqlite::params![
                task["bookmark_id"].as_str().unwrap(),
                json!([gate]).to_string()
            ],
        )
        .unwrap();
        let before = h.agent.calls().len();
        if action == "resume" {
            wf.workflow_resume(json!({"workflow_id": id}), "local:test")
                .unwrap();
        } else {
            common::respond(&wf, &task, action, json!({"feedback": feedback}));
        }
        let after = common::status(&wf, id);
        if h.agent.calls().len() <= before
            || after["completion_check"]["audit_id"].is_null()
            || after["completion_check"]["audit_id"] == started["completion_check"]["audit_id"]
        {
            failures.push(format!(
                "{gate} via {action} with {feedback:?}: {}",
                after["status"]
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn completion_cards_reenter_the_engine_for_every_failed_gate_via_request_revision() {
    assert_completion_cards_reenter_for_every_failed_gate("request_revision", None);
}

#[test]
fn completion_cards_reenter_the_engine_for_every_failed_gate_via_request_revision_with_feedback() {
    assert_completion_cards_reenter_for_every_failed_gate(
        "request_revision",
        Some("Keep the examples."),
    );
}

#[test]
fn completion_cards_reenter_the_engine_for_every_failed_gate_via_resume() {
    assert_completion_cards_reenter_for_every_failed_gate("resume", None);
}

#[test]
fn review_card_replies_reach_the_next_review_and_survive_a_second_reply() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_local_forge(&h, None, Some(CompletionChat::all_done()));
    // Dial 44 sits just below review acceptance (45): a person accepts the review (and the plan
    // and merge, which share or exceed that level). Per-document acceptors were removed.
    wf.governance_dial_set(json!({"value": 44}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("sort.txt", "original\n")]);
    h.runner.outcomes(&[false, true]);
    let started = start_local_adl(&wf, &repo, "shop", "Sort equal results stably.");
    let id = started["workflow_id"].as_str().unwrap();
    accept_the_plan(&wf, id);
    let first = "Check the order for duplicate keys.";
    let second = "Also check how empty values are ordered.";
    for reply in [first, second] {
        let task = common::pending_task(&wf, id);
        assert_eq!(task["kind"], "acceptance", "{task}");
        common::respond(&wf, &task, "request_revision", json!({"feedback": reply}));
    }
    let latest = h
        .agent
        .calls()
        .into_iter()
        .rev()
        .find(|c| c.action == "review-diff")
        .unwrap();
    let prompt = latest.render_prompt();
    assert!(
        prompt.contains(first) && prompt.contains(second),
        "{prompt}"
    );
}

#[test]
fn landed_review_failure_resumes_with_the_original_unanswered_comment() {
    for action in ["check_again", "resume", "address_review"] {
        let (h, wf, stalled) =
            escalated_nit_fixture(Some("n-1 - Tidied the helper as suggested."), true);
        let id = stalled["workflow_id"].as_str().unwrap();
        assert_eq!(
            stalled["escalation"]["failed_checks"],
            json!(["review"]),
            "{stalled}"
        );
        match action {
            "check_again" => {
                let task = common::pending_task(&wf, id);
                common::respond(&wf, &task, "request_revision", json!({}));
            }
            "address_review" => {
                let result = wf.orc_project_chat_from(
                    json!({"text": stalled["completion_check"]["next_step"]["label"], "project_id": "shop"}),
                    "local:test", None, true).unwrap();
                assert_eq!(result["workflow_id"], id, "{result}");
            }
            _ => {
                wf.workflow_resume(json!({"workflow_id": id}), "local:test")
                    .unwrap();
            }
        }
        let after = common::status(&wf, id);
        let calls = h.implementer.calls();
        let repair = calls.last().unwrap().diagnosis.as_ref().unwrap();
        assert!(
            repair["issues"].as_array().unwrap().iter().any(|issue| {
                issue["id"] == "n-1" && issue["description"] == "Optional polish."
            }),
            "{repair}"
        );
        assert_eq!(after["completion_check"]["verdict"], "all_done", "{after}");
    }
}

/// #980 second review: "Address …" written before the run stopped for the review is not the
/// person's answer to it; the run waits on.
#[test]
fn address_review_written_before_the_run_stopped_does_not_release_it() {
    let (_h, wf, stalled) =
        escalated_nit_fixture(Some("n-1 - Tidied the helper as suggested."), true);
    let id = stalled["workflow_id"].as_str().unwrap();
    wf.set_chat_queue_runner(Arc::new(|_| {}));
    let queued = wf
        .orc_queue_enqueue(
            json!({"text": stalled["completion_check"]["next_step"]["label"], "project_id": "shop"}),
            "local:test",
            None,
            true,
        )
        .unwrap();
    // As if it had been sent before the run stopped: an edit box that opened then.
    let opened = json!({"seq": 0, "waits": []}).to_string();
    let label = stalled["completion_check"]["next_step"]["label"].clone();
    wf.orc_queue_edit(
        json!({"project_id": "shop", "queue_id": queued["queue_id"], "text": label, "seen": opened}),
        true,
    )
    .unwrap();
    wf.orc_queue_drain("shop").unwrap();
    assert_eq!(common::status(&wf, id)["status"], "escalated");

    // Written with the stop in view, it releases the run.
    wf.orc_queue_enqueue(
        json!({"text": label, "project_id": "shop"}),
        "local:test",
        None,
        true,
    )
    .unwrap();
    wf.orc_queue_drain("shop").unwrap();
    assert_eq!(
        common::status(&wf, id)["completion_check"]["verdict"],
        "all_done"
    );
}

/// Answers like a completion chat where it is asked about completion. In a chat turn, once
/// `run` is set, it asks to resume that run, then replies.
#[derive(Debug)]
struct ResumesInChat {
    inner: Arc<CompletionChat>,
    run: Mutex<Option<String>>,
}

impl ChatModel for ResumesInChat {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        let run = self.run.lock().unwrap().clone();
        let Some(run) = run.filter(|_| !req.prompt.contains("Evidence:\n")) else {
            return self.inner.reply(req);
        };
        let tool_calls = if req.prompt.contains("Tool request:") {
            vec![]
        } else {
            vec![ToolCall {
                tool: "workflow.resume".into(),
                args: json!({"workflow_id": run}),
            }]
        };
        Ok(ChatReply {
            models: Default::default(),
            text: "Going on with it.".into(),
            tool_calls,
            provider_instance_id: None,
            output_tokens: 1,
        })
    }
}

/// #980 fourth review: `workflow.resume` takes the person's not-done card as answered, as the
/// "Address …" shortcut does. On a turn for words written before the run stopped, it must not.
#[test]
fn a_resume_on_a_turn_for_words_written_before_the_run_stopped_does_not_release_it() {
    let chat = Arc::new(ResumesInChat {
        inner: CompletionChat::all_done(),
        run: Mutex::default(),
    });
    let (h, wf, stalled) = escalated_nit_fixture_with(
        Some("n-1 - Tidied the helper as suggested."),
        true,
        chat.clone(),
    );
    let id = stalled["workflow_id"].as_str().unwrap().to_owned();
    let db = rusqlite::Connection::open(
        h.base
            .join("state")
            .join("workflows")
            .join("workflows.sqlite"),
    )
    .unwrap();
    let card: String = db
        .query_row(
            "SELECT json_extract(escalation, '$.user_escalation_bookmark') FROM workflows
             WHERE workflow_id = ?1",
            [&id],
            |r| r.get(0),
        )
        .unwrap();
    let card_open = || -> bool {
        db.query_row(
            "SELECT closed_at IS NULL FROM bookmarks WHERE bookmark_id = ?1",
            [&card],
            |r| r.get(0),
        )
        .unwrap()
    };
    *chat.run.lock().unwrap() = Some(id.clone());
    wf.set_chat_queue_runner(Arc::new(|_| {}));
    let send = || {
        wf.orc_queue_enqueue(
            json!({"text": "Go on with it.", "project_id": "shop"}),
            "local:test",
            None,
            true,
        )
        .unwrap()
    };
    let queued = send();
    // As if it had been sent before the run stopped: an edit box that opened then.
    let opened = json!({"seq": 0, "waits": []}).to_string();
    wf.orc_queue_edit(
        json!({"project_id": "shop", "queue_id": queued["queue_id"], "text": "Go on with it.", "seen": opened}),
        true,
    )
    .unwrap();
    wf.orc_queue_drain("shop").unwrap();
    assert_eq!(common::status(&wf, &id)["status"], "escalated");
    assert!(card_open(), "the card is still the person's");

    // Written with the stop in view, it releases the run.
    send();
    wf.orc_queue_drain("shop").unwrap();
    assert!(!card_open(), "the resume answered the card");
}

/// The run stops again, with a new card, after the person's words were written with the old one
/// in view. A resume on the turn for those words must not take the new card as answered: the
/// floor is checked in the resume's own transaction, against the card it would consume.
#[test]
fn a_resume_never_releases_a_card_put_to_the_person_after_its_words_were_written() {
    let chat = Arc::new(ResumesInChat {
        inner: CompletionChat::all_done(),
        run: Mutex::default(),
    });
    let (h, wf, stalled) = escalated_nit_fixture_with(
        Some("n-1 - Tidied the helper as suggested."),
        true,
        chat.clone(),
    );
    let id = stalled["workflow_id"].as_str().unwrap().to_owned();
    let db = rusqlite::Connection::open(
        h.base
            .join("state")
            .join("workflows")
            .join("workflows.sqlite"),
    )
    .unwrap();
    let old: String = db
        .query_row(
            "SELECT json_extract(escalation, '$.user_escalation_bookmark') FROM workflows
             WHERE workflow_id = ?1",
            [&id],
            |r| r.get(0),
        )
        .unwrap();
    *chat.run.lock().unwrap() = Some(id.clone());
    wf.set_chat_queue_runner(Arc::new(|_| {}));
    // Written with the first card in view.
    wf.orc_queue_enqueue(
        json!({"text": "Go on with it.", "project_id": "shop"}),
        "local:test",
        None,
        true,
    )
    .unwrap();
    // The run stops again before the message is read: a new card is the person's now.
    db.execute_batch(&format!(
        "INSERT INTO bookmarks (bookmark_id, workflow_id, generation, gate, subject_id,
            subject_revision, attempt, request, response_schema, opened_at)
         SELECT 'bm-new', workflow_id, generation, gate, subject_id, subject_revision,
            attempt + 1000, request, response_schema, opened_at FROM bookmarks
         WHERE bookmark_id = '{old}';
         UPDATE bookmarks SET closed_at = '2026-12-02T00:00:00Z' WHERE bookmark_id = '{old}';
         UPDATE workflows SET escalation = json_set(escalation, '$.user_escalation_bookmark', 'bm-new')
         WHERE workflow_id = '{id}';"
    ))
    .unwrap();
    wf.orc_queue_drain("shop").unwrap();
    let open: bool = db
        .query_row(
            "SELECT closed_at IS NULL FROM bookmarks WHERE bookmark_id = 'bm-new'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(open, "the new card is still the person's");
    assert_eq!(common::status(&wf, &id)["status"], "escalated");
}

/// Wraps another completion chat's JSON the way models often answer: in a fenced block,
/// optionally after a sentence of prose.
#[derive(Debug)]
struct FencedChat {
    inner: Arc<CompletionChat>,
    preamble: &'static str,
}

impl ChatModel for FencedChat {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        let mut reply = self.inner.reply(req)?;
        reply.text = format!("{}```json\n{}\n```", self.preamble, reply.text);
        Ok(reply)
    }
}

/// Answers like another completion chat but leaves out its `tasks` (`None`) or sends them as
/// `null`.
#[derive(Debug)]
struct NoTasksChat {
    inner: Arc<CompletionChat>,
    tasks: Option<Value>,
}

impl ChatModel for NoTasksChat {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        let mut reply = self.inner.reply(req)?;
        let mut v: Value = serde_json::from_str(&reply.text).unwrap();
        match &self.tasks {
            Some(t) => v["tasks"] = t.clone(),
            None => {
                v.as_object_mut().unwrap().remove("tasks");
            }
        }
        reply.text = v.to_string();
        Ok(reply)
    }
}

fn check_reason(check: &Value, id: &str) -> String {
    check["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id)
        .unwrap_or_else(|| panic!("no {id} check: {check}"))["reason"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// v0.1.42 gridcalc-sort: the work landed, every check passed and Tamma's reply said every
/// item and plan task was done, but the reply came in a ```json fence and the run never
/// finished.
#[test]
fn a_landed_run_whose_completion_reply_is_fenced_reaches_finished() {
    for preamble in ["", "Here is the completion check:\n"] {
        let (h, repo) = Harness::new().with_git();
        let chat = Arc::new(FencedChat {
            inner: CompletionChat::all_done(),
            preamble,
        });
        let wf = open_with_local_forge(&h, None, Some(chat));
        wf.governance_dial_set(json!({"value": 100}), "local:test")
            .unwrap();
        h.implementer.on(
            ImplementPhase::Green,
            &[
                ("src/lib.rs", "pub fn ok() {}\n"),
                (
                    "tests/pagination.rs",
                    "#[test]\nfn pagination_regression() {\n    assert_eq!(1 + 1, 2);\n}\n",
                ),
            ],
        );
        h.runner.outcomes(&[false, true, true]);
        let status = start_local_adl(&wf, &repo, "shop", "Fix pagination and add a test.");
        let check = &status["completion_check"];
        assert_eq!(check["verdict"], "all_done", "{check}");
        assert_eq!(status["status"], "completed", "{status}");
        assert!(check["checks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["ok"] == true));
    }
}

#[test]
fn a_fenced_reply_also_completes_a_read_only_run() {
    let h = Harness::new();
    let chat = Arc::new(FencedChat {
        inner: CompletionChat::all_done(),
        preamble: "",
    });
    let wf = open_with_local_forge(&h, None, Some(chat));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let status = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "shop", "brief": "Plan pagination fix."}),
            "local:test",
        )
        .unwrap();
    assert_eq!(
        status["completion_check"]["verdict"], "all_done",
        "{status}"
    );
    assert_eq!(status["status"], "completed", "{status}");
}

/// A completion reply that leaves out its `tasks`, or sends them as `null`, reports no tasks:
/// the ask is still judged, and the plan judges the tasks, so a run with a plan is held on its
/// tasks alone, never on a reply that could not be read.
#[test]
fn a_completion_reply_without_tasks_reports_none_and_the_plan_judges_them() {
    for tasks in [None, Some(Value::Null)] {
        let (h, repo) = Harness::new().with_git();
        let chat = Arc::new(NoTasksChat {
            inner: CompletionChat::all_done(),
            tasks: tasks.clone(),
        });
        let wf = open_with_local_forge(&h, None, Some(chat));
        wf.governance_dial_set(json!({"value": 100}), "local:test")
            .unwrap();
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true]);
        let status = start_local_adl(&wf, &repo, "shop", "Fix pageCount.");
        let check = &status["completion_check"];
        assert_eq!(
            status["escalation"]["failed_checks"],
            json!(["tasks"]),
            "{tasks:?} {status}"
        );
        let reason = check_reason(check, "tasks");
        assert!(
            reason.starts_with("Tamma's completion check answered for 0 of 2 plan tasks."),
            "{tasks:?} {reason}"
        );
        let ask = check["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == "ask_completed")
            .cloned()
            .unwrap_or_default();
        assert_eq!(ask["ok"], true, "{tasks:?} {check}");
    }
}

/// A failing completion check names what it could not verify, in the check and on the card.
#[test]
fn a_failing_completion_check_names_each_unverified_task_and_request() {
    // An unfinished plan task is named, not "one or more".
    let (h, repo) = Harness::new().with_git();
    let chat = Arc::new(CompletionChat {
        landing_goal: "local_merge".into(),
        missing_item: None,
        fail_task_index: Some(1),
    });
    let wf = open_with_local_forge(&h, None, Some(chat));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.runner.outcomes(&[false, true, true]);
    let status = start_local_adl(&wf, &repo, "shop", "Fix pageCount.");
    let check = &status["completion_check"];
    assert_eq!(
        check_reason(check, "tasks"),
        "Plan tasks not finished: P2 Backoff."
    );
    assert_eq!(check["summary"], "Plan tasks not finished: P2 Backoff.");
    let card = common::pending_task(&wf, status["workflow_id"].as_str().unwrap());
    assert!(
        card["summary"]
            .as_str()
            .unwrap()
            .contains("tasks: Plan tasks not finished: P2 Backoff."),
        "{card}"
    );
    // The card lists the open task by name, from the task inbox; the event leaves it out.
    assert_eq!(
        card["subject"]["open"],
        json!({"tasks": ["P2 Backoff"]}),
        "{card}"
    );
    let published = h.events_of("LAWH.DECISION.PUBLISHED");
    let event = published
        .iter()
        .find(|e| e["decisionId"] == card["task_id"])
        .unwrap();
    assert_eq!(
        event["subject"]["failed_checks"],
        json!(["tasks"]),
        "{event}"
    );
    assert!(event["subject"].get("open").is_none(), "{event}");

    // A reply Tamma could not read, or no reply, names every task and request it left
    // unverified, and why.
    for (reply, why) in [
        (
            Ok("Looks good to me!".to_owned()),
            "Tamma's completion check reply could not be read.",
        ),
        (
            Err("provider offline".to_owned()),
            "Tamma's completion check did not reply (provider offline).",
        ),
    ] {
        let (h, repo) = Harness::new().with_git();
        let wf = open_with_local_forge(&h, None, Some(Arc::new(RawChat { reply })));
        wf.governance_dial_set(json!({"value": 100}), "local:test")
            .unwrap();
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true]);
        let status = start_local_adl(&wf, &repo, "shop", "Fix pageCount.\nKeep the RangeError.");
        let check = &status["completion_check"];
        assert_eq!(
            check_reason(check, "tasks"),
            format!("{why} Not verified: P1 Mutex; P2 Backoff."),
            "{check}"
        );
        assert_eq!(
            check_reason(check, "ask_completed"),
            format!("{why} Not verified: \"Fix pageCount.\"."),
            "{check}"
        );
        let card = common::pending_task(&wf, status["workflow_id"].as_str().unwrap());
        let summary = card["summary"].as_str().unwrap();
        assert!(summary.contains("P1 Mutex; P2 Backoff"), "{summary}");
        assert!(summary.contains("\"Fix pageCount.\""), "{summary}");
    }
}

/// Tamma's chat model that says plan task P2 is unfinished, whatever the change does.
#[derive(Debug)]
struct NeverFinished;

impl ChatModel for NeverFinished {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        CompletionChat {
            landing_goal: "local_merge".into(),
            missing_item: None,
            fail_task_index: Some(1),
        }
        .reply(req)
    }
}

/// A repair round that ended with the same work open is not started again on "Check again":
/// the person hears the same work is still open, the check runs again
/// on the landed work, and only their own direction starts another round.
#[test]
fn a_repair_round_that_left_the_same_work_open_is_not_started_again() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_local_forge(&h, None, Some(Arc::new(NeverFinished)));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.implementer.on(
        ImplementPhase::Fix,
        &[("src/backoff.rs", "pub fn backoff() {}\n")],
    );
    h.runner.outcomes(&[true; 40]);
    let first = start_local_adl(&wf, &repo, "shop", "Fix pageCount.");
    let id = first["workflow_id"].as_str().unwrap().to_owned();
    assert_eq!(
        first["escalation"]["failed_checks"],
        json!(["tasks"]),
        "{first}"
    );
    let fixing = |h: &Harness| h.events_of("WORKFLOW.RUN.FIXING").len();
    let fixes = |h: &Harness| {
        h.implementer
            .calls()
            .iter()
            .filter(|c| c.phase == ImplementPhase::Fix)
            .count()
    };
    let card = common::pending_task(&wf, &id);
    assert!(
        !card["summary"]
            .as_str()
            .unwrap()
            .contains("still open after"),
        "{card}"
    );

    // The first "Check again" starts a repair round; it lands but the check fails the same way.
    common::respond(&wf, &card, "request_revision", json!({}));
    let after_repair = common::status(&wf, &id);
    assert_eq!(fixing(&h), 1);
    assert_eq!(fixes(&h), 1);
    assert_eq!(after_repair["status"], "escalated", "{after_repair}");
    assert_eq!(
        after_repair["escalation"]["message"],
        "Not done: plan tasks not finished — P2 Backoff (the same work is still open after the last repair round)"
    );
    let card = common::pending_task(&wf, &id);
    let summary = card["summary"].as_str().unwrap();
    assert!(
        summary.contains("The last repair round left the same tasks, requests or criteria open"),
        "{summary}"
    );
    assert!(summary.contains("P2 Backoff"), "{summary}");

    // "Check again" now re-checks the landed work only: no new round, no new change.
    let generation = after_repair["generation"].clone();
    common::respond(&wf, &card, "request_revision", json!({}));
    let rechecked = common::status(&wf, &id);
    assert_eq!(fixing(&h), 1, "a repair round was started again");
    assert_eq!(fixes(&h), 1);
    assert_eq!(rechecked["generation"], generation);
    assert_eq!(rechecked["status"], "escalated", "{rechecked}");
    let card = common::pending_task(&wf, &id);
    assert!(
        card["summary"]
            .as_str()
            .unwrap()
            .contains("The last repair round left the same tasks, requests or criteria open"),
        "{card}"
    );

    // The person's own direction is new: it starts another round.
    common::respond(
        &wf,
        &card,
        "request_revision",
        json!({"feedback": "Add jitter to the backoff."}),
    );
    assert_eq!(fixing(&h), 2);
    assert_eq!(fixes(&h), 2);
}

/// A test command that fails the same way after a repair round says nothing about which work
/// is still open (the round may have fixed one test and broken another): the run is not held
/// as unchanged, and "Check again" starts another round.
#[test]
fn a_test_failing_the_same_way_after_a_repair_round_is_not_held_as_unchanged() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_local_forge(&h, None, Some(CompletionChat::all_done()));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.implementer.on(
        ImplementPhase::Fix,
        &[("src/backoff.rs", "pub fn backoff() {}\n")],
    );
    // Red fails, green and the check before merge pass, the landed test fails; the repair
    // round's own test and check before merge pass, and the landed test fails again.
    h.runner
        .outcomes(&[false, true, true, false, true, true, false]);
    let first = start_local_adl(&wf, &repo, "shop", "Fix pageCount.");
    let id = first["workflow_id"].as_str().unwrap().to_owned();
    assert_eq!(
        first["escalation"]["failed_checks"],
        json!(["tests_on_base"]),
        "{first}"
    );
    let fixing = |h: &Harness| h.events_of("WORKFLOW.RUN.FIXING").len();

    common::respond(
        &wf,
        &common::pending_task(&wf, &id),
        "request_revision",
        json!({}),
    );
    let after = common::status(&wf, &id);
    assert_eq!(fixing(&h), 1);
    assert_eq!(after["status"], "escalated", "{after}");
    assert_eq!(after["escalation"]["message"], "Not done: tests_on_base");
    let card = common::pending_task(&wf, &id);
    let summary = card["summary"].as_str().unwrap();
    assert!(!summary.contains("still open"), "{summary}");

    common::respond(&wf, &card, "request_revision", json!({}));
    assert_eq!(fixing(&h), 2, "no second repair round");
}

/// No plan on record (a local run that lost its accepted plan): the tasks cannot be verified,
/// the card says how to go on, and "Check again" re-runs the check without a repair round that
/// could not make a plan.
#[test]
fn a_run_with_no_plan_on_record_names_the_way_on_and_starts_no_repair_round() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_local_forge(&h, None, Some(CompletionChat::all_done()));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    // The landed test fails first, so the run is held before its plan record goes missing.
    h.runner.outcomes(&[false, true, true, false]);
    let first = start_local_adl(&wf, &repo, "shop", "Fix pageCount.");
    let id = first["workflow_id"].as_str().unwrap().to_owned();
    assert_eq!(
        first["escalation"]["failed_checks"],
        json!(["tests_on_base"])
    );
    let db = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    db.execute(
        "UPDATE workflows SET accepted = json_remove(accepted, '$.plan') WHERE workflow_id = ?1",
        [&id],
    )
    .unwrap();
    // The Orchestrator checks again (no repair round): the tests pass now, the plan is gone.
    wf.workflow_resume(json!({"workflow_id": id}), "orc:shop:1")
        .unwrap();
    let held = common::status(&wf, &id);
    assert_eq!(
        held["escalation"]["failed_checks"],
        json!(["tasks"]),
        "{held}"
    );
    let no_plan = "No plan is on record for this run, so its tasks cannot be verified. A repair round cannot make one: stop this run and start it again to plan the work.";
    assert_eq!(check_reason(&held["completion_check"], "tasks"), no_plan);
    let card = common::pending_task(&wf, &id);
    let summary = card["summary"].as_str().unwrap();
    assert!(
        summary.contains("Check again re-runs the check; it cannot make a plan."),
        "{summary}"
    );
    assert!(summary.contains(no_plan), "{summary}");

    // Neither "Check again" nor written direction starts a repair round.
    let fixing = |h: &Harness| h.events_of("WORKFLOW.RUN.FIXING").len();
    common::respond(&wf, &card, "request_revision", json!({}));
    let card = common::pending_task(&wf, &id);
    common::respond(
        &wf,
        &card,
        "request_revision",
        json!({"feedback": "Finish the tasks."}),
    );
    assert_eq!(fixing(&h), 0);
    let after = common::status(&wf, &id);
    assert_eq!(after["status"], "escalated", "{after}");
    assert_eq!(after["escalation"]["failed_checks"], json!(["tasks"]));
}

/// The v0.1.42 gridcalc-sort run's shape: approved requirements with an acceptance criterion,
/// a test named for it, a plan of two tasks, and every completion reply in a ```json fence.
/// The landed run is verified and finishes.
#[test]
fn a_landed_run_with_evidenced_criteria_and_fenced_replies_reaches_completed() {
    let (h, repo) = Harness::new().with_git();
    let chat = Arc::new(FencedChat {
        inner: CompletionChat::all_done(),
        preamble: "Here is the completion check:\n",
    });
    let wf = open_with_local_forge(&h, None, Some(chat));
    wf.governance_dial_set(json!({"value": 0}), "local:test")
        .unwrap();
    h.implementer.on(
        ImplementPhase::Green,
        &[(
            "tests/sort.rs",
            "#[test]\nfn ac1_sort_labels() { assert_eq!(true, true); }\n",
        )],
    );
    h.runner.outcomes(&[false, true, true, true]);
    let started = start_local_adl(&wf, &repo, "shop", "Add sort controls.");
    let id = started["workflow_id"].as_str().unwrap();
    let db = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    db.execute_batch(
        "INSERT INTO requirements_runs (run_id, workflow_id, engine, project_id, thread_id,
            wire_thread_id, origin, status, phase, stage, waiting_for, max_rounds,
            started_at_ms, updated_at_ms)
         VALUES ('req-sort', 'adl.requirements', 'local', 'shop', 'orc:shop', 't', 'chat',
            'completed', 'done', 'approve', 'none', 3, 0, 0);
         INSERT INTO requirements_data (run_id, request, document)
         VALUES ('req-sort', 'sort', '## Acceptance criteria

         - AC-1: The Sort A to Z button has data-testid=sort-a-to-z.');",
    )
    .unwrap();
    db.execute(
        "UPDATE workflows SET params = json_set(params, '$.requirements', json(?2)) WHERE workflow_id = ?1",
        rusqlite::params![id, json!({"state": "accepted", "run_id": "req-sort", "engine": "local"}).to_string()],
    )
    .unwrap();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    for _ in 0..8 {
        let task = common::pending_task(&wf, id);
        if task.is_null() || task["subject"]["kind"] == "not_done" {
            break;
        }
        common::respond(&wf, &task, "accept", json!({}));
    }
    let after = common::status(&wf, id);
    let check = &after["completion_check"];
    assert_eq!(check["verdict"], "all_done", "{check}");
    assert_eq!(after["status"], "completed", "{after}");
    for id in ["tasks", "ask_completed", "acceptance"] {
        let c = check["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == id)
            .unwrap_or_else(|| panic!("no {id} check: {check}"));
        assert_eq!(c["ok"], true, "{c}");
    }
    let evidence = &after["outputs"]["done_evidence"];
    assert_eq!(evidence["criteria"][0]["id"], "AC-1", "{evidence}");
    assert_eq!(evidence["criteria"][0]["evidence"], "test", "{evidence}");
}

/// Tamma's all-done reply with one part changed.
#[derive(Debug)]
struct EditedChat(fn(&mut Value));

impl ChatModel for EditedChat {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        let mut reply = CompletionChat::all_done().reply(req)?;
        let mut body: Value = serde_json::from_str(&reply.text).unwrap();
        // Only the completion check after merge is edited; the check before merge passes.
        if body.get("landing_goal").is_some() {
            (self.0)(&mut body);
        }
        reply.text = body.to_string();
        Ok(reply)
    }
}

/// Changes an all-done completion reply before the engine reads it.
type ReplyEdit = fn(&mut Value);

#[test]
fn a_reply_short_of_tasks_or_requests_names_what_it_left_out() {
    let cases: [(ReplyEdit, &str, &str); 3] = [
        (
            |b| {
                b["tasks"].as_array_mut().unwrap().pop();
            },
            "tasks",
            "Tamma's completion check answered for 1 of 2 plan tasks. Not verified: P1 Mutex; P2 Backoff.",
        ),
        (
            |b| b["sources"][0] = json!([]),
            "ask_completed",
            "Tamma's completion check gave an empty or blank item list for 1 of 1 requests. Not verified: \"Fix pageCount.\".",
        ),
        (
            |b| {
                b["sources"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!([{"text": "Extra", "done": true}]));
            },
            "ask_completed",
            "Tamma's completion check answered 2 item lists for 1 request. Not verified: \"Fix pageCount.\".",
        ),
    ];
    for (edit, id, reason) in cases {
        let (h, repo) = Harness::new().with_git();
        let wf = open_with_local_forge(&h, None, Some(Arc::new(EditedChat(edit))));
        wf.governance_dial_set(json!({"value": 100}), "local:test")
            .unwrap();
        h.implementer
            .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
        h.runner.outcomes(&[false, true, true]);
        let status = start_local_adl(&wf, &repo, "shop", "Fix pageCount.");
        let check = &status["completion_check"];
        assert_eq!(check["verdict"], "not_finished", "{check}");
        assert_eq!(check_reason(check, id), reason, "{check}");
    }
}

#[test]
fn an_unreadable_reply_on_a_read_only_run_names_the_request() {
    let h = Harness::new();
    let chat = Arc::new(RawChat {
        reply: Ok("Plan looks right.".into()),
    });
    let wf = open_with_local_forge(&h, None, Some(chat));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let status = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "shop", "brief": "Plan pagination fix."}),
            "local:test",
        )
        .unwrap();
    let check = &status["completion_check"];
    assert_eq!(check["verdict"], "not_finished", "{check}");
    assert_eq!(
        check_reason(check, "ask_completed"),
        "Tamma's completion check reply could not be read. Not verified: \"Plan pagination fix.\"."
    );
}

// ---------------------------------------------------------------------------------------
// #594 (v0.1.48 gridcalc-sort): turns under a work run took the default approval policy,
// dial 0, so a level-1 read asked the person while the global dial was 75. Owner rule: a
// known under-dial action is never delayed and never asks. The completion check is a chat
// turn with every tool and the project folder as its root: it must carry the run's policy
// (the global dial) and stay read-only.
// ---------------------------------------------------------------------------------------

/// [`CompletionChat`], keeping every request it was sent.
#[derive(Debug)]
struct RecordingChat {
    inner: Arc<CompletionChat>,
    calls: Mutex<Vec<ChatRequest>>,
}

impl RecordingChat {
    fn new(inner: Arc<CompletionChat>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            calls: Mutex::new(Vec::new()),
        })
    }
}

impl ChatModel for RecordingChat {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        self.calls.lock().unwrap().push(req.clone());
        self.inner.reply(req)
    }
}

/// Every completion check turn runs the recorded gridcalc reads (the `grep … | sort -u … |
/// head` pipe, fs.read 0, and `mcp__tamma__tamma_workflow_status`, data.read 1) without the
/// person, under the global dial of 75, and never edits the project folder.
fn assert_completion_reads_under_the_dial_never_ask(calls: &[ChatRequest]) {
    let checks: Vec<&ChatRequest> = calls
        .iter()
        .filter(|c| c.text == "Completion check")
        .collect();
    assert!(!checks.is_empty(), "no completion check turn ran");
    let request = |v: Value| -> tamma_providers::driver::ApprovalRequest {
        serde_json::from_value(v).unwrap()
    };
    let grep = request(
        json!({"request_id": "r1", "tool_name": "Bash", "input": {"command":
        "grep -nE 'sort|order' src/grid.js README.md | sort -u -t: -k1,1 | head ; grep -nE 'cell' src/grid.js README.md | head"}}),
    );
    let status = request(json!({"request_id": "r2",
        "tool_name": "mcp__tamma__tamma_workflow_status", "input": {}}));
    let edit = request(json!({"request_id": "r3", "tool_name": "Edit",
        "input": {"file_path": "src/grid.js", "old_string": "a", "new_string": "b"}}));
    for check in checks {
        let policy = &check.approval_policy;
        let root = check.cwd.as_deref();
        assert!(
            root.is_some_and(Path::is_dir),
            "the completion check runs in a live project folder: {root:?}"
        );
        assert_eq!(
            policy.dial, 75,
            "the completion check's dial is the global dial"
        );
        assert!(
            policy.allows(root, &grep),
            "a level-1 shell read in the completion check went to the person"
        );
        assert!(
            policy.allows(root, &status),
            "a level-1 Tamma MCP read in the completion check went to the person"
        );
        assert!(!policy.worktree_edits, "the completion check is read-only");
        assert!(
            !policy.allows(root, &edit),
            "the completion check never edits the project folder"
        );
    }
}

/// Accepts whatever the run asks the person for until it stops waiting.
fn accept_until_done(wf: &Workflows, id: &str) -> Value {
    let mut st = common::status(wf, id);
    for _ in 0..32 {
        if st["status"] != "waiting" {
            break;
        }
        let task = common::pending_task(wf, id);
        common::respond(wf, &task, "accept", json!({}));
        st = common::status(wf, id);
    }
    st
}

/// The completion check of merged code (a run with `cargo test` confirmed), every chat request.
/// The harness comes back too: it holds the checkout the turns ran in, so the policy is
/// checked against a live folder, not a deleted one.
fn merged_code_completion_calls() -> (Harness, Vec<ChatRequest>) {
    let (h, repo) = Harness::new().with_git();
    let chat = RecordingChat::new(CompletionChat::all_done());
    let wf = open_with_local_forge(&h, None, Some(chat.clone()));
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    h.implementer.on(
        ImplementPhase::Green,
        &[("src/grid.js", "export function sortRows() {}\n")],
    );
    h.runner.outcomes(&[false, true, true]);

    let started = start_local_adl(&wf, &repo, "shop", "Sort the grid rows by any column.");
    let id = started["workflow_id"].as_str().unwrap().to_owned();
    let st = accept_until_done(&wf, &id);
    assert_ended(&st);
    assert_eq!(st["outputs"]["merge"]["merged"], true, "{st}");
    let calls = chat.calls.lock().unwrap().clone();
    (h, calls)
}

/// The completion check of a plan (a project with `npm test` confirmed), every chat request.
fn plan_completion_calls() -> (Harness, Vec<ChatRequest>) {
    let (h, repo) = Harness::new().with_git();
    let chat = RecordingChat::new(Arc::new(CompletionChat {
        landing_goal: "document".into(),
        missing_item: None,
        fail_task_index: None,
    }));
    let wf = open_with_local_forge(&h, None, Some(chat.clone()));
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    wf.set_project_config(Arc::new(|_| {
        Ok(json!({"test_command": ["npm", "test"], "confirmed_commands": [["npm", "test"]]}))
    }));
    let started = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "shop",
                "repo_path": repo.to_string_lossy(), "brief": "Plan sorting the grid rows.",
                "input": {"original_request": "Sort the grid rows by any column."}}),
            "local:test",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap().to_owned();
    let st = accept_until_done(&wf, &id);
    assert_ended(&st);
    assert_eq!(st["completion_check"]["summary"], "Plan accepted", "{st}");
    let calls = chat.calls.lock().unwrap().clone();
    (h, calls)
}

#[test]
fn gridcalc_completion_check_of_merged_code_reads_under_the_dial_never_ask() {
    let (_h, calls) = merged_code_completion_calls();
    assert_completion_reads_under_the_dial_never_ask(&calls);
}

#[test]
fn gridcalc_completion_check_of_a_plan_reads_under_the_dial_never_ask() {
    let (_h, calls) = plan_completion_calls();
    assert_completion_reads_under_the_dial_never_ask(&calls);
}

// ---------------------------------------------------------------------------------------
// PR #595 review (shepherd's call): the completion check runs in the person's main checkout,
// not a managed worktree, so no project check is pinned at a base commit. Carrying the run's
// confirmed commands there let a confirmed test command (test.run 30, under dial 75) run on
// its own in the live checkout, after a merge that may have changed what its script runs,
// past the parent-commit pin the run's own verified commands go through. The completion check
// compares the result with the request: it never runs the project's commands on its own.
// ---------------------------------------------------------------------------------------

/// Neither the run's confirmed commands nor an unconfirmed one run without the person in any
/// completion check turn.
fn assert_completion_runs_no_project_commands(calls: &[ChatRequest], confirmed: &str) {
    let checks: Vec<&ChatRequest> = calls
        .iter()
        .filter(|c| c.text == "Completion check")
        .collect();
    assert!(!checks.is_empty(), "no completion check turn ran");
    let bash = |id: &str, command: &str| -> tamma_providers::driver::ApprovalRequest {
        serde_json::from_value(json!({"request_id": id, "tool_name": "Bash",
            "input": {"command": command}}))
        .unwrap()
    };
    for check in checks {
        let policy = &check.approval_policy;
        let root = check.cwd.as_deref();
        assert!(
            root.is_some_and(Path::is_dir),
            "the completion check runs in a live project folder: {root:?}"
        );
        assert_eq!(
            policy.dial, 75,
            "the completion check's dial is the global dial"
        );
        assert!(
            !policy.allows(root, &bash("c1", confirmed)),
            "the confirmed `{confirmed}` ran on its own in the person's checkout"
        );
        assert!(
            !policy.allows(root, &bash("c2", "npm run build")),
            "an unconfirmed command ran on its own in the person's checkout"
        );
        assert!(
            policy.commands.is_empty(),
            "the completion check carries the run's confirmed commands: {:?}",
            policy.commands
        );
    }
}

#[test]
fn a_completion_check_of_merged_code_never_runs_the_projects_commands() {
    let (_h, calls) = merged_code_completion_calls();
    assert_completion_runs_no_project_commands(&calls, "cargo test");
}

#[test]
fn a_completion_check_of_a_plan_never_runs_the_projects_commands() {
    let (_h, calls) = plan_completion_calls();
    assert_completion_runs_no_project_commands(&calls, "npm test");
}

// ---------------------------------------------------------------------------------------
// Issue #691: "Accept as is" person-only override and ending the pre-merge not-done loop
// ---------------------------------------------------------------------------------------

/// Choosing "Accept as is" on a pre-merge "Not done" card is strictly person-only, records
/// a durable `WORKFLOW.COMPLETION.OVERRIDDEN` event with the overridden checks and note,
/// carries override evidence through pre-merge, completion, and run-completed events, and
/// lets the run merge and complete without failing again on the overridden check set.
#[test]
fn accept_as_is_at_premerge_is_person_only_records_override_and_completes() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_local_forge(&h, None, Some(CompletionChat::all_done()));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.implementer
        .on(ImplementPhase::Fix, &[("src/fix.rs", "pub fn fix() {}\n")]);
    // Red(false), green(true), premerge(false) -> 1 auto-fix: fix(true), premerge(false) ->
    // holds not_done; after "Accept as is", premerge(false -> overridden!) -> merge ->
    // post-merge tests_on_base(false -> covered by tests_on_head override!) -> completed!
    h.runner
        .outcomes(&[false, true, false, true, false, false, false]);
    let held = start_local_adl(&wf, &repo, "shop", "Ship feature.");
    let id = held["workflow_id"].as_str().unwrap().to_owned();
    assert_eq!(held["status"], "escalated", "{held}");
    assert_eq!(held["escalation"]["code"], "not_done", "{held}");
    assert_eq!(
        held["escalation"]["failed_checks"],
        json!(["tests_on_head"])
    );
    assert!(held["outputs"]["merge"].is_null(), "nothing merged yet");

    let card = common::pending_task(&wf, &id);
    assert_eq!(card["subject"]["accept_as_is"], true, "{card}");
    let labels: Vec<&str> = card["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["label"].as_str().unwrap())
        .collect();
    assert_eq!(labels, ["Check again", "Accept as is", "Stop run"]);
    // "Accept as is" is never the recommended default.
    let accept_opt = card["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["id"] == "accept")
        .unwrap();
    assert_eq!(accept_opt["recommended"], false);

    // Non-person principals are refused server-side with COMPLETION.OVERRIDE.PERSON_ONLY.
    for non_person in [
        "",
        "   ",
        "orchestrator",
        "orc:shop:1",
        "agent:implementer",
        "schedule:hourly",
        "automation",
        "automation:nightly",
        "tammad.saqr",
        "tammad.threads",
        "tammad.connectors",
        "devrun:1",
        "tutorial:1",
        "rules:auto",
        "mcp:client",
        "cron:daily",
        "system:daemon",
        tamma_workflows::events::STORE_PRINCIPAL,
    ] {
        let err = wf
            .task_respond(
                json!({
                    "task_id": card["task_id"],
                    "expected_revision": card["revision"],
                    "command_id": format!("refuse-{non_person}"),
                    "response": "accept",
                }),
                non_person,
            )
            .unwrap_err();
        assert_eq!(
            err.stable_code(),
            Some(tamma_workflows::completion::OVERRIDE_PERSON_ONLY),
            "{non_person}: {err:?}"
        );
    }
    assert!(
        h.events_of(tamma_workflows::completion::OVERRIDE_EVENT)
            .is_empty(),
        "refused overrides must not emit an override event"
    );

    // Person accepts as is with an optional note.
    wf.task_respond(
        json!({
            "task_id": card["task_id"],
            "expected_revision": card["revision"],
            "command_id": "person-accept-as-is",
            "response": "accept",
            "feedback": "Known flaky environment check; manually verified.",
        }),
        "local-uid:501",
    )
    .unwrap();

    let finished = common::status(&wf, &id);
    assert_eq!(finished["status"], "completed", "{finished}");
    assert_eq!(
        finished["completion_check"]["verdict"], "all_done",
        "{finished}"
    );
    assert_eq!(
        finished["completion_check"]["overridden_checks"],
        json!(["tests_on_base", "tests_on_head"])
    );
    assert!(
        finished["completion_check"]["summary"]
            .as_str()
            .unwrap()
            .contains("accepted as is despite"),
        "{}",
        finished["completion_check"]["summary"]
    );
    assert_eq!(finished["outputs"]["merge"]["merged"], true);
    assert_eq!(
        finished["outputs"]["premerge_check"]["overridden_checks"],
        json!(["tests_on_head"])
    );

    // Durable WORKFLOW.COMPLETION.OVERRIDDEN event carries full audit metadata.
    let overrides = h.events_of(tamma_workflows::completion::OVERRIDE_EVENT);
    assert_eq!(overrides.len(), 1, "{overrides:?}");
    assert_eq!(overrides[0]["workflow_id"], id);
    assert_eq!(overrides[0]["principal"], "local-uid:501");
    assert_eq!(overrides[0]["overridden_checks"], json!(["tests_on_head"]));
    assert_eq!(
        overrides[0]["note"],
        "Known flaky environment check; manually verified."
    );
    assert_eq!(overrides[0]["stage"], "before_merge");

    // WORKFLOW.RUN.COMPLETED and WORKFLOW.COMPLETION.CHECKED carry override evidence.
    let completed = h.events_of("WORKFLOW.RUN.COMPLETED");
    assert_eq!(completed.len(), 1);
    assert_eq!(
        completed[0]["overridden_checks"],
        json!(["tests_on_base", "tests_on_head"])
    );
    let checked = h.events_of(tamma_workflows::completion::EVENT);
    assert!(checked
        .iter()
        .any(|e| e["verdict"] == "all_done" && e["overrides"].is_array()));
}

/// Choosing "Accept as is" on a post-merge completion "Not done" card (failing `tasks` and
/// `ask_completed` with `missing_items`) completes without rewinding or starting a repair round.
#[test]
fn accept_as_is_at_completion_completes_without_rewinding_and_records_override() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_local_forge(&h, None, Some(Arc::new(NeverFinished)));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.runner.outcomes(&[true; 20]);
    let held = start_local_adl(&wf, &repo, "shop", "Fix pageCount.");
    let id = held["workflow_id"].as_str().unwrap().to_owned();
    assert_eq!(held["status"], "escalated", "{held}");
    assert_eq!(held["escalation"]["failed_checks"], json!(["tasks"]));
    let fixes_before = h
        .implementer
        .calls()
        .iter()
        .filter(|c| c.phase == ImplementPhase::Fix)
        .count();

    let card = common::pending_task(&wf, &id);
    wf.task_respond(
        json!({
            "task_id": card["task_id"],
            "expected_revision": card["revision"],
            "command_id": "accept-completion-override",
            "response": "accept",
            "feedback": "P2 is deferred to a follow-up ticket.",
        }),
        "local-uid:501",
    )
    .unwrap();

    let finished = common::status(&wf, &id);
    assert_eq!(finished["status"], "completed", "{finished}");
    assert_eq!(finished["completion_check"]["verdict"], "all_done");
    assert_eq!(
        finished["completion_check"]["overridden_checks"],
        json!(["tasks"])
    );
    let fixes_after = h
        .implementer
        .calls()
        .iter()
        .filter(|c| c.phase == ImplementPhase::Fix)
        .count();
    assert_eq!(fixes_after, fixes_before, "Accept as is must not rewind");
    assert!(
        h.events_of("WORKFLOW.RUN.FIXING").is_empty(),
        "Accept as is must not emit WORKFLOW.RUN.FIXING"
    );
    let overrides = h.events_of(tamma_workflows::completion::OVERRIDE_EVENT);
    assert_eq!(overrides.len(), 1);
    assert_eq!(overrides[0]["overridden_checks"], json!(["tasks"]));
    assert_eq!(overrides[0]["stage"], "completion");
}

/// Overriding one check at pre-merge does NOT silently override a different check that fails
/// later at completion.
#[test]
fn accept_as_is_only_overrides_named_checks_not_other_failures() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_local_forge(&h, None, Some(Arc::new(NeverFinished)));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.runner.outcomes(&[true; 20]);
    // Ask for 2 new tests so `test_count` fails at pre-merge (0 added).
    let held = start_local_adl(&wf, &repo, "shop", "Fix pageCount and add 2 tests.");
    let id = held["workflow_id"].as_str().unwrap().to_owned();
    assert_eq!(held["status"], "escalated", "{held}");
    assert_eq!(held["escalation"]["failed_checks"], json!(["test_count"]));

    // Person accepts `test_count` as is -> merges -> post-merge `test_count` is overridden,
    // but `tasks` (not overridden!) still fails and holds the run.
    let card = common::pending_task(&wf, &id);
    wf.task_respond(
        json!({
            "task_id": card["task_id"],
            "expected_revision": card["revision"],
            "command_id": "override-test-count",
            "response": "accept",
        }),
        "local-uid:501",
    )
    .unwrap();
    let after = common::status(&wf, &id);
    assert_eq!(after["status"], "escalated", "{after}");
    assert_eq!(after["escalation"]["failed_checks"], json!(["tasks"]));
    let tc = after["completion_check"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "test_count")
        .unwrap();
    assert_eq!(tc["ok"], true, "test_count stays overridden: {tc}");
}

/// Issue #691 (#2): once a person already sent work back (`request_revision` / "Check again")
/// for a failed pre-merge check set, a repeat failure of that same failed-check set after
/// generation bump must NOT trigger a second automatic `WORKFLOW.RUN.FIXING` round.
#[test]
fn no_second_automatic_fix_round_for_same_failed_checks_after_person_sent_back() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_local_forge(&h, None, Some(CompletionChat::all_done()));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    h.implementer
        .on(ImplementPhase::Fix, &[("src/fix.rs", "pub fn fix() {}\n")]);
    // Gen 0: red(false), green(true), premerge(false) -> auto-fix #1: fix(true), premerge(false) -> escalated.
    // Gen 1 (after person request_revision): fix(true), premerge(false) -> MUST escalate directly with NO second auto-fix!
    h.runner
        .outcomes(&[false, true, false, true, false, true, false, true, true]);
    let held = start_local_adl(&wf, &repo, "shop", "Ship feature.");
    let id = held["workflow_id"].as_str().unwrap().to_owned();
    assert_eq!(held["status"], "escalated", "{held}");
    assert_eq!(
        held["escalation"]["failed_checks"],
        json!(["tests_on_head"])
    );

    let auto_fixes = |h: &Harness| {
        h.events_of("WORKFLOW.RUN.FIXING")
            .into_iter()
            .filter(|e| e["stage_id"] == "push")
            .count()
    };
    let fix_turns = |h: &Harness| {
        h.implementer
            .calls()
            .iter()
            .filter(|c| c.phase == ImplementPhase::Fix)
            .count()
    };
    assert_eq!(auto_fixes(&h), 1);
    assert_eq!(fix_turns(&h), 1);

    // Person sends work back ("Check again"). Generation bumps.
    let gen_before = held["generation"].as_i64().unwrap();
    let card = common::pending_task(&wf, &id);
    common::respond(&wf, &card, "request_revision", json!({}));

    let again = common::status(&wf, &id);
    assert_eq!(again["status"], "escalated", "{again}");
    assert_eq!(again["generation"], gen_before + 1);
    assert_eq!(
        again["escalation"]["failed_checks"],
        json!(["tests_on_head"])
    );
    assert_eq!(
        auto_fixes(&h),
        1,
        "must NOT run a second automatic fix round for the same failed-check set after person sent work back"
    );
    assert_eq!(
        fix_turns(&h),
        2,
        "only 1 initial auto-fix + 1 person-requested fix (no second auto-fix)"
    );
}

/// Issue #691 (#2): a NEW failed check (not in the previously-sent-back set) after the person
/// sent work back still gets its one automatic fix round.
#[test]
fn a_new_failed_check_after_person_sent_back_still_gets_one_automatic_fix_round() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_local_forge(&h, None, Some(CompletionChat::all_done()));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    // Green adds no tests -> `test_count` fails at pre-merge (request asks for 2 tests).
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    // Fix #1 (gen 0 auto-fix) still adds no tests -> `test_count` fails again -> escalated.
    // Fix #2 (gen 1 person repair) adds 2 tests -> `test_count` passes, but `tests_on_head` fails (NEW check!)
    //   -> gets its 1 automatic fix round!
    // Fix #3 (gen 1 auto-fix for `tests_on_head`) -> pre-merge and post-merge pass -> completed!
    h.implementer.on(
        ImplementPhase::Fix,
        &[("src/attempt1.rs", "pub fn a1() {}\n")],
    );
    h.runner.outcomes(&[
        false, // gen 0 red
        true,  // gen 0 green
        true,  // gen 0 premerge tests_on_head (passes; test_count fails!)
        true,  // gen 0 auto-fix tests
        true,  // gen 0 premerge tests_on_head (passes; test_count still fails -> holds!)
        true,  // gen 1 person repair tests
        false, // gen 1 premerge tests_on_head FAILS (new failed check!) -> triggers 1 auto-fix!
        true,  // gen 1 auto-fix tests
        true,  // gen 1 premerge tests_on_head passes
        true,  // gen 1 post-merge tests_on_base passes
    ]);
    let held = start_local_adl(&wf, &repo, "shop", "Ship feature and add 2 tests.");
    let id = held["workflow_id"].as_str().unwrap().to_owned();
    assert_eq!(held["status"], "escalated", "{held}");
    assert_eq!(held["escalation"]["failed_checks"], json!(["test_count"]));

    // Before the person's repair runs, configure Fix to add the 2 required tests.
    h.implementer.on(
        ImplementPhase::Fix,
        &[(
            "tests/added.rs",
            "#[test]\nfn t1() { assert_eq!(1, 1); }\n#[test]\nfn t2() { assert_eq!(2, 2); }\n",
        )],
    );
    let card = common::pending_task(&wf, &id);
    common::respond(&wf, &card, "request_revision", json!({}));

    let finished = common::status(&wf, &id);
    assert_eq!(finished["status"], "completed", "{finished}");
    let push_fixes: Vec<Value> = h
        .events_of("WORKFLOW.RUN.FIXING")
        .into_iter()
        .filter(|e| e["stage_id"] == "push")
        .collect();
    assert_eq!(
        push_fixes.len(),
        2,
        "gen 0 auto-fix for test_count + gen 1 auto-fix for new check tests_on_head: {push_fixes:?}"
    );
    assert_eq!(push_fixes[0]["failed_checks"], json!(["test_count"]));
    assert_eq!(push_fixes[1]["failed_checks"], json!(["tests_on_head"]));
}

/// Regression (PR #695 Round 2): overriding a cheap check (`review`) on a landed
/// `StageDef::Cloud` workflow must unblock `cheap_checks_ok` so downstream checks (`tasks`,
/// `ask_completed`, `tests_on_base`, done gates) ACTUALLY RUN instead of staying `SKIPPED`
/// and being auto-cleared.
#[test]
fn cloud_workflow_overriding_review_unblocks_cheap_checks_and_runs_downstream_gates() {
    let (h, repo) = Harness::new().with_git();
    let branch = git(&repo, &["symbolic-ref", "--short", "HEAD"]);
    let base_oid = git(&repo, &["rev-parse", "HEAD"]);
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/cloud_feature.rs"), "pub fn cloud() {}\n").unwrap();
    git(&repo, &["add", "src/cloud_feature.rs"]);
    git(&repo, &["commit", "-qm", "Land cloud change"]);
    let landed_oid = git(&repo, &["rev-parse", "HEAD"]);

    let wf = open_with_local_forge(&h, None, Some(Arc::new(NeverFinished)));
    wf.set_kicker(Arc::new(|_| {}));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.runner.outcomes(&[false, false]);

    let run = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "shop",
                "issue_id": "cloud-1",
                "repo_path": repo.to_string_lossy(),
                "input": "Add cloud export.",
                "test_command": ["cargo", "test"],
                "wait": false,
            }),
            "local:test",
        )
        .unwrap();
    let id = run["workflow_id"].as_str().unwrap().to_owned();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let outputs = json!({
        "cloud_plan": {"tasks": [{"id": "cloud-export", "title": "Add cloud export"}]},
        "cloud_review": {"verdict": "request_changes", "open_comments": 1},
        "implement": {
            "head": landed_oid,
            "base_oid": base_oid,
            "base_branch": format!("refs/heads/{branch}"),
        },
        "merge": {"mode": "local", "merged": true, "head": landed_oid, "base": branch},
        "done_evidence": {"base": "stale-base-oid"},
    });
    db.execute(
        "UPDATE workflows SET definition_id = 'tamma-ai.issue-to-pr', graph = ?3, stage_index = 1, outputs = ?2 WHERE workflow_id = ?1",
        rusqlite::params![
            id,
            outputs.to_string(),
            json!([tamma_workflows::engine::StageDef::Cloud { playbook: "delivery".into() }]).to_string(),
        ],
    )
    .unwrap();
    db.execute(
        "DELETE FROM outbox WHERE event_type IN ('SUBTHREAD.SPAWN.RECORDED', 'SUBTHREAD.STATUS.CHANGED') AND json_extract(payload, '$.workflowId') = ?1",
        rusqlite::params![id],
    )
    .unwrap();

    // First drive: `review` fails -> cheap_checks_ok is false -> downstream checks are SKIPPED
    // and tests do not run yet.
    wf.drive(&id).unwrap();
    let held = common::status(&wf, &id);
    assert_eq!(held["status"], "escalated", "{held}");
    assert_eq!(held["escalation"]["failed_checks"], json!(["review"]));
    assert!(
        h.runner.calls().is_empty(),
        "tests should not run before cheap checks pass or are overridden"
    );

    // Defensive check: completion-stage bookmark must NOT inherit stale `base` from done_evidence.
    let bm_req: String = db
        .query_row(
            "SELECT request FROM bookmarks WHERE workflow_id = ?1 AND closed_at IS NULL",
            rusqlite::params![id],
            |r| r.get(0),
        )
        .unwrap();
    let bm_req: Value = serde_json::from_str(&bm_req).unwrap();
    assert!(
        bm_req.get("base").is_none(),
        "completion bookmark must not inherit stale base: {bm_req}"
    );

    // Person accepts `review` as is -> re-drive must unblock `cheap_checks_ok` and ACTUALLY
    // run `tests_on_base`, `tasks`, and `ask_completed` (never auto-clearing them as SKIPPED!).
    let card = common::pending_task(&wf, &id);
    wf.task_respond(
        json!({
            "task_id": card["task_id"],
            "expected_revision": card["revision"],
            "command_id": "override-cloud-review",
            "response": "accept",
            "feedback": "Reviewed manually; proceed to full checks.",
        }),
        "local-uid:501",
    )
    .unwrap();

    let after = common::status(&wf, &id);
    assert_eq!(
        after["status"], "escalated",
        "overriding `review` must NOT complete without passing tests/tasks/ask: {after}"
    );
    assert!(
        !h.runner.calls().is_empty(),
        "overriding `review` must unblock cheap_checks_ok and run tests_on_base"
    );
    let checks = after["completion_check"]["checks"].as_array().unwrap();
    let check_by_id = |cid: &str| checks.iter().find(|c| c["id"] == cid).unwrap();
    assert_eq!(check_by_id("review")["ok"], true, "{after}");
    assert_eq!(
        check_by_id("tests_on_base")["ok"],
        false,
        "tests_on_base must fail after running, never auto-pass: {after}"
    );
    assert_eq!(
        check_by_id("tasks")["ok"],
        false,
        "tasks must run and fail, never auto-pass: {after}"
    );
    assert_eq!(
        check_by_id("ask_completed")["ok"],
        false,
        "ask_completed must run and fail, never auto-pass: {after}"
    );
    assert!(
        after["completion_check"]
            .get("skipped_due_to_override")
            .is_none(),
        "overriding `review` must not record skipped_due_to_override: {after}"
    );
}
