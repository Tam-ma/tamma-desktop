use super::*;
use tamma_brain_client::{github::EventsResponse, BrainClientError};

fn interrupt<T>(lock: &Mutex<T>) {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = lock.lock().unwrap();
        panic!("fixture host interrupted")
    }));
    assert!(outcome.is_err());
}

#[tokio::test]
async fn interrupted_host_operations_keep_the_cursor_and_can_be_retried() {
    let fx = fx().await;
    fx.host.add("alpha", "Alpha", REPO_A, 1001);
    let app = fx.app(fast());
    fx.connect(&app, &[1001]).await;
    interrupt(&fx.host.projects);
    assert!(
        matches!(app.sync_bindings().await,Err(BrainClientError::Local(m)) if m=="project lookup failed")
    );
    fx.host.projects.clear_poison();
    interrupt(&fx.host.ids);
    app.sync_bindings().await.unwrap();
    assert!(app.status().unwrap()["repos"][0]["problem"].is_string());
    fx.host.ids.clear_poison();
    app.sync_bindings().await.unwrap();
    let attempt = app.attempt().unwrap();
    let batch = EventsResponse {
        events: vec![serde_json::from_value(event("issues", "opened", 1001, 3)).unwrap()],
        cursor: "1".into(),
        gap: false,
    };
    interrupt(&fx.host.delivered);
    let failed = app.handle_events(batch.clone(), &attempt).await;
    assert!(matches!(failed,Err(BrainClientError::Local(m)) if m=="event delivery failed"));
    assert!(fx.brain.store().gh_state(&fx.key()).unwrap().cursor == "0");
    fx.host.delivered.clear_poison();
    app.handle_events(batch, &attempt).await.unwrap();
    assert!(
        fx.brain.store().gh_state(&fx.key()).unwrap().cursor == "1"
            && fx.host.delivered().len() == 1
    );
}

#[tokio::test]
async fn transient_binding_failure_keeps_prior_ids_and_uninstallation_selects_a_remaining_installation(
) {
    let fx = fx().await;
    fx.host.add("alpha", "Alpha", REPO_A, 1001);
    fx.host.add("beta", "Beta", REPO_B, 2002);
    let app = fx.app(fast());
    fx.connect(&app, &[1001]).await;
    fx.mock.github_link(88);
    fx.mock.github_allow(88, &[2002]);
    app.sync_bindings().await.unwrap();
    fx.mock
        .inject("/v2/github/bindings", 503, ErrorCode::Unavailable);
    assert!(app.sync_bindings().await.unwrap());
    let rows = fx.brain.store().gh_bindings(&fx.key()).unwrap();
    assert!(rows
        .iter()
        .any(|b| b.problem.is_some() && b.bound_at_ms.is_some() && b.installation_id.is_some()));
    let deleted: GitHubEvent =
        serde_json::from_value(event("installation", "deleted", 1001, 0)).unwrap();
    app.handle_events(
        EventsResponse {
            events: vec![deleted],
            cursor: "1".into(),
            gap: false,
        },
        &app.attempt().unwrap(),
    )
    .await
    .unwrap();
    assert!(app.status().unwrap()["installation_id"] == 88);
}
