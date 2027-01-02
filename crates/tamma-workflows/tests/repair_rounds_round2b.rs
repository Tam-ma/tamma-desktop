//! Repair rounds and cancellation around them: a cancel that lands while Tamma's own check
//! runs, and review triage carrying an unresolved blocker into the next round.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use common::{git, Harness, LocalMergeForge};
use serde_json::{json, Value};
use tamma_workflows::documents::DocumentTypeKey as K;
use tamma_workflows::ports::{
    ChatModel, ChatReply, ChatRequest, CommandOutcome, CommandRunner, ImplementPhase, PortError,
    Scripted, ScriptedRunner,
};
use tamma_workflows::{WorkflowEvent, Workflows};

/// Tamma's chat model, claiming every item and plan task is done.
#[derive(Debug)]
struct ClaimsDone;

impl ChatModel for ClaimsDone {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        let raw = req
            .prompt
            .split_once("Evidence:\n")
            .map_or("{}", |(_, raw)| raw);
        let ev: Value = serde_json::from_str(raw).unwrap_or_default();
        let groups: Vec<Value> = ev["sources"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|_| json!([{"text": "Everything asked for", "done": true}]))
            .collect();
        let tasks = vec![true; ev["plan_tasks"].as_array().map_or(0, Vec::len)];
        Ok(ChatReply {
            models: Default::default(),
            text: json!({"landing_goal": "local_merge", "sources": groups, "tasks": tasks})
                .to_string(),
            tool_calls: vec![],
            provider_instance_id: Some("tamma-chat".into()),
            output_tokens: 8,
        })
    }
}

type Hook = Box<dyn Fn() + Send + Sync>;

/// Delegates to the scripted runner; the `at`-th command (1-based) first runs `hook`.
#[derive(Debug)]
struct CancelDuringCheck {
    inner: Arc<ScriptedRunner>,
    seen: AtomicUsize,
    at: usize,
    hook: OnceLock<HookCell>,
}

struct HookCell(Hook);

impl std::fmt::Debug for HookCell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HookCell")
    }
}

impl CommandRunner for CancelDuringCheck {
    fn run(&self, cwd: &Path, argv: &[String], timeout: Duration) -> CommandOutcome {
        if self.seen.fetch_add(1, Ordering::SeqCst) + 1 == self.at {
            if let Some(hook) = self.hook.get() {
                (hook.0)();
            }
        }
        self.inner.run(cwd, argv, timeout)
    }

    fn is_confined(&self) -> bool {
        self.inner.is_confined()
    }
}

fn open_delivering(h: &Harness) -> Workflows {
    let mut cfg = h.config();
    cfg.ports.forge = Arc::new(LocalMergeForge);
    cfg.ports.chat = Arc::new(ClaimsDone);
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
    wf.set_project_config(Arc::new(|_| {
        Ok(json!({"test_command": ["cargo", "test"], "confirmed_commands": [["cargo", "test"]]}))
    }));
    wf
}

#[test]
fn a_cancel_during_the_check_before_merge_records_no_verification_and_merges_nothing() {
    let (mut h, repo) = Harness::new().with_git();
    // Red fails, green passes; the third command is Tamma's own check before merge, and the
    // person cancels the run while it is running. That check itself passes.
    let runner = Arc::new(CancelDuringCheck {
        inner: h.runner.clone(),
        seen: AtomicUsize::new(0),
        at: 3,
        hook: OnceLock::new(),
    });
    h.test_runner = Some(runner.clone());
    h.runner.outcomes(&[false, true, true, true]);
    h.implementer.on(
        ImplementPhase::Red,
        &[("tests/invoice.rs", "#[test] fn totals_cents() {}\n")],
    );
    h.implementer.on(
        ImplementPhase::Green,
        &[("src/invoice.rs", "pub fn total() {}\n")],
    );
    let wf = open_delivering(&h);
    let person = h.open();
    let db_path = h.config().dir.join("workflows.sqlite");
    runner
        .hook
        .set(HookCell(Box::new(move || {
            let db = rusqlite::Connection::open(&db_path).unwrap();
            let id: String = db
                .query_row("SELECT workflow_id FROM workflows", [], |r| r.get(0))
                .unwrap();
            let out = person
                .workflow_cancel(
                    json!({"workflow_id": id, "reason": "Invoices are on hold."}),
                    "local:person",
                )
                .unwrap();
            assert_eq!(out["status"], "cancelled", "{out}");
        })))
        .unwrap();
    let main_before = git(&repo, &["rev-parse", "HEAD"]);
    let run = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "INVOICE-9",
                "project_id": "shop",
                "repo_path": repo.to_string_lossy(),
                "brief": "Total invoices in cents.",
                "test_command": ["cargo", "test"],
            }),
            "local:test",
        )
        .unwrap();
    let id = run["workflow_id"].as_str().unwrap();
    assert_eq!(runner.seen.load(Ordering::SeqCst), 3, "{run}");
    let saved = common::status(&h.open(), id);
    assert_eq!(saved["status"], "cancelled", "{saved}");
    // The check that passed after the cancel is not recorded as this run's verification.
    assert!(saved["outputs"]["premerge_check"].is_null(), "{saved}");
    assert!(saved["outputs"]["done_evidence"].is_null(), "{saved}");
    assert!(saved["outputs"]["merge"].is_null(), "{saved}");
    assert!(!h
        .event_types()
        .iter()
        .any(|t| t == "WORKFLOW.PREMERGE.CHECKED" || t == "WORKFLOW.RUN.COMPLETED"));
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), main_before);
    let cancelled = h.events_of("WORKFLOW.RUN.CANCELLED");
    assert_eq!(cancelled.len(), 1);
    assert_eq!(cancelled[0]["reason"], "Invoices are on hold.");
}

