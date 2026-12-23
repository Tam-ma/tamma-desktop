//! Public adapters used by the local and hosted workflow drivers.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use common::Harness;
use serde_json::json;
use tamma_workflows::devruns::Kind;

#[test]
fn the_cloud_permission_check_reads_the_saved_dial_at_the_action_threshold() {
    let h = Harness::new();
    let levels = h.open().governance_tutorial_levels().unwrap();
    let action = levels["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "doc.accept.plan")
        .unwrap();
    let level = action["level"].as_u64().unwrap();
    for (dial, automated) in [(level - 1, false), (level, true)] {
        h.open()
            .governance_dial_set(json!({"value":dial}), "local:test")
            .unwrap();
        let wf = h.open();
        assert_eq!(u64::from(wf.effective_dial()), dial);
        assert_eq!(
            u64::from(wf.effective_autonomy_policy().unwrap().global_dial),
            dial
        );
        for key in ["doc.accept.plan", "document-type:plan"] {
            assert_eq!(wf.action_auto_allowed(key), automated);
            assert_eq!(
                wf.authorize_cloud_action(None, key, "Accept plan", || false)
                    .unwrap(),
                automated
            );
        }
    }
}

#[test]
fn missing_test_command_reports_the_same_card_and_gate_in_status_and_events() {
    let h = Harness::new();
    let wf = h.open();
    for task in [None, Some("card-1")] {
        let status = wf.test_command_not_done("project", task).unwrap();
        let event = h.events_of("TEST_COMMAND.RUN.NOT_DONE").pop().unwrap();
        assert_eq!(event["project_id"], "project");
        assert_eq!(event["task_id"], json!(task));
        assert_eq!(status["test_command"]["task_id"], event["task_id"]);
        assert_eq!(status["failed_checks"], event["failed_checks"]);
        assert_eq!(status["status"], "not_done");
        assert_eq!(status["message"], event["message"]);
        assert!(status["run_id"].is_null());
    }
}

#[test]
fn a_missing_dev_run_has_no_status_regardless_of_its_prefix() {
    let h = Harness::new();
    let wf = h.open();
    for id in [
        "unknown".into(),
        format!("{}absent", Kind::Debug.prefix()),
        format!("{}absent", Kind::Coding.prefix()),
    ] {
        assert_eq!(wf.devrun_status(&id).unwrap(), None, "{id}");
    }
}

#[derive(Default)]
struct RecordingCloud(std::sync::Mutex<Option<tamma_workflows::engine::WorkflowRow>>);
impl tamma_workflows::service::CloudPlanner for RecordingCloud {
    fn enabled(&self) -> tamma_workflows::Result<bool> {
        Ok(true)
    }
    fn validate_request(&self, _: &str) -> tamma_workflows::Result<()> {
        Ok(())
    }
    fn start(
        &self,
        row: &tamma_workflows::engine::WorkflowRow,
        _: &str,
    ) -> tamma_workflows::Result<String> {
        *self.0.lock().unwrap() = Some(row.clone());
        Ok("cloud-run".into())
    }
    fn status(&self, _: &str) -> tamma_workflows::Result<String> {
        Ok("completed".into())
    }
    fn cancel(&self, _: &str) -> tamma_workflows::Result<()> {
        Ok(())
    }
}

fn cloud_run() -> (
    Harness,
    std::path::PathBuf,
    tamma_workflows::Workflows,
    tamma_workflows::engine::WorkflowRow,
) {
    use std::sync::Arc;
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    let cloud = Arc::new(RecordingCloud::default());
    wf.set_cloud_planner(cloud.clone());
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    wf.workflow_start(
        json!({
            "definition_id":"tamma-ai.issue-to-pr", "repo_path":repo, "project_id":"shop",
            "brief":"Add greeting.", "title":"Add greeting"
        }),
        "local:test",
    )
    .unwrap();
    let row = cloud.0.lock().unwrap().clone().unwrap();
    (h, repo, wf, row)
}

#[test]
fn the_cloud_review_and_evidence_refer_to_the_sealed_worktree() {
    let (h, repo, wf, row) = cloud_run();
    let id = &row.workflow_id;
    let tree = wf.cloud_worktree(&row).unwrap();
    assert_ne!(tree, repo);
    assert_eq!(wf.cloud_worktree(&row).unwrap(), tree);
    std::fs::write(tree.join("greeting.txt"), "hello\n").unwrap();
    let change = wf.cloud_commit(&row, "turn-1").unwrap();
    assert!(wf.cloud_checkout_matches(&row, &change));
    wf.cloud_sync(&row, Some(&change)).unwrap();
    assert!(wf.cloud_checkout_matches(&row, &change));
    std::fs::write(tree.join("greeting.txt"), "edited after review\n").unwrap();
    assert!(!wf.cloud_checkout_matches(&row, &change));
    assert!(!repo.join("greeting.txt").exists());
    wf.record_cloud_plan(&row, vec!["Add greeting".into()])
        .unwrap();
    let issues = [
        json!({"text":"Handle an empty grid.","severity":"major"}),
        json!({"text":"Name the sort order.","severity":null}),
    ];
    wf.record_cloud_review(&row, false, &issues).unwrap();
    let reopened = h.open();
    let status = common::status(&reopened, id);
    assert_eq!(
        status["outputs"]["cloud_plan"]["tasks"],
        json!(["Add greeting"])
    );
    assert_eq!(
        status["outputs"]["cloud_review"],
        json!({"verdict":"request_changes","open_comments":2,"issues":issues})
    );
    let link = reopened.worktree_link(id).unwrap().unwrap();
    assert_eq!(link.run_id, *id);
    assert_eq!(link.project_id.as_deref(), Some("shop"));
    assert_eq!(reopened.run_original_checkout(id), Some(repo));
    assert!(reopened
        .run_revisions(id)
        .contains(&change["head"].as_str().unwrap().to_string()));
    let evidence = reopened
        .keep_live_evidence(id, "verification", "1 check passed")
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(evidence.join("live/verification.txt")).unwrap(),
        "1 check passed"
    );
}

