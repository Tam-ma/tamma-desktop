use super::*;

#[tokio::test]
async fn a_desktop_confirmation_allows_one_backend_effect() {
    if rerun_without_loader_env("consent::a_desktop_confirmation_allows_one_backend_effect") {
        return;
    }
    let home = Home::new();
    let mut cfg = config(&home);
    let desktop = FakeDesktop::new();
    desktop.add_window(
        window(1, "app.test", "Invoice"),
        vec![el("save", "button", "Save", 10)],
    );
    cfg.native.backends.desktop = Arc::new(desktop.clone());
    let daemon = start(cfg.clone()).await;
    let mut c = client(&daemon).await;
    let proof = attestation(&cfg);
    call(
        &mut c,
        "computer_use.mode.set",
        json!({"mode":"confirm_each_mutation","consent_attestation":proof}),
    )
    .await;
    let lease = call(
        &mut c,
        "computer_use.lease.acquire",
        json!({
            "thread_id":"invoice","window_id":1,"allowed_actions":["inspect","capture","press"],
            "approved_by_human":true,"consent_attestation":proof
        }),
    )
    .await;
    let session = json!({"thread_id":"invoice","lease_id":lease["lease_id"]});
    let frame = call(&mut c, "computer_use.capture", session.clone()).await;
    assert!(frame["frame"]["seq"].is_number());
    let snap = call(&mut c, "computer_use.snapshot", session.clone()).await;
    let mut action = session.clone();
    action["kind"] = json!("press");
    action["target"] = json!({"ref":snap["elements"][0]["ref"]});
    assert_eq!(
        code(&mut c, "computer_use.act", action.clone()).await,
        codes::CONFIRMATION_REQUIRED
    );
    let mut consent = session;
    consent["by_human"] = json!(true);
    consent["consent_attestation"] = json!(proof);
    let granted = call(&mut c, "computer_use.confirm", consent.clone()).await;
    action["confirmation"] = granted["confirmation"].clone();
    assert_eq!(
        call(&mut c, "computer_use.act", action.clone()).await["status"],
        "completed"
    );
    assert_eq!(
        code(&mut c, "computer_use.act", action).await,
        codes::CONFIRMATION_REQUIRED
    );
    assert_eq!(desktop.effects().len(), 1);

    let paused = call(
        &mut c,
        "computer_use.human_input",
        json!({
            "signal":"mouse_moved", "x":10, "y":10, "consent_attestation":proof
        }),
    )
    .await;
    assert_eq!(paused["paused_leases"], 1);
    call(&mut c, "computer_use.lease.resume", consent.clone()).await;
    let status = call(&mut c, "computer_use.lease.get", consent).await;
    assert_eq!(status["state"]["state"], "active");
    daemon.shutdown().await;
}
