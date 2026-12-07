//! The provider records the owner of a stopped turn and the session used to repair a report.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use serde_json::json;
use std::{
    sync::{mpsc, Arc, Mutex},
    time::Duration,
};
use tamma_providers::{
    drivers::ScriptedFactory, turns::ActiveTurnRegistry, AmbientEnv, HubConfig, ProviderHub,
};
use tamma_workflows::{
    devruns::{
        stages::{DevAgent, DevTurn},
        Kind,
    },
    ports::{Agent, HubAgent, Implementer},
};

fn provider(h: &common::Harness) -> (Arc<ProviderHub>, Arc<ScriptedFactory>) {
    let factory = ScriptedFactory::new();
    let mut cfg = HubConfig::new(h.base.join("providers"));
    cfg.factory = factory.clone();
    cfg.clock = h.clock.clone();
    cfg.ambient = AmbientEnv::Fixed(vec![]);
    let hub = Arc::new(
        ProviderHub::open(
            cfg,
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    hub.register(serde_json::from_value(json!({"instance_id":"invoice-editor","driver":"codex","account":"Billing","models":["m"]})).unwrap()).unwrap();
    hub.set_chain(serde_json::from_value(json!({"chain":{"id":"edits","scope":{"role":"implementer"},"entries":[{"instance_id":"invoice-editor","model":"m"}]}})).unwrap()).unwrap();
    (hub, factory)
}

#[test]
fn cancellation_targets_the_running_workflow_or_coding_step_and_leaves_a_debug_sibling_alone() {
    let h = common::Harness::new();
    let (hub, _factory) = provider(&h);
    for (id, cancel) in [
        ("debug-sibling", Some(Kind::Debug)),
        ("own-step", Some(Kind::Coding)),
        ("whole-workflow", None),
    ] {
        let (entered, registered) = mpsc::channel();
        let (resume, ready) = mpsc::channel();
        let ready = Mutex::new(ready);
        let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(move |e| {
            if e.payload["event"]["type"] == "turn_started" {
                entered.send(()).unwrap();
                ready
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(15))
                    .unwrap();
            }
        })));
        let agent = HubAgent::new(hub.clone(), turns.clone());
        let turn:DevTurn=serde_json::from_value(json!({"op_id":"check-invoice","workflow_id":id,"project_id":"shop","kind":"coding",
            "stage":"green","role":"implementer","action":"edit","routing_role":"implementer","prompt":"Check invoice total."})).unwrap();
        let running = agent.clone();
        let worker = std::thread::spawn(move || running.turn(&turn));
        registered.recv_timeout(Duration::from_secs(15)).unwrap();
        assert_eq!(agent.outstanding(id), (true, false));
        if let Some(kind) = cancel {
            agent.cancel_turns(id, kind);
        } else {
            Agent::cancel(&agent, id);
        }
        resume.send(()).unwrap();
        let result = worker.join().unwrap();
        let saved = turns.list();
        assert_eq!(saved["turns"][0]["sub_thread_id"], format!("{id}:coding"));
        if cancel == Some(Kind::Debug) {
            let reply = result.unwrap();
            assert_eq!(
                reply.provider_instance_id.as_deref(),
                Some("invoice-editor")
            );
            assert_eq!(reply.models.resolved.as_deref(), Some("m"));
            assert_eq!(reply.models.reported, None);
            assert_eq!(saved["turns"][0]["status"], "completed");
        } else {
            assert!(result.is_err(), "{result:?}");
            assert_eq!(saved["turns"][0]["status"], "cancelled", "{saved}");
        }
        assert_eq!(agent.outstanding(id), (false, false));
    }
}

