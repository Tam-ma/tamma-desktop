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
