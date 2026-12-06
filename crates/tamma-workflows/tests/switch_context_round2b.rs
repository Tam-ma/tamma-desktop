//! Account switches validate the target before recording an approval or changing an active run.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use serde_json::json;
use std::sync::Arc;
use tamma_providers::{drivers::ScriptedFactory, AmbientEnv, HubConfig, ProviderHub};
use tamma_workflows::tools::ToolCaller;

#[test]
fn an_incomplete_switch_leaves_the_stage_and_approval_queue_untouched() {
    let h = common::Harness::new();
    let caller = ToolCaller::Tamma {
        project_id: "shop".into(),
        orc_id: "invoice".into(),
    };
    let wf = h.open();
    let args = json!({"target_kind":"self","next_fallback":true});
    assert!(wf
        .builtin_tool_call(&caller, "provider.switch", args)
        .unwrap_err()
        .message
        .contains("No provider hub"));
    let mut cfg = h.config();
    let mut hc = HubConfig::new(h.base.join("providers"));
    hc.factory = ScriptedFactory::new();
    hc.ambient = AmbientEnv::Fixed(vec![]);
    let hub = Arc::new(
        ProviderHub::open(
            hc,
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    hub.register(serde_json::from_value(json!({"instance_id":"invoices","driver":"claude","account_home":"isolated","models":["fixture"]})).unwrap()).unwrap();
    hub.set_chain(serde_json::from_value(json!({"chain":{"id":"orchestrator","scope":{"role":"orchestrator"},"entries":[{"instance_id":"invoices","model":"fixture"}]}})).unwrap()).unwrap();
    cfg.ports.hub = Some(hub);
    let wf = common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap();
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    wf.set_kicker(Arc::new(|_| {}));
    let run = wf
        .workflow_start(
            json!({"definition_id":"adl.plan","project_id":"shop","wait":false}),
            "local:test",
        )
        .unwrap();
    let id = run["workflow_id"].as_str().unwrap();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute(
        "UPDATE workflows SET stage_index=999 WHERE workflow_id=?1",
        [id],
    )
    .unwrap();
    for (args, reason) in [
        (json!({"target_kind":"thread"}), "Choose a thread_id"),
        (json!({"target_kind":"workflow"}), "Choose a workflow_id"),
        (
            json!({"target_kind":"thread","thread_id":"invoices"}),
            "No thread switch source",
        ),
        (
            json!({"target_kind":"workflow","workflow_id":id}),
            "no active stage",
        ),
        (
            json!({"target_kind":"self","include_workflow_documents":true}),
            "Choose a workflow_id",
        ),
    ] {
        let mut args = args;
        args["next_fallback"] = json!(true);
        let e = wf
            .builtin_tool_call(&caller, "provider.switch", args.clone())
            .unwrap_err();
        assert!(e.message.contains(reason), "{args}: {e}");
    }
    assert_eq!(wf.task_inbox(json!({})).unwrap()["tasks"], json!([]));
    assert_eq!(
        db.query_row(
            "SELECT stage_index FROM workflows WHERE workflow_id=?1",
            [id],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        999
    );
}
