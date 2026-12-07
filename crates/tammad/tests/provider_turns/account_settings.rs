use super::*;

#[tokio::test]
async fn cancelled_sign_in_cannot_activate_the_account() {
    let home = Home::new();
    let factory = ScriptedFactory::new();
    let d = start(&home, &factory).await;
    let mut c = client(&d).await;
    register_claude(&mut c, "work").await;
    let account = factory.account("work");
    account.set_probe(Err(ProviderError::new(
        ErrorKind::AuthExpired,
        "signed out",
    )));
    c.call("provider.quota.probe", json!({"instance_id":"work"}))
        .await
        .unwrap();
    account.script_login(
        LoginProgress::default(),
        Ok(LoginOutcome {
            verified: true,
            detail: "complete".into(),
            models: vec![],
        }),
    );
    let started = c
        .call(
            "provider.account.login.start",
            json!({"instance_id":"work"}),
        )
        .await
        .unwrap();
    let id = &started["login"]["login_id"];
    c.call("provider.account.login.cancel", json!({"login_id":id}))
        .await
        .unwrap();
    let status = tokio::time::timeout(WAIT, async {
        loop {
            let r = c
                .call("provider.account.login.status", json!({"login_id":id}))
                .await
                .unwrap();
            if r["login"]["status"] != "pending" {
                break r;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(status["login"]["status"], "cancelled");
    assert_eq!(status["instance_state"], "auth_required");
    d.shutdown().await;
}

#[tokio::test]
async fn settings_uses_the_cached_registry_and_validates_the_selected_driver() {
    let home = Home::new();
    let factory = ScriptedFactory::new();
    let d = start(&home, &factory).await;
    let mut c = client(&d).await;
    register_claude(&mut c, "work").await;
    // A fresh but unreadable cache selects the bundled catalog without a remote request.
    std::fs::write(
        home.root.path().join("providers/acp-registry-v1.json"),
        "broken",
    )
    .unwrap();
    let agents = c.call("provider.acp.agents", json!({})).await.unwrap();
    let kimi = agents
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "kimi-code")
        .unwrap();
    assert_eq!(kimi["binary"], "kimi");
    for method in [
        "provider.acp.verify",
        "provider.account.agy.version",
        "provider.account.agy.hint",
    ] {
        let err = c
            .call(method, json!({"instance_id":"work"}))
            .await
            .unwrap_err();
        assert_eq!(code(&err), Some(ErrorCode::InvalidParams), "{method}");
    }
    d.shutdown().await;
}