#[test]
fn a_missing_implementation_report_retries_only_in_the_session_that_made_the_edits() {
    let h = common::Harness::new();
    let (hub, factory) = provider(&h);
    let agent = HubAgent::new(hub, Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {}))));
    let account = factory.account("invoice-editor");
    for (id, session) in [
        ("no-session", None),
        ("with-session", Some("billing-session")),
    ] {
        let before = account.requests().len();
        account.next_turn(
            serde_json::from_value(
                json!({"output":"Changed the invoice total.","native_thread_id":session}),
            )
            .unwrap(),
        );
        if session.is_some() {
            account.next_turn(serde_json::from_value(json!({"output":r#"{"changed_files":["invoice.rs"],"summary":"Kept cents"}"#,"native_thread_id":session})).unwrap());
        }
        let req=serde_json::from_value(json!({"workflow_id":id,"project_id":"shop","worktree_path":h.base,"phase":"green","plan":{},"attempt":1})).unwrap();
        let report = agent.implement(&req).unwrap();
        assert_eq!(
            report.provider_instance_id.as_deref(),
            Some("invoice-editor")
        );
        let calls = account.requests();
        if let Some(session) = session {
            assert_eq!(calls.len(), before + 2);
            assert_eq!(calls[before + 1].native_thread_id.as_deref(), Some(session));
            assert!(calls[before + 1].input.contains("Do not edit files"));
            assert!(!report.derived);
            assert_eq!(report.changed_files, ["invoice.rs"]);
            assert_eq!(report.summary, "Kept cents");
        } else {
            assert_eq!(calls.len(), before + 1);
            assert!(report.derived);
            assert!(report.changed_files.is_empty());
        }
    }
}

#[test]
fn historical_reviews_resolve_the_account_label_without_rewriting_the_journal() {
    let h = common::Harness::new();
    let wf = h.open();
    let start = wf
        .workflow_start(
            json!({"definition_id":"adl.plan","brief":"Plan the invoice export."}),
            "local:billing",
        )
        .unwrap();
    let id = start["workflow_id"].as_str().unwrap();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    assert!(db.execute("UPDATE lifecycle_ops SET output=json_set(json_remove(output,'$.provider','$.account_label'),'$.provider_instance_id','invoice-editor') WHERE run_id IN (SELECT run_id FROM lifecycle_runs WHERE workflow_id=?1) AND kind='review'", [id]).unwrap() > 0);
    let (hub, _) = provider(&h);
    let (tool, label) = hub.reviewer_identity("invoice-editor").unwrap();
    let mut cfg = h.config();
    cfg.ports.hub = Some(hub);
    let restored = common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap();
    let saved = common::status(&restored, id);
    let plan = saved["review_history"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["kind"] == "plan")
        .unwrap();
    let reviewer = &plan["reviewers"][0];
    assert_eq!(reviewer["account"], label);
    assert_eq!(reviewer["provider"], tool);
    let old = common::status(&wf, id);
    let old_plan = old["review_history"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["document_id"] == plan["document_id"])
        .unwrap();
    assert_eq!(old_plan["reviewers"][0]["account"], "invoice-editor");
    assert!(old_plan["reviewers"][0]["provider"].is_null());
}

#[test]
fn thread_history_reads_the_root_workflows_provider_handoff_and_the_hub_reports_its_accounts() {
    use tamma_workflows::tools::{ThreadHistoryQuery, ThreadHistorySource, ToolCaller};
    #[derive(Debug)]
    struct InvoiceThread(String);
    impl ThreadHistorySource for InvoiceThread {
        fn thread_history(
            &self,
            q: &ThreadHistoryQuery,
        ) -> tamma_workflows::Result<serde_json::Value> {
            Ok(
                json!({"project_id":q.project_id,"found":true,"thread":{"thread_id":"billing-thread","root_workflow_id":self.0},"messages":[]}),
            )
        }
    }
    let h = common::Harness::new();
    let (hub, _factory) = provider(&h);
    hub.register(serde_json::from_value(json!({"instance_id":"invoice-review","driver":"acpRegistry:kimi-code","account":"Review","account_home":"isolated","models":["m2"]})).unwrap()).unwrap();
    let mut cfg = h.config();
    cfg.ports.hub = Some(hub.clone());
    let wf = common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap();
    wf.set_limits_source(hub.clone());
    wf.set_kicker(Arc::new(|_| {}));
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    let run = wf
        .workflow_start(
            json!({"definition_id":"adl.plan","project_id":"shop","wait":false}),
            "local:test",
        )
        .unwrap();
    let id = run["workflow_id"].as_str().unwrap();
    for (account, model, prompt) in [
        ("invoice-editor", "m", "Plan invoice tax."),
        ("invoice-review", "m2", "Review invoice tax."),
    ] {
        hub.run_turn(serde_json::from_value(json!({"workflow_id":id,"project_id":"shop","role":"implementer","input":prompt,"model":{"instance_id":account,"model":model}})).unwrap()).unwrap();
    }
    wf.set_thread_history_source(Arc::new(InvoiceThread(id.to_owned())));
    let caller = ToolCaller::Tamma {
        project_id: "shop".into(),
        orc_id: "billing".into(),
    };
    let history = wf
        .builtin_tool_call(
            &caller,
            "thread.history",
            json!({"thread_id":"billing-thread"}),
        )
        .unwrap();
    let lineage = &history["result"]["provider_lineage"];
    let handoff = &lineage["handoffs"][0];
    assert_eq!(handoff["target_instance_id"], "invoice-review", "{history}");
    assert_eq!(handoff["handoff_id"], lineage["runs"][0]["handoff_id"]);
    assert_eq!(lineage["runs"][0]["input"], "Review invoice tax.");
    assert_eq!(lineage["runs"][1]["input"], "Plan invoice tax.");
    let limits = wf
        .builtin_tool_call(&caller, "providers.limits", json!({}))
        .unwrap();
    let accounts = limits["result"]["accounts"].as_array().unwrap();
    assert_eq!(accounts.len(), 2);
    assert!(
        accounts
            .iter()
            .any(|a| a["accountId"] == "invoice-editor" && a["account"] == "Billing"),
        "{limits}"
    );
}
