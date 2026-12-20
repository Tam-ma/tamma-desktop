use super::*;
use serde_json::json;
use std::sync::mpsc;
use std::time::Duration;
use tamma_core::StateRoot;
use tamma_providers::driver::ProviderError;
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::usage::WindowKind;

#[tokio::test]
async fn an_account_retry_wakes_the_oldest_waiter_and_skips_other_accounts() {
    let dir = tempfile::tempdir().unwrap();
    let root = StateRoot::open(dir.path()).unwrap();
    let mut config = crate::DaemonConfig::new(root.clone());
    let factory = ScriptedFactory::new();
    config.providers.factory = factory.clone();
    config.providers.ambient = tamma_providers::AmbientEnv::Fixed(Vec::new());
    config.providers.env_secrets =
        Arc::new(tamma_providers::env_secrets::MemoryEnvSecrets::default());
    config.providers.sign_in_keychain = Arc::new(tamma_providers::sign_ins::NoKeychainItems);
    let store = Store::open(&root, Default::default()).unwrap();
    let mut state = ServerState::new(
        store,
        root.clone(),
        Default::default(),
        Duration::from_secs(1),
    );
    let hub = Arc::new(
        ProviderHub::open(
            config.providers,
            tamma_providers::events::null_sink(),
            state.agent_pids.clone(),
        )
        .unwrap(),
    );
    state.providers = Some(hub.clone());
    let wf = Arc::new(
        tamma_workflows::Workflows::open(config.workflows, tamma_workflows::null_sink()).unwrap(),
    );
    state.workflows = Some(wf.clone());
    let threads =
        Arc::new(tamma_threads::Threads::open(config.threads, tamma_threads::null_sink()).unwrap());
    state.threads = Some(threads.clone());
    let state = Arc::new(state);
    let account = "fixture";
    hub.register(serde_json::from_value(json!({"instance_id":account, "driver":"claude","account_home":"isolated","models":["opus"]})).unwrap()).unwrap();
    hub.set_roles(
        serde_json::from_value(
            json!({"roles":[{"role":"orchestrator","entries":[{"instance_id":account,"model":"opus"}]}]}),
        )
        .unwrap(),
    )
    .unwrap();
    let waiting = wf.workflow_start(json!({"definition_id":"adl.issue-to-pr","project_id":"billing","brief":"Check invoices","dry_run":true,"wait":false}), "desktop").unwrap();
    let run = waiting["workflow_id"].as_str().unwrap();
    let db = rusqlite::Connection::open(root.path().join("workflows/workflows.sqlite")).unwrap();
    let park = |account: &str| {
        assert_eq!(db.execute("UPDATE workflows SET status='waiting', escalation=json_object('limits', json_object('accounts',json_array(json_object('id',?1)),'since_ms',10,'generation',generation)) WHERE workflow_id=?2", [account,run]).unwrap(),1);
    };
    park(account);
    let (wake, woken) = mpsc::channel();
    let runs = wake.clone();
    wf.set_kicker(Arc::new(move |id| runs.send(id).unwrap()));
    let account_driver = factory.account(account);
    account_driver.fail_next_turn(ProviderError::quota(
        "weekly",
        WindowKind::Weekly,
        Some(i64::MAX / 2),
    ));
    let turn = json!({"workflow_id":"original","input":"Review invoices","model":{"instance_id":account,"model":"opus"}});
    let suspended = dispatch(&state, "test", "provider.turn.run", Some(turn))
        .await
        .unwrap();
    assert_eq!(suspended["status"], "suspended", "{suspended}");
    account_driver.set_probe(Err(ProviderError::unsupported("quiet probe")));
    let reply = dispatch(
        &state,
        "test",
        "provider.limits.try_again",
        Some(json!({"instance_id":account})),
    )
    .await
    .unwrap();
    assert_eq!(reply["status"], "next_task", "{reply}");
    assert_eq!(reply["resumed"], json!({"kind":"run","id":run}));
    assert_eq!(woken.try_recv().unwrap(), run);
    assert_eq!(
        wf.workflow_status(json!({"workflow_id":run})).unwrap()["status"],
        "running"
    );

    // A persisted suspended thread can receive the same pass after the run has moved on.
    park("another-account");
    let id = threads
        .call(
            "thread.create",
            "desktop",
            json!({"title":"Quarterly report"}),
        )
        .unwrap()["thread_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let message = threads
        .call(
            "thread.send",
            "desktop",
            json!({"thread_id":id,"text":"Review totals"}),
        )
        .unwrap();
    let thread_db = rusqlite::Connection::open(root.path().join("threads/threads.sqlite")).unwrap();
    thread_db.execute("INSERT INTO thread_attempts(attempt_id,thread_id,ordinal,generation,message_id,state,output,started_at,finished_at) VALUES('prior', ?1,1,1,?2,'suspended',?3,'2026-01-01','2026-01-02')",
        rusqlite::params![id,message["message_id"].as_str().unwrap(),json!({"waiting_on":[account]}).to_string()]).unwrap();
    thread_db
        .execute(
            "UPDATE threads SET work_state='idle' WHERE thread_id=?1",
            [&id],
        )
        .unwrap();
    assert_eq!(
        threads
            .waiting_on(account)
            .unwrap()
            .into_iter()
            .map(|(_, id)| id)
            .collect::<Vec<_>>(),
        std::slice::from_ref(&id)
    );
    threads.set_kicker(Arc::new(move |id| wake.send(id).unwrap()));
    assert_eq!(
        resume_oldest_on(&state, &hub, account),
        Some(json!({"kind":"thread","id":id}))
    );
    assert_eq!(woken.try_recv().unwrap(), id);
    assert_eq!(
        wf.workflow_status(json!({"workflow_id":run})).unwrap()["status"],
        "waiting"
    );
    assert_eq!(resume_oldest_on(&state, &hub, "unused"), None);
    assert!(woken.try_recv().is_err());
}