/// Acts on review triage once: the earlier blocker was not addressed by the revision.
#[derive(Debug, Default)]
struct UnresolvedOnce {
    seen: Mutex<Vec<tamma_decide::ReviewTriageState>>,
}

impl tamma_decide::DecisionEngine for UnresolvedOnce {
    fn configure(&self, point: &mut tamma_decide::DecisionPoint) {
        if point.id == "P5" {
            point.mode = tamma_decide::DecisionMode::Act;
        }
    }
    fn evaluate(
        &self,
        point: &tamma_decide::DecisionPoint,
        state: &tamma_decide::DecisionState,
    ) -> tamma_decide::Evaluation {
        let mut result = tamma_decide::RulesEngine.evaluate(point, state);
        let tamma_decide::DecisionState::ReviewTriage(tags) = state else {
            return result;
        };
        let first_with_blocker = {
            let mut seen = self.seen.lock().unwrap();
            seen.push(tags.clone());
            tags.prior_blocker_count > 0
                && seen.iter().filter(|s| s.prior_blocker_count > 0).count() == 1
        };
        if first_with_blocker {
            result.answers.insert(
                "addresses_comment_0".into(),
                tamma_decide::Answer::Noul { noul: 0.01 },
            );
            result.chosen_action = tamma_decide::review_triage::action(point, &result.answers)
                .expect("a candidate action")
                .action;
        }
        result
    }
}

#[test]
fn an_unaddressed_blocker_downgraded_by_the_next_review_stays_blocking_for_the_next_revision() {
    let h = Harness::new();
    let decisions = Arc::new(UnresolvedOnce::default());
    let mut cfg = h.config();
    cfg.ports.decisions = decisions.clone();
    let events = h.events.clone();
    let wf = common::open_after_tutorial(
        cfg,
        Arc::new(move |e: &WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    let blocker = json!({"id": "tax-rounding", "severity": "blocking", "category": "correctness",
        "description": "Round tax per line, not per invoice.", "proposedAction": "Round each line."});
    h.agent.push(
        K::Review,
        Scripted::Review {
            verdict: "request_changes".into(),
            issues: vec![blocker],
        },
    );
    // The second review approves the revised plan and keeps the same comment as a minor one.
    h.agent.push(
        K::Review,
        Scripted::Review {
            verdict: "approve".into(),
            issues: vec![
                json!({"id": "tax-rounding", "severity": "minor", "category": "correctness",
                "description": "Round tax per line, not per invoice.",
                "proposedAction": "Round each line."}),
            ],
        },
    );
    let run = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "brief": "Plan invoice tax rounding."}),
            "local:test",
        )
        .unwrap();
    let seen = decisions.seen.lock().unwrap();
    assert_eq!(seen.len(), 3, "{run}");
    assert!(
        seen[1].prior_blocker_count == 1 && seen[1].total_issues == 1,
        "{seen:?}"
    );
    // A stored review carries no reviewer kind or file list (the Review contract has neither),
    // so triage always sees an agent reviewer and no touched file kinds.
    for state in seen.iter() {
        assert_eq!(state.reviewer_kind, tamma_decide::ReviewerKind::Agent);
        assert!(state.file_kinds_touched.is_empty(), "{state:?}");
    }
    // Triage judged the blocker unaddressed: the approval is recorded as another round and the
    // reviewer's minor comment is raised back to blocking under its original id.
    let recorded: Vec<Value> = h
        .events_of("DOCUMENT.REVIEW.RECORDED")
        .iter()
        .map(|e| {
            wf.document_get(json!({"document_id": e["document_id"]}))
                .unwrap()["envelope"]["body"]
                .clone()
        })
        .collect();
    assert_eq!(recorded.len(), 3);
    assert_eq!(recorded[1]["verdict"], "request_changes", "{}", recorded[1]);
    assert_eq!(
        recorded[1]["issues"],
        json!([{"id": "tax-rounding", "severity": "blocking", "category": "correctness",
            "description": "Round tax per line, not per invoice.", "proposedAction": "Round each line."}])
    );
    assert_eq!(recorded[2]["verdict"], "approve");
    // The plan revision after it was asked to fix the same comment.
    let plans: Vec<_> = h
        .agent
        .calls()
        .into_iter()
        .filter(|c| c.document_type == K::Plan)
        .collect();
    assert_eq!(plans.len(), 3, "{run}");
    assert!(plans[2]
        .review_notes
        .iter()
        .any(|n| n.contains("Round tax per line")));
}