#[test]
fn each_projects_peer_inbox_sees_its_side_of_the_same_delivery_after_restart() {
    use std::sync::Arc;
    use tamma_workflows::orc::peer::LocalOnlyPeerTransport;
    let h = Harness::new();
    let wf = h.open();
    let folder = h.base.clone();
    wf.set_project_folder(Arc::new(move |_| Ok(Some(folder.clone()))));
    wf.set_peer_transport(Arc::new(LocalOnlyPeerTransport::with_name("workstation")));
    wf.governance_dial_set(json!({"value":95}), "local:test")
        .unwrap();
    let sent=wf.orc_peer_send(json!({"message_id":"peer-1","from_project_id":"alpha","to_project_id":"beta","text":"Which version?"}),"orc:alpha:1").unwrap();
    assert_eq!(sent["state"], "acked");
    drop(wf);
    let wf = h.open();
    let replay = wf
        .orc_peer_ingest_ack(json!({"project_id":"alpha","message_id":"peer-1","acked_at":"later"}))
        .unwrap();
    assert_eq!(replay["acked_at"], sent["acked_at"]);
    assert_eq!(replay["replayed"], true);
    for (project, direction) in [("alpha", "outbound"), ("beta", "inbound")] {
        let list = wf.orc_peer_messages(json!({"project_id":project})).unwrap();
        let messages = list["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["direction"], direction);
        assert_eq!(messages[0]["from_computer"], "workstation");
        assert_eq!(messages[0]["message_id"], "peer-1");
        assert_eq!(messages[0]["text"], "Which version?");
    }
    assert_eq!(
        wf.orc_peer_ingest_ack(json!({"project_id":"beta","message_id":"peer-1"}))
            .unwrap_err()
            .code,
        tamma_core::ErrorCode::NotFound
    );
}

#[test]
fn creating_a_workflow_service_under_a_state_root_uses_its_workflows_store() {
    use tamma_core::{agent_pids::AgentPidRegistry, StateRoot};
    use tamma_workflows::{Workflows, WorkflowsConfig};
    let h = Harness::new();
    let root = StateRoot::open(&h.base.join("custom-state")).unwrap();
    let cfg = WorkflowsConfig::for_state_root(&root, AgentPidRegistry::new());
    let wf = Workflows::open(cfg, tamma_workflows::null_sink()).unwrap();
    assert_eq!(wf.config().state_root.as_deref(), Some(root.path()));
    assert!(root.path().join("workflows/workflows.sqlite").is_file());
    wf.faults().arm("example", 2);
    assert_eq!(wf.faults().remaining("example"), 2);
    wf.faults().clear();
    assert_eq!(wf.faults().remaining("example"), 0);
}

#[test]
fn preview_validation_rejects_an_external_origin_before_launching_a_command() {
    use tamma_workflows::visual_verify::start_preview_command;
    let h = Harness::new();
    let registry = tamma_core::agent_pids::AgentPidRegistry::new();
    for (url, expected) in [
        ("https://example.invalid", "not a loopback"),
        ("http://127.0.0.1:3000", "empty"),
    ] {
        let error = start_preview_command(&h.base, &[], Some(url.into()), &registry)
            .err()
            .unwrap();
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn a_replayed_outbox_event_is_read_from_the_store_exactly_once() {
    let h = Harness::new();
    let root = tamma_core::StateRoot::open(&h.base.join("event-store")).unwrap();
    let store = tamma_store::Store::open(&root, Default::default()).unwrap();
    let sink = tamma_workflows::store_sink(store.clone());
    let event = tamma_workflows::WorkflowEvent {
        key: uuid::Uuid::now_v7(),
        event_type: "WORKFLOW.RUN.RESUMED".into(),
        payload: json!({"workflow_id":"wf-1"}),
        tags: vec![("workflowId".into(), "wf-1".into())],
    };
    sink(&event).unwrap();
    sink(&event).unwrap();
    let page = store
        .read_page(&serde_json::from_value(json!({})).unwrap())
        .unwrap();
    assert_eq!(page.events.len(), 1);
    assert_eq!(page.events[0].payload, event.payload);
    assert_eq!(page.events[0].tag("workflowId"), Some("wf-1"));
}

#[test]
fn the_agent_channel_resolves_a_live_workflows_project_and_releases_it_on_shutdown() {
    use std::sync::Arc;
    use tamma_providers::turns::AgentChannel;
    let h = Harness::new();
    let wf = Arc::new(h.open());
    let run=wf.workflow_start(json!({"definition_id":"adl.plan","issue_id":"ISSUE-1","project_id":"shop","brief":"Plan it."}),"local:test").unwrap();
    let id = run["workflow_id"].as_str().unwrap();
    let bridge = tamma_workflows::orc::agent::AgentChannelBridge::start(&wf);
    assert_eq!(bridge.project_for(id).as_deref(), Some("shop"));
    drop(wf);
    assert_eq!(bridge.project_for(id), None);
}

#[test]
fn a_dev_run_is_queued_by_its_own_id_and_reports_its_persisted_status() {
    use std::sync::Arc;
    use tamma_workflows::devruns::{stages::ScriptedDevAgent, DevStart};
    let (mut h, repo) = Harness::new().with_git();
    assert!(!h.open().devruns_ready());
    h.dev_agent = Some(ScriptedDevAgent::new());
    let wf = h.open();
    assert!(wf.devruns_ready());
    let (tx, rx) = std::sync::mpsc::channel();
    wf.set_kicker(Arc::new(move |id| tx.send(id).unwrap()));
    for kind in [Kind::Coding, Kind::Debug] {
        let id = wf
            .devrun_start(&DevStart {
                kind,
                project_id: "shop".into(),
                thread_id: None,
                work_workflow_id: "work".into(),
                work_stage: kind.as_str().into(),
                parent_run_id: None,
                request: "Report readiness".into(),
                labels: vec![],
                worktree: repo.clone(),
                origin: "chat".into(),
                request_id: None,
                test_command: None,
                lint_command: None,
                base_oid: None,
                single_session: false,
                direct_fix_reason: None,
            })
            .unwrap();
        wf.devrun_kick(&id);
        assert_eq!(rx.try_recv().unwrap(), id);
        assert_eq!(
            wf.devrun_status(&id).unwrap(),
            Some(("active".into(), None))
        );
        assert!(!wf.resume_backoff(&id).unwrap());
    }
}

#[test]
fn intake_done_requires_a_terminal_verified_intake_in_the_same_project() {
    use tamma_workflows::issues::IssueRef;
    let h = Harness::new();
    let wf = h.open();
    let issue = IssueRef::parse("local#42").unwrap();
    let key = tamma_workflows::intake::intake_key(&issue);
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    for (state, done, visible) in [
        ("running", 0, false),
        ("running", 1, false),
        ("done", 0, false),
        ("done", 1, true),
    ] {
        db.execute("INSERT OR REPLACE INTO intakes
            (intake_id, project_id, issue, tracker, verdict, state, done, origin, created_at, updated_at)
            VALUES ('intake','shop',?1,'local','work',?2,?3,'chat','now','now')",rusqlite::params![key,state,done]).unwrap();
        assert_eq!(wf.intake_done("shop", &issue).unwrap(), visible);
        assert!(!wf.intake_done("another", &issue).unwrap());
    }
}

#[test]
fn accepted_requirements_supply_the_local_brief_and_the_remote_handoff() {
    let (h, _, wf, mut row) = cloud_run();
    assert!(wf.requirements_brief(&row).unwrap().is_none());
    assert!(wf.requirements_handoff(&row).unwrap().is_none());
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute_batch("INSERT INTO requirements_runs
        (run_id, workflow_id, engine, project_id, thread_id, wire_thread_id, origin,
         status, phase, stage, waiting_for, max_rounds, started_at_ms, updated_at_ms)
        VALUES ('req-1','desktop-requirements','brain','shop','thread-1','opaque-thread','chat','completed','done','approve','none',1,0,0);
        INSERT INTO requirements_data(run_id,request,document) VALUES ('req-1','Add greeting','## Acceptance criteria
- AC-1: Greets the reader.');").unwrap();
    row.params["requirements"] = json!({"state":"accepted","run_id":"req-1","engine":"brain","next_workflow_id":"desktop-issue-cycle"});
    let handoff = wf.requirements_handoff(&row).unwrap().unwrap();
    assert_eq!(handoff.context.thread_id, "opaque-thread");
    assert_eq!(handoff.next_workflow_id, "desktop-issue-cycle");
    let brief = wf.requirements_brief(&row).unwrap().unwrap();
    assert!(brief.contains("Add greeting."));
    assert!(brief.contains("AC-1: Greets the reader."));
    row.params["requirements"]["engine"] = json!("local");
    assert!(wf.requirements_handoff(&row).unwrap().is_none());
    assert_eq!(wf.requirements_brief(&row).unwrap(), Some(brief));
}

#[test]
fn a_cloud_delivery_cancelled_after_verification_performs_no_forge_effect() {
    let (h, _, wf, mut row) = cloud_run();
    let tree = wf.cloud_worktree(&row).unwrap();
    std::fs::write(tree.join("feature.txt"), "ready").unwrap();
    let change = wf.cloud_commit(&row, "turn-1").unwrap();
    row.outputs.insert(
        "premerge_check".into(),
        json!({"revision":change["head"],"passed":true}),
    );
    assert!(!wf.cloud_deliver(&row, &change, || true).unwrap());
    assert!(h.forge.performed().is_empty());
}

#[test]
fn only_active_unaccepted_screen_findings_block_the_run() {
    let (_, _, wf, mut row) = cloud_run();
    let dir = wf.visual_verify_artifacts_dir(&row.workflow_id);
    assert!(dir.ends_with(format!("artifacts/{}/visual-verify", row.workflow_id)));
    for (skipped, accepted, severity, blocks) in [
        (false, false, "blocking", true),
        (true, false, "blocking", false),
        (false, true, "blocking", false),
        (false, false, "warning", false),
    ] {
        row.outputs.insert("visual_verify".into(),json!({
            "blocks_completion": true, "skipped": skipped,
            "findings": [{"severity":severity, "message":"Missing confirmation", "accepted":accepted}]
        }));
        assert_eq!(
            tamma_workflows::visual_verify::blocks_completion(&row),
            blocks
        );
    }
}

#[test]
fn clearing_a_triage_marker_keeps_other_labels_and_is_idempotent() {
    use tamma_workflows::issues::{IssueRef, RecordingIssues};
    let h = Harness::new();
    let wf = h.open();
    let issues = RecordingIssues::new();
    issues.add(serde_json::from_value(json!({
        "tracker":"github", "reference":"acme/app#1", "title":"Fix readiness", "body":"",
        "state":"open", "labels":["bug"], "comments":[], "linked_prs":[], "url":"", "updated_at":"now"
    })).unwrap());
    wf.set_issue_tracker(issues.clone());
    let issue = IssueRef::parse("acme/app#1").unwrap();
    assert!(wf
        .triage_marker_set("shop", &issue, "cell-1", None)
        .unwrap()
        .is_some());
    assert!(issues.issue("acme/app#1").unwrap().triaging);
    assert!(wf.triage_marker_clear("cell-1").unwrap());
    assert!(!wf.triage_marker_clear("cell-1").unwrap());
    assert_eq!(issues.issue("acme/app#1").unwrap().labels, ["bug"]);
    assert!(wf.triage_marker_for_run("cell-1").unwrap().is_none());
}

fn scripted_hub(h: &Harness) -> std::sync::Arc<tamma_providers::ProviderHub> {
    use tamma_providers::{drivers::ScriptedFactory, AmbientEnv, HubConfig, ProviderHub};
    let mut cfg = HubConfig::new(h.base.join("providers"));
    cfg.factory = ScriptedFactory::new();
    cfg.ambient = AmbientEnv::Fixed(Vec::new());
    std::sync::Arc::new(
        ProviderHub::open(
            cfg,
            std::sync::Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    )
}

#[test]
fn requirements_turns_report_shutdown_before_contacting_a_provider() {
    use std::sync::Arc;
    use tamma_workflows::requirements::stages::{RequirementsModel, RequirementsTurn};
    let h = Harness::new();
    let turns = Arc::new(tamma_providers::turns::ActiveTurnRegistry::new(Arc::new(
        |_| {},
    )));
    let model = tamma_workflows::ports::HubRequirements::new(scripted_hub(&h), turns.clone());
    turns.cancel_all();
    let error = model
        .turn(&RequirementsTurn {
            op_id: "op".into(),
            live_turn_id: None,
            workflow_id: "wf".into(),
            project_id: "proj".into(),
            cwd: None,
            approval_policy: Default::default(),
            stage: "assess".into(),
            action: "assess".into(),
            brain_role: None,
            prompt: "Assess readiness.".into(),
        })
        .unwrap_err();
    assert_eq!(
        error.reason.as_deref(),
        Some(tamma_workflows::ports::DAEMON_STOPPING)
    );
}

#[test]
fn switching_a_thread_consults_the_registered_project_before_selecting_an_account() {
    use std::sync::Arc;
    use tamma_workflows::tools::{ThreadSwitchSource, ToolCaller};
    struct ProjectThreads(Arc<tamma_providers::ProviderHub>);
    impl ThreadSwitchSource for ProjectThreads {
        fn role(&self, project: &str, thread: &str) -> tamma_workflows::Result<String> {
            if project == "shop" && thread == "thread-1" {
                Ok("developer".into())
            } else {
                Err(tamma_workflows::WorkflowError::not_found(
                    "No such project thread",
                ))
            }
        }
        fn switch(
            &self,
            route: tamma_providers::hub::SwitchRouteSpec,
        ) -> tamma_workflows::Result<serde_json::Value> {
            self.0
                .switch_route(route)
                .map_err(|e| tamma_workflows::WorkflowError::invalid(e.to_string()))
        }
    }
    let h = Harness::new();
    let mut cfg = h.config();
    let hub = scripted_hub(&h);
    hub.register(
        serde_json::from_value(json!({
            "instance_id": "ranked", "driver": "claude", "account_home": "isolated", "models": ["m"]
        }))
        .unwrap(),
    )
    .unwrap();
    hub.set_chain(
        serde_json::from_value(json!({"chain": {
            "id": "developer", "scope": {"role": "developer"},
            "entries": [{"instance_id":"ranked","model":"m"}]
        }}))
        .unwrap(),
    )
    .unwrap();
    cfg.ports.hub = Some(hub.clone());
    let wf = common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap();
    wf.set_thread_switch_source(Arc::new(ProjectThreads(hub.clone())));
    let caller = ToolCaller::Person {
        project_id: "other".into(),
        principal: "local:test".into(),
        confirmed: true,
    };
    let error = wf
        .builtin_tool_call(
            &caller,
            "provider.switch",
            json!({"target_kind":"thread","thread_id":"thread-1","next_fallback":true}),
        )
        .unwrap_err();
    assert_eq!(error.code, tamma_core::ErrorCode::NotFound);

    let owner = ToolCaller::Person {
        project_id: "shop".into(),
        principal: "local:test".into(),
        confirmed: true,
    };
    let switched = wf
        .builtin_tool_call(
            &owner,
            "provider.switch",
            json!({
                "target_kind":"thread", "thread_id":"thread-1", "next_fallback":true,
                "context":{"summary":"Continue the readiness check."}
            }),
        )
        .unwrap();
    assert_eq!(switched["status"], "completed");
    hub.run_turn(
        serde_json::from_value(json!({
            "workflow_id":"thread-1", "project_id":"shop", "role":"developer", "input":"Continue."
        }))
        .unwrap(),
    )
    .unwrap();
    let lineage = hub.lineage("thread-1").unwrap();
    assert_eq!(lineage.project_id.as_deref(), Some("shop"));
    assert_eq!(lineage.handoffs[0].target_instance_id, "ranked");
    assert_eq!(
        lineage.handoffs[0]
            .supplied_context
            .as_ref()
            .unwrap()
            .summary
            .as_deref(),
        Some("Continue the readiness check.")
    );
}

#[test]
fn orchestrator_commands_read_the_records_the_workflow_services_persist() {
    use tamma_workflows::documents::{examples::valid_example, DocumentTypeKey};
    use tamma_workflows::ports::{ChatReply, ToolCall};

    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    let started = wf
        .workflow_start(
            json!({
                "definition_id":"adl.plan", "project_id":"shop", "issue_id":"ISSUE-1", "wait":false
            }),
            "local:test",
        )
        .unwrap();
    let run = json!({"workflow_id":started["workflow_id"]});
    let registered = wf
        .document_register(json!({
            "document_type":"plan", "body":valid_example(DocumentTypeKey::Plan)
        }))
        .unwrap();
    let doc = json!({"document_id":registered["document"]["envelope"]["documentId"]});
    wf.schedule_create(
        json!({
            "schedule_id":"nightly", "project_id":"shop", "definition_id":"adl.plan",
            "trigger":{"kind":"cron","expr":"0 3 * * *"}
        }),
        "local:test",
    )
    .unwrap();

    let call = |name: &str, args: serde_json::Value| {
        h.chat.push(ChatReply {
            text: "Reading workflow state.".into(),
            tool_calls: vec![ToolCall {
                tool: name.into(),
                args,
            }],
            models: Default::default(),
            provider_instance_id: None,
            output_tokens: 1,
        });
        let turn = wf
            .orc_chat(
                json!({"text":"Check the project state.", "project_id":"shop"}),
                "local:test",
            )
            .unwrap();
        let answer = &turn["tool_results"][0];
        assert_eq!(answer["tool"], name, "{turn}");
        assert_eq!(answer["status"], "completed", "{answer}");
        answer["result"].clone()
    };
    let list_filter = json!({"limit":10});
    for (name, args, expected) in [
        (
            "workflow.list",
            list_filter.clone(),
            wf.workflow_list(list_filter).unwrap(),
        ),
        (
            "workflow.status",
            run.clone(),
            wf.workflow_status(run.clone()).unwrap(),
        ),
        (
            "document.lineage",
            doc.clone(),
            wf.document_lineage(doc).unwrap(),
        ),
        (
            "schedule.list",
            json!({}),
            wf.schedule_list(json!({})).unwrap(),
        ),
        (
            "governance.dial.get",
            json!({}),
            wf.governance_dial_get().unwrap(),
        ),
        ("provider.accounts", json!({}), json!({"accounts":[]})),
    ] {
        assert_eq!(call(name, args), expected, "{name}");
    }
    let resumed = call(
        "workflow.resume",
        json!({
            "workflow_id":run["workflow_id"], "wait":false,
            "context":{"summary":"The reviewer requested an additional check."}
        }),
    );
    assert_eq!(resumed["workflow_id"], run["workflow_id"]);
    let saved = wf.workflow_status(run).unwrap();
    assert_eq!(
        saved["outputs"]["supplied_context"]["summary"],
        "The reviewer requested an additional check."
    );
}

/// A row bound to a run is never bound to another behind its back: binding again names the
/// run the caller read on the row (a continuation's previous run), or the same run (#1099).
#[test]
fn a_bound_row_is_never_bound_to_another_run_behind_its_back() {
    let (_h, _, wf, row) = cloud_run();
    let id = row.workflow_id.as_str();
    let bound = |wf: &tamma_workflows::Workflows| {
        wf.workflow_row(id).unwrap().outputs["cloud_binding"]["run_id"]
            .as_str()
            .map(str::to_owned)
    };
    let before = bound(&wf);
    wf.bind_cloud_workflow_run(id, "issue-to-pr", "run-a", true, before.as_deref())
        .unwrap();
    // The same run again: a replay, kept.
    wf.bind_cloud_workflow_run(id, "issue-to-pr", "run-a", true, None)
        .unwrap();
    // Another run, without naming the one it replaces: refused, the row keeps its run.
    let e = wf
        .bind_cloud_workflow_run(id, "issue-to-pr", "run-b", true, None)
        .unwrap_err();
    assert_eq!(e.code, tamma_core::ErrorCode::Conflict);
    // Naming a run the row is not bound to is refused too.
    let e = wf
        .bind_cloud_workflow_run(id, "issue-to-pr", "run-b", true, Some("run-x"))
        .unwrap_err();
    assert_eq!(e.code, tamma_core::ErrorCode::Conflict);
    assert_eq!(bound(&wf).as_deref(), Some("run-a"));
    // A continuation names the run it replaces.
    wf.bind_cloud_workflow_run(id, "issue-to-pr", "run-b", true, Some("run-a"))
        .unwrap();
    assert_eq!(bound(&wf).as_deref(), Some("run-b"));
}

/// A Tamma AI start of work sends the origin, thread and request its requirements came from,
/// or else the origin its start had; never `chat` for an issue or a connector, and only salted
/// ids (#1099).
#[test]
fn a_cloud_start_sends_the_origin_of_its_work_and_only_salted_ids() {
    let (h, _, wf, mut row) = cloud_run();
    let salted = |ctx: &tamma_workflows::requirements::RunContext| {
        for (v, prefix) in [
            (Some(&ctx.thread_id), "t-"),
            (ctx.project_id.as_ref(), "p-"),
            (ctx.request_id.as_ref(), "r-"),
        ] {
            let v = v.expect("a salted id");
            assert!(v.starts_with(prefix) && v.len() == 34, "not a salted id");
            assert!(
                !v.contains("shop") && !v.contains("billing"),
                "a name leaked"
            );
        }
    };
    // Started by `brain.run.start` (also when its run is started again): an issue.
    row.params["started_by"] = json!("brain.run.start");
    row.params["input"] = json!({"original_request": "Add greeting."});
    let ctx = wf.cloud_run_context(&row).unwrap();
    assert_eq!(ctx.origin, "issue");
    salted(&ctx);
    let own = ctx.thread_id.clone();
    // Proposed by the Orchestrator in chat: chat.
    row.params["started_by"] = json!("orc:shop:orc-1");
    let ctx = wf.cloud_run_context(&row).unwrap();
    assert_eq!(ctx.origin, "chat");
    assert_eq!(ctx.thread_id, own, "the same flow thread, the same id");
    // Requirements gathered from a connector: their origin, thread and request.
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute_batch(
        "INSERT INTO requirements_runs
        (run_id, workflow_id, engine, project_id, thread_id, wire_thread_id, origin, request_id,
         status, phase, stage, waiting_for, max_rounds, started_at_ms, updated_at_ms)
        VALUES ('req-c','desktop-requirements','local','shop','billing','opaque-thread','connector',
         'ticket-7','completed','done','approve','none',1,0,0);",
    )
    .unwrap();
    row.params["requirements"] = json!({"state":"accepted","run_id":"req-c","engine":"local"});
    let ctx = wf.cloud_run_context(&row).unwrap();
    assert_eq!(ctx.origin, "connector");
    assert_ne!(
        ctx.thread_id, own,
        "the requirements' thread, not the flow's"
    );
    salted(&ctx);
}
