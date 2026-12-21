//! Contract tests for Story D15-6b: Concurrent Orchestrator Flows in Sub-Threads
//! (Excluding Nested Flows).
//!
//! Verifies all three D15-6b deliverables:
//! 1. Concurrent top-level flows: orchestrator starts `requirements` (flow A) and `debug` / a
//!    second flow (flow B) in the same project while A is open -> both run concurrently in
//!    distinct flow sub-threads; `orc:<project>` main thread stays free (no
//!    `WORKFLOW.START.REQUIREMENTS_OPEN` refusal).
//! 2. Nested flow containment: `work` spawns nested `requirements` -> `plan` -> `coding` ->
//!    `debug` -> `ui-test` -> all nested flows share `work`'s single sub-thread
//!    (`subthread_count == 1`, zero extra sub-threads created).
//! 3. Parallel concurrency (Lawh D-9 decided): hardware capacity or user setting governs
//!    concurrent top-level flow sub-threads (no hardcoded cap of 4; 5+ concurrent flows succeed).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use common::Harness;
use serde_json::json;
use tamma_workflows::devruns::{DevStart, Kind};
use tamma_workflows::orc::subthreads::{
    default_subthread_concurrency, MIN_DEFAULT_SUBTHREAD_CONCURRENCY,
};
use tamma_workflows::ports::{ChatReply, PortError, ToolCall};
use tamma_workflows::requirements::stages::{RequirementsModel, RequirementsTurn};
use tamma_workflows::{WorkflowEvent, Workflows};

#[derive(Debug, Default)]
struct VagueRequirementsModel;

impl RequirementsModel for VagueRequirementsModel {
    fn turn(&self, turn: &RequirementsTurn) -> Result<String, PortError> {
        Ok(match turn.stage.as_str() {
            "assess" => json!({
                "score": 0.8,
                "confidence": 0.8,
                "rationale": "Scope needs clarification.",
                "ambiguities": [{"id": "A1", "description": "Who can run this?", "impact": "high"}]
            }),
            "ask" => json!({
                "phase": "questions",
                "questions": [{"text": "Who can run this?", "options": ["Admins", "Everyone"]}]
            }),
            "incorporate" => json!({
                "phase": "resolution",
                "clarifiedRequirement": "Admins only.",
                "remainingAmbiguities": [],
                "resolved": true
            }),
            _ => json!({
                "issueId": "x",
                "criteria": [{
                    "id": "AC-1",
                    "form": "checklist",
                    "statement": "Admins can run the feature.",
                    "asks": ["ASK-1"]
                }],
                "summary": "Admin feature.",
                "outOfScope": [],
                "assumptions": []
            }),
        }
        .to_string())
    }
}

