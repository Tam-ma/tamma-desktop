//! End-to-end integration tests for Tamma's completion decision (`WORKFLOW.COMPLETION.CHECKED`),
//! shared `DecisionModule` (`DecisionKind::Completion`) governance, per-project Tamma ownership,
//! abstract-only Jev inputs, and standalone Tamma AI runs.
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
};
use tamma_workflows::{WorkflowEvent, Workflows};

const SECRET_CANARY: &str = "CANARY_COMPLETION_SECRET_ASK_991";

/// Minimal local-merge forge that performs a real `git merge --ff-only` into the base branch,
/// matching `workflow_forge.rs` in local-only mode.
#[derive(Debug)]
struct LocalMergeForge;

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

    fn perform(&self, req: &EffectRequest) -> Result<Value, PortError> {
        assert_eq!(req.action_key, "effect:forge.pr.merge");
        let repo = req.repo_path.as_deref().unwrap();
        let head = req.head.as_deref().unwrap();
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
    cfg.ports.forge = Arc::new(LocalMergeForge);
    if let Some(d) = decisions {
        cfg.ports.decisions = d;
    }
    if let Some(c) = chat {
        cfg.ports.chat = c;
    }
    let events = h.events.clone();
    Workflows::open(
        cfg,
        Arc::new(move |e: &WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap()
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

#[test]
fn all_preconditions_and_tamma_check_passing_produces_all_done_and_abstract_audit() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_local_forge(&h, None, Some(CompletionChat::all_done()));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    // Red fails, Green passes, post-merge base test passes.
    h.runner.outcomes(&[false, true, true]);

    let status = start_local_adl(
        &wf,
        &repo,
        "shop",
        &format!("Fix pagination and add regression test ({SECRET_CANARY})."),
    );

    assert_eq!(status["status"], "completed", "{status}");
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

    assert_eq!(status["status"], "not_finished", "{status}");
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

#[test]
fn base_branch_test_failure_after_merge_blocks_done_with_rerun_tests_button() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_local_forge(&h, None, Some(CompletionChat::all_done()));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
    // Red fails, Green passes in worktree, post-merge base test FAILS.
    h.runner.outcomes(&[false, true, false]);

    let status = start_local_adl(&wf, &repo, "shop", "Fix pageCount.");
    assert_eq!(status["status"], "not_finished", "{status}");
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
    // First review is for plan (clean approve); second review is diff review with 1 non-blocking
    // issue left unaddressed.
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
                "severity": "minor",
                "category": "style",
                "description": "Rename temporary variable.",
                "proposedAction": "Use a clearer name."
            })],
        },
    );

    let status = start_local_adl(&wf, &repo, "shop", "Fix pageCount.");
    assert_eq!(status["status"], "not_finished", "{status}");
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
    assert_eq!(status["status"], "not_finished", "{status}");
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
    assert_eq!(status2["status"], "not_finished", "{status2}");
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
    assert_eq!(status["status"], "not_finished", "{status}");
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
    h2.runner.outcomes(&[false, true, false]);
    let status2 = start_local_adl(&wf2, &repo2, "shop", "Fix bug");
    assert_eq!(status2["status"], "not_finished", "{status2}");
    assert_eq!(status2["completion_check"]["verdict"], "not_finished");
}

#[test]
fn standalone_tamma_ai_run_records_completion_check_and_decision_audit() {
    let h = Harness::new();
    let wf = h.open();
    let check = wf
        .standalone_completion("run-remote-1", "completed")
        .unwrap();
    assert_eq!(check["workflow_id"], "brain-run-remote-1");
    assert_eq!(check["verdict"], "not_finished");
    assert!(check["audit_id"].as_str().is_some());

    let recorded = wf.recorded_brain_completion("run-remote-1").unwrap();
    assert_eq!(recorded, Some(check));

    let audits = h.events_of(DECISION_MADE_EVENT);
    assert!(audits
        .iter()
        .any(|a| a["decisionKind"] == "completion" && a["runId"] == "brain-run-remote-1"));
}
