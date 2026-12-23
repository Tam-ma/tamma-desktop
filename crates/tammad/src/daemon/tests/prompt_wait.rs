use super::*;

/// The bridge from the threads' resolver to the workflows keeps what a download wait needs: the
/// code and the store keys, so a stage waits for those and nothing else. Anything else goes
/// through as before.
#[tokio::test]
async fn the_prompt_bridge_carries_a_download_waits_keys() {
    use serde_json::json;
    let temp = tempfile::tempdir().unwrap();
    let root = StateRoot::open(temp.path()).unwrap();
    let mut cfg = DaemonConfig::new(root.clone());
    cfg.schedule_tick = None;
    cfg.workflow_ports_injected = true;
    let daemon = crate::start(cfg).await.unwrap();
    let threads = daemon.state.threads.as_ref().unwrap().clone();
    // The live index's shape: the architect's entries listed, their files still downloading.
    threads.set_store_prompts(tamma_workflows::flow_store::LoadedPrompts {
        downloading: [
            "architect/plan-work".to_owned(),
            "architect/_system".to_owned(),
        ]
        .into(),
        seq: Some(96),
        listed: 403,
        ..Default::default()
    });
    let prompts = role_prompts(threads.clone());
    let err = prompts(None, "architect", "plan-work").unwrap_err();
    assert_eq!(err.stable_code(), Some("PROMPT.DOWNLOADING"));
    assert_eq!(err.code, tamma_core::ErrorCode::Conflict);
    assert_eq!(
        err.data.as_ref().unwrap()["keys"],
        json!(["architect/plan-work", "architect/_system"])
    );
    // A role that does not exist waits for nothing: not found, with no keys.
    let err = prompts(None, "missing-role", "plan-work").unwrap_err();
    assert_eq!(
        err.stable_code(),
        Some(tamma_threads::error::codes::PROMPT_NOT_FOUND)
    );
    assert_eq!(err.code, tamma_core::ErrorCode::Internal);
    assert!(err.data.as_ref().unwrap().get("keys").is_none());
    // With no store answering, nothing waits: what is here answers, or nothing does.
    threads.set_store_prompts(tamma_workflows::flow_store::LoadedPrompts {
        store_off: true,
        ..Default::default()
    });
    let err = prompts(None, "architect", "plan-work").unwrap_err();
    assert_eq!(
        err.stable_code(),
        Some(tamma_threads::error::codes::PROMPT_NOT_FOUND)
    );
}

/// A daemon with no prompt store (none is set up here) says so to the workflows as it starts,
/// and the threads behind the real bridge then answer a missing prompt `PROMPT.NOT_FOUND`:
/// nothing waits for a download that never comes.
#[tokio::test]
async fn a_daemon_with_no_prompt_store_answers_a_missing_prompt_not_found() {
    let temp = tempfile::tempdir().unwrap();
    let root = StateRoot::open(temp.path()).unwrap();
    let mut cfg = DaemonConfig::new(root.clone());
    cfg.schedule_tick = None;
    cfg.workflow_ports_injected = true;
    assert!(cfg.flow_store.is_none());
    let daemon = crate::start(cfg).await.unwrap();
    let wf = daemon.state.workflows.as_ref().unwrap().clone();
    let threads = daemon.state.threads.as_ref().unwrap().clone();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !threads.store_prompts().store_off {
        assert!(
            std::time::Instant::now() < deadline,
            "the store was never said to be off"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(wf.store_prompts().store_off);
    let err = role_prompts(threads)(None, "architect", "plan-work").unwrap_err();
    assert_eq!(
        err.stable_code(),
        Some(tamma_threads::error::codes::PROMPT_NOT_FOUND)
    );
    assert_eq!(err.code, tamma_core::ErrorCode::Internal);
    assert!(!wf.waits_for_prompts());
    // Review of #1124 (M4): no flow may still come either, so a person's start of a flow that
    // is not here is not kept: it says why, as before.
    assert!(wf.shared_flows().store_off);
    let ask = serde_json::json!({"flow_id": "sample.not.here", "project_id": "p",
                                 "trigger": "person-request"});
    let answer = wf.shared_flow_start(ask, "local:test").unwrap();
    assert_eq!(answer["skipped"], true, "reason: {}", answer["reason"]);
    assert!(answer.get("held").is_none(), "held: {}", answer["held"]);
}