fn open_with_requirements(h: &Harness) -> Workflows {
    let mut cfg = h.config();
    cfg.ports.requirements = Arc::new(VagueRequirementsModel);
    cfg.requirements.gate_work = true;
    cfg.requirements.max_rounds = 3;
    let events = h.events.clone();
    let wf = Workflows::open(
        cfg,
        Arc::new(move |e: &WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf.confirm_caller_test_commands_for_tests();
    h.seed_finished_tutorial();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    wf
}

fn chat_reply(text: &str, tool_calls: Vec<ToolCall>) -> ChatReply {
    ChatReply {
        models: Default::default(),
        text: text.into(),
        tool_calls,
        provider_instance_id: Some("scripted".into()),
        output_tokens: 1,
    }
}

/// D15-6b Deliverable 1:
/// Orchestrator starts flow A (with an open `requirements` run) and flow B (`debug` / second flow)
/// in the same project while A is open -> both run concurrently in distinct sub-threads, and
/// `orc:<project>` main thread stays free without `WORKFLOW.START.REQUIREMENTS_OPEN` refusal.
#[test]
fn concurrent_requirements_and_debug_flows_run_in_distinct_subthreads_while_orc_main_thread_stays_free(
) {
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_requirements(&h);
    let root = Some(("proj".to_owned(), repo.to_string_lossy().into_owned()));

    // 1. User asks for feature A on main thread `orc:proj` -> Orchestrator starts flow A
    //    (which opens a requirements run waiting for answers).
    h.chat.push(chat_reply(
        "Starting flow A.",
        vec![ToolCall {
            tool: "workflow.start".into(),
            args: json!({"definition_id": "adl.plan"}),
        }],
    ));
    h.chat.push(chat_reply("Flow A started.", vec![]));
    let turn_a = wf
        .orc_project_chat_from(
            json!({"project_id": "proj", "text": "Let people export invoices"}),
            "local:test",
            root.clone(),
            true,
        )
        .unwrap();
    let flow_a_id = turn_a["tool_results"][0]["result"]["workflow_id"]
        .as_str()
        .expect("flow A started")
        .to_owned();
    let flow_a_status = wf
        .workflow_status(json!({"workflow_id": flow_a_id}))
        .unwrap();
    let req_a_id = flow_a_status["requirements"]["run_id"]
        .as_str()
        .expect("flow A opened requirements")
        .to_owned();
    let req_a = wf.requirements_get(json!({"run_id": req_a_id})).unwrap();
    assert_eq!(req_a["status"], "active");
    assert_eq!(req_a["waiting_for_you"], true);
    assert_eq!(
        req_a["thread_id"],
        flow_a_id.as_str(),
        "requirements must run in its own flow sub-thread, not orc:<project>"
    );
    assert_ne!(
        req_a["thread_id"], "orc:proj",
        "requirements must never bind to orc:<project>"
    );

    // 2. While flow A's requirements run is STILL OPEN, user asks for flow B on `orc:proj`.
    //    `orc:proj` main thread must stay free (not intercepted by flow A's requirements) and
    //    flow B must start concurrently without `WORKFLOW.START.REQUIREMENTS_OPEN`.
    h.chat.push(chat_reply(
        "Starting flow B.",
        vec![ToolCall {
            tool: "workflow.start".into(),
            args: json!({"definition_id": "adl.plan"}),
        }],
    ));
    h.chat.push(chat_reply("Flow B started.", vec![]));
    let turn_b = wf
        .orc_project_chat_from(
            json!({"project_id": "proj", "text": "Debug the checkout timeout crash"}),
            "local:test",
            root.clone(),
            true,
        )
        .unwrap();
    assert!(
        turn_b["requirements"].is_null(),
        "orc:proj main thread must stay free while flow A requirements is open: {turn_b}"
    );
    let flow_b_result = &turn_b["tool_results"][0];
    assert_eq!(
        flow_b_result["status"], "completed",
        "flow B must not be refused while flow A requirements is open: {flow_b_result}"
    );
    assert_ne!(flow_b_result["code"], "WORKFLOW.START.REQUIREMENTS_OPEN");
    let flow_b_id = flow_b_result["result"]["workflow_id"]
        .as_str()
        .expect("flow B started")
        .to_owned();
    assert_ne!(flow_a_id, flow_b_id);

    // 3. Also start a top-level debug run in the same project while flow A is still open ->
    //    gets its own distinct flow sub-thread (never `orc:proj`, never colliding with flow A).
    let debug_id = wf
        .devrun_start(&DevStart {
            kind: Kind::Debug,
            project_id: "proj".into(),
            thread_id: None,
            work_workflow_id: String::new(),
            work_stage: "standalone".into(),
            parent_run_id: None,
            request: "Debug checkout timeout".into(),
            labels: vec!["bug".into()],
            worktree: repo.clone(),
            origin: "chat".into(),
            request_id: Some("dbg-req-1".into()),
            test_command: None,
            lint_command: None,
            base_oid: None,
            single_session: false,
            direct_fix_reason: None,
        })
        .unwrap();
    let debug_run = wf.devruns_get(json!({"run_id": debug_id})).unwrap();
    assert_eq!(debug_run["thread_id"], debug_id.as_str());
    assert_ne!(debug_run["thread_id"], "orc:proj");
    assert_ne!(debug_run["thread_id"], req_a["thread_id"]);

    // 4. Verify all three distinct sub-threads exist concurrently while flow A stays open,
    //    and `orc:proj` remains responsive to a plain orchestrator conversation.
    let flow_b_status = wf
        .workflow_status(json!({"workflow_id": flow_b_id}))
        .unwrap();
    let subthreads: BTreeSet<&str> = [
        req_a["thread_id"].as_str().unwrap(),
        flow_b_status["flow_thread_id"].as_str().unwrap(),
        debug_run["thread_id"].as_str().unwrap(),
    ]
    .into_iter()
    .collect();
    assert_eq!(subthreads.len(), 3, "distinct sub-threads: {subthreads:?}");
    assert!(!subthreads.contains("orc:proj"));
    assert_eq!(
        wf.requirements_get(json!({"run_id": req_a_id})).unwrap()["status"],
        "active"
    );

    h.chat
        .push(chat_reply("Main project chat is free.", vec![]));
    let free_chat = wf
        .orc_project_chat_from(
            json!({"project_id": "proj", "text": "Thanks, keep me posted on both flows."}),
            "local:test",
            root,
            true,
        )
        .unwrap();
    assert!(free_chat["requirements"].is_null());
    assert_eq!(free_chat["reply"], "Main project chat is free.");
    assert!(
        h.events_of("ORC.TOOL.DENIED")
            .iter()
            .all(|e| e["code"] != "WORKFLOW.START.REQUIREMENTS_OPEN"),
        "no WORKFLOW.START.REQUIREMENTS_OPEN refusal may ever be emitted"
    );
}

/// D15-6b Deliverable 2:
/// `work` spawns nested `requirements` -> `plan` -> `coding` -> `debug` -> `ui-test` (nested
/// child/grandchild flows) -> every nested flow shares `work`'s single sub-thread
/// (`subthread_count == 1`, zero extra sub-threads created).
#[test]
fn nested_flows_inside_work_share_parents_single_subthread() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_requirements(&h);
    let repo_s = repo.to_string_lossy().into_owned();

    // 1. Top-level `work` (`adl.issue-to-pr`) with nested `requirements` gate.
    let work = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "project_id": "proj",
                "repo_path": repo_s,
                "title": "Invoice export",
                "brief": "Let people export invoices",
                "wait": false,
                "requirements": {"origin": "chat", "request_id": "req-work"}
            }),
            "local:test",
        )
        .unwrap();
    let work_id = work["workflow_id"].as_str().unwrap().to_owned();
    assert_eq!(work["flow_thread_id"], work_id.as_str());
    assert!(work.get("parent_workflow_id").is_none());
    let work_req_id = work["requirements"]["run_id"].as_str().unwrap().to_owned();
    let work_req = wf.requirements_get(json!({"run_id": work_req_id})).unwrap();
    assert_eq!(work_req["thread_id"], work_id.as_str());

    let spawns_before_nested = h.events_of("SUBTHREAD.SPAWN.RECORDED").len();

    // 2. Nested `plan` flow started inside `work` (including a nested requirements gate, even if
    //    an explicit different thread_id is passed, nested containment keeps it on `work_id`).
    let nested_plan = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "parent_workflow_id": work_id,
                "title": "Nested plan",
                "brief": "Plan export details",
                "wait": false,
                "requirements": {"origin": "chat", "request_id": "req-nested-plan", "thread_id": "should-be-ignored"}
            }),
            "local:test",
        )
        .unwrap();
    let nested_plan_id = nested_plan["workflow_id"].as_str().unwrap().to_owned();
    assert_eq!(nested_plan["parent_workflow_id"], work_id.as_str());
    assert_eq!(nested_plan["flow_thread_id"], work_id.as_str());
    let nested_plan_req = wf
        .requirements_get(json!({"run_id": nested_plan["requirements"]["run_id"]}))
        .unwrap();
    assert_eq!(nested_plan_req["thread_id"], work_id.as_str());
    let nested_plan_tree = wf.workflow_tree(&nested_plan_id).unwrap();
    assert_eq!(nested_plan_tree["root"]["thread_id"], work_id.as_str());

    // 3. Nested `coding` devrun inside `work`.
    let coding_id = wf
        .devrun_start(&DevStart {
            kind: Kind::Coding,
            project_id: "proj".into(),
            thread_id: None,
            work_workflow_id: work_id.clone(),
            work_stage: "implement/coding".into(),
            parent_run_id: None,
            request: "Implement export".into(),
            labels: vec![],
            worktree: repo.clone(),
            origin: "chat".into(),
            request_id: Some("coding-1".into()),
            test_command: None,
            lint_command: None,
            base_oid: None,
            single_session: false,
            direct_fix_reason: None,
        })
        .unwrap();
    let coding = wf.devruns_get(json!({"run_id": coding_id})).unwrap();
    assert_eq!(coding["thread_id"], work_id.as_str());

    // 4. Nested grandchild child flow (`ui-test` / `adl.triage`) started inside `nested_plan` ->
    //    must still resolve all the way to root `work_id`!
    let nested_ui = wf
        .workflow_start(
            json!({
                "definition_id": "adl.triage",
                "project_id": "proj",
                "parent_workflow_id": nested_plan_id,
                "title": "Nested ui-test",
                "brief": "Verify export UI",
                "wait": false
            }),
            "local:test",
        )
        .unwrap();
    let nested_ui_id = nested_ui["workflow_id"].as_str().unwrap().to_owned();
    assert_eq!(nested_ui["parent_workflow_id"], nested_plan_id.as_str());
    assert_eq!(nested_ui["flow_thread_id"], work_id.as_str());

    // 5. All nested flows share `work`'s single flow sub-thread (`subthread_count == 1`), and
    //    zero new `SUBTHREAD.SPAWN.RECORDED` events were created for any nested flow.
    let flow_subthreads: BTreeSet<&str> = [
        work["flow_thread_id"].as_str().unwrap(),
        work_req["thread_id"].as_str().unwrap(),
        nested_plan["flow_thread_id"].as_str().unwrap(),
        nested_plan_req["thread_id"].as_str().unwrap(),
        coding["thread_id"].as_str().unwrap(),
        nested_ui["flow_thread_id"].as_str().unwrap(),
    ]
    .into_iter()
    .collect();
    assert_eq!(
        flow_subthreads.len(),
        1,
        "all nested flows must share work's single sub-thread: {flow_subthreads:?}"
    );
    assert!(flow_subthreads.contains(work_id.as_str()));
    assert_eq!(
        h.events_of("SUBTHREAD.SPAWN.RECORDED").len(),
        spawns_before_nested,
        "nested child flows must never spawn extra sub-threads"
    );
    assert!(
        h.events_of("SUBTHREAD.SPAWN.RECORDED")
            .iter()
            .all(|e| e["workflowId"] != nested_plan_id.as_str()
                && e["workflowId"] != nested_ui_id.as_str()),
        "no SUBTHREAD.SPAWN.RECORDED may reference a nested child workflow"
    );

    // 6. Cross-project parent_workflow_id is rejected cleanly.
    let cross = wf.workflow_start(
        json!({
            "definition_id": "adl.triage",
            "project_id": "other-proj",
            "parent_workflow_id": work_id,
            "brief": "Cross project attempt",
            "wait": false
        }),
        "local:test",
    );
    assert!(cross.is_err(), "cross-project nested parent must fail");
}

