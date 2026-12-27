//! A requirements turn shares its account wait with the owning workflow across restarts.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use common::Harness;
use serde_json::json;
use std::sync::{Arc, Mutex, Weak};
use tamma_providers::{drivers::ScriptedFactory, AmbientEnv, HubConfig, ProviderHub};
use tamma_workflows::{
    ports::PortError,
    requirements::stages::{RequirementsModel, RequirementsTurn},
    Workflows,
};

#[derive(Debug, Default)]
struct Limited {
    driver: Mutex<Option<(Weak<Workflows>, String)>>,
    calls: Mutex<Vec<RequirementsTurn>>,
}

impl RequirementsModel for Limited {
    fn turn(&self, turn: &RequirementsTurn) -> Result<String, PortError> {
        self.calls.lock().unwrap().push(turn.clone());
        if let Some((wf, id)) = self.driver.lock().unwrap().take() {
            assert_eq!(
                wf.upgrade().unwrap().requirements_drive(&id).unwrap(),
                "active"
            );
        }
        Err(PortError::waiting_for_limits(
            &json!({"accounts":[{"id":"invoices"}]}),
        ))
    }
}

#[test]
fn retrying_the_same_requirements_step_keeps_its_operation_and_blocks_the_parent() {
    let h = Harness::new();
    let model = Arc::new(Limited::default());
    let mut cfg = h.config();
    cfg.ports.requirements = model.clone();
    let mut hc = HubConfig::new(h.base.join("providers"));
    hc.factory = ScriptedFactory::new();
    hc.ambient = AmbientEnv::Fixed(vec![]);
    let hub = ProviderHub::open(
        hc,
        Arc::new(|_| {}),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    )
    .unwrap();
    cfg.ports.hub = Some(Arc::new(hub));
    let wf = Arc::new(common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap());
    wf.set_kicker(Arc::new(|_| {}));
    wf.set_role_prompts(Arc::new(|_, _, _| Ok("Read the invoice glossary.".into())));
    let run=wf.workflow_start(json!({"definition_id":"adl.plan","project_id":"shop","brief":"Export all invoices","wait":false,
        "requirements":{"origin":"chat"}}),"local:test").unwrap();
    let id = run["workflow_id"].as_str().unwrap();
    let reqs = wf.requirements_list(json!({"project_id":"shop"})).unwrap();
    let req = reqs["runs"][0]["run_id"].as_str().unwrap();
    *model.driver.lock().unwrap() = Some((Arc::downgrade(&wf), req.into()));
    assert_eq!(wf.requirements_drive(req).unwrap(), "active");
    let state = wf.requirements_get(json!({"run_id":req})).unwrap();
    assert_eq!(state["stage"], "assess");
    assert!(state["last_error"].is_string());
    let calls = model.calls.lock().unwrap();
    assert!(calls.len() >= 2);
    assert!(calls.iter().all(|turn| turn.workflow_id == id
        && turn.op_id == calls[0].op_id
        && turn.prompt.contains("Read the invoice glossary.")));
    drop(calls);
    assert_eq!(wf.drive(id).unwrap(), "waiting");
    let reopened = h.open();
    let paused = common::status(&reopened, id);
    assert_eq!(paused["status"], "waiting");
    assert_eq!(
        reopened
            .oldest_limits_wait_on("invoices")
            .unwrap()
            .unwrap()
            .1,
        id
    );
}

#[test]
fn requirements_step_never_starts_non_asking_program_and_names_eligible_ones() {
    use tamma_providers::turns::ActiveTurnRegistry;
    use tamma_workflows::ports::HubRequirements;

    let h = Harness::new();
    let factory = ScriptedFactory::new();
    let mut hc = HubConfig::new(h.base.join("providers"));
    hc.factory = factory.clone();
    hc.ambient = AmbientEnv::Fixed(vec![]);
    let hub = Arc::new(
        ProviderHub::open(
            hc,
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    for id in ["no-ask", "can-ask"] {
        hub.register(
            serde_json::from_value(json!({
                "instance_id": id,
                "driver": "claude",
                "account": id,
                "account_home": "isolated",
                "models": ["m"]
            }))
            .unwrap(),
        )
        .unwrap();
    }
    hub.set_chain(
        serde_json::from_value(json!({
            "chain": {
                "id": "desktop-planner",
                "scope": { "role": "planner" },
                "entries": [
                    { "instance_id": "no-ask", "model": "m" },
                    { "instance_id": "can-ask", "model": "m" }
                ]
            }
        }))
        .unwrap(),
    )
    .unwrap();
    factory.account("no-ask").set_asks_before_actions(false);
    factory.account("can-ask").set_asks_before_actions(true);

    let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {})));
    let mut cfg = h.config();
    cfg.ports.requirements = Arc::new(HubRequirements::new(hub.clone(), turns));
    cfg.ports.hub = Some(hub);
    let wf = Arc::new(common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap());
    wf.set_kicker(Arc::new(|_| {}));

    let run = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "shop",
                "brief": "Export all invoices",
                "wait": false,
                "requirements": { "origin": "chat" }
            }),
            "local:test",
        )
        .unwrap();
    let _id = run["workflow_id"].as_str().unwrap();
    let reqs = wf.requirements_list(json!({"project_id": "shop"})).unwrap();
    let req = reqs["runs"][0]["run_id"].as_str().unwrap();

    assert_eq!(wf.requirements_drive(req).unwrap(), "active");
    assert_eq!(
        factory.account("no-ask").counters().turns,
        0,
        "non-asking primary must never be started for requirements"
    );
    assert_eq!(
        factory.account("can-ask").counters().turns,
        0,
        "requirements must never silently switch programs"
    );
    let state = wf.requirements_get(json!({"run_id": req})).unwrap();
    assert_eq!(state["status"], "active", "run state & answers must stay");
    let err = state["last_error"].as_str().unwrap_or_default();
    assert!(
        err.contains("no-ask"),
        "error must name rejected program: {err}"
    );
    assert!(
        err.contains("can-ask"),
        "error must name eligible program: {err}"
    );
}