/// D15-6b Deliverable 3 (Lawh D-9 decided):
/// Hardware capacity or user setting governs concurrent top-level flow sub-threads (no hardcoded
/// cap of 4); 5+ concurrent top-level background sub-threads and 5+ concurrent top-level flows
/// run concurrently in the same project.
#[test]
fn five_plus_concurrent_top_level_subthreads_permitted_by_hardware_or_user_setting() {
    let (h, repo) = Harness::new().with_git();
    let wf = open_with_requirements(&h);
    let root = Some(("proj".to_owned(), repo.to_string_lossy().into_owned()));

    // Hardware-derived default is >= 8 (never capped at 4).
    let hw_default = default_subthread_concurrency();
    assert!(hw_default >= MIN_DEFAULT_SUBTHREAD_CONCURRENCY);
    assert_eq!(wf.max_concurrent_subthreads(), hw_default);

    // Install a recording side-quest runner that keeps all launched background sub-threads live.
    let live_quests: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let sink = live_quests.clone();
    wf.set_side_quest_runner(Arc::new(move |project, id| {
        sink.lock().unwrap().push((project, id));
    }));

    // Launch 6 concurrent live background sub-threads across 2 turns (3 per turn <= MAX_TOOL_CALLS)
    // under the default hardware limit — 5th and 6th must succeed (no hardcoded cap of 4!).
    for batch_idx in 0..2 {
        let calls: Vec<ToolCall> = (0..3)
            .map(|i| {
                let n = batch_idx * 3 + i + 1;
                ToolCall {
                    tool: "background_agent".into(),
                    args: json!({"title": format!("Flow {n}"), "task": format!("Analyze flow {n}")}),
                }
            })
            .collect();
        h.chat.push(chat_reply("Launching batch.", calls));
        h.chat.push(chat_reply("Launched.", vec![]));
        let out = wf
            .orc_project_chat_from(
                json!({"project_id": "proj", "text": format!("Start batch {batch_idx}")}),
                "local:test",
                root.clone(),
                true,
            )
            .unwrap();
        let results = out["tool_results"].as_array().unwrap();
        assert_eq!(results.len(), 3, "{out}");
        for r in results {
            assert_eq!(
                r["status"], "completed",
                "5th+ concurrent sub-thread must not be rejected under default concurrency: {r}"
            );
            assert_eq!(r["result"]["state"], "running", "{r}");
        }
    }
    assert_eq!(
        live_quests.lock().unwrap().len(),
        6,
        "all 6 concurrent sub-threads must be live simultaneously"
    );

    // User setting can tighten or raise the cap dynamically at runtime.
    wf.set_max_concurrent_subthreads(Some(6));
    assert_eq!(wf.max_concurrent_subthreads(), 6);
    h.chat.push(chat_reply(
        "Trying 7th.",
        vec![ToolCall {
            tool: "background_agent".into(),
            args: json!({"title": "Flow 7", "task": "Over configured 6"}),
        }],
    ));
    h.chat.push(chat_reply("At user cap.", vec![]));
    let over = wf
        .orc_project_chat_from(
            json!({"project_id": "proj", "text": "Start 7th"}),
            "local:test",
            root.clone(),
            true,
        )
        .unwrap();
    assert_eq!(over["tool_results"][0]["status"], "denied", "{over}");
    assert!(over["tool_results"][0]["reason"]
        .as_str()
        .unwrap()
        .contains("6 background threads"));

    // Raising the user setting to 7 immediately permits the 7th concurrent sub-thread.
    wf.set_max_concurrent_subthreads(Some(7));
    h.chat.push(chat_reply(
        "Starting 7th.",
        vec![ToolCall {
            tool: "background_agent".into(),
            args: json!({"title": "Flow 7", "task": "Allowed under raised cap"}),
        }],
    ));
    h.chat.push(chat_reply("Started 7th.", vec![]));
    let seventh = wf
        .orc_project_chat_from(
            json!({"project_id": "proj", "text": "Start 7th now"}),
            "local:test",
            root.clone(),
            true,
        )
        .unwrap();
    assert_eq!(
        seventh["tool_results"][0]["status"], "completed",
        "{seventh}"
    );
    assert_eq!(live_quests.lock().unwrap().len(), 7);

    // Clearing the override reverts to hardware capacity.
    wf.set_max_concurrent_subthreads(None);
    assert_eq!(wf.max_concurrent_subthreads(), hw_default);

    // Also verify 6 concurrent top-level flows with open requirements runs all execute in
    // 6 distinct flow sub-threads in the same project while `orc:proj` stays free.
    let mut flow_threads = BTreeSet::new();
    for i in 1..=6 {
        h.chat.push(chat_reply(
            "Starting flow.",
            vec![ToolCall {
                tool: "workflow.start".into(),
                args: json!({"definition_id": "adl.plan"}),
            }],
        ));
        h.chat.push(chat_reply("Started.", vec![]));
        let out = wf
            .orc_project_chat_from(
                json!({"project_id": "proj", "text": format!("Build concurrent feature #{i}")}),
                "local:test",
                root.clone(),
                true,
            )
            .unwrap();
        assert!(out["requirements"].is_null(), "orc:proj stayed free");
        let started = &out["tool_results"][0];
        assert_eq!(started["status"], "completed", "flow #{i}: {started}");
        let wf_id = started["result"]["workflow_id"].as_str().unwrap();
        let status = wf.workflow_status(json!({"workflow_id": wf_id})).unwrap();
        let req_thread = status["requirements"]["thread_id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(req_thread, wf_id);
        assert_ne!(req_thread, "orc:proj");
        flow_threads.insert(req_thread);
    }
    assert_eq!(flow_threads.len(), 6);
    let open_reqs = wf
        .requirements_list(json!({"project_id": "proj", "open_only": true}))
        .unwrap();
    assert_eq!(open_reqs["runs"].as_array().unwrap().len(), 6);
}
