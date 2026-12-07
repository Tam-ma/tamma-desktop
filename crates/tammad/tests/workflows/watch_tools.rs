use super::*;

#[tokio::test]
async fn a_project_can_read_and_cancel_its_own_watches_after_restart() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    let repo = test_repo(&fx.home);
    git(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/example/invoice-fixture.git",
        ],
    );
    let project = call(&mut c, "project.add", json!({"path":repo})).await["project_id"].clone();
    let mut ids = Vec::new();
    for (method, mut params) in [
        ("orc.tool.watch.file", json!({"path_glob":"src/**/*.rs"})),
        ("orc.tool.watch.alert", json!({"source":"issues"})),
        ("orc.tool.wake.schedule", json!({"in_minutes":30})),
    ] {
        params["project_id"] = project.clone();
        let r = call(&mut c, method, params).await;
        ids.push(
            r["result"]["watch"]["watch_id"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    daemon.shutdown().await;
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    let other = call(&mut c, "orc.tool.watch.list", json!({"project_id":"other"})).await;
    assert_eq!(other["result"]["watchers"], json!([]));
    let list = call(&mut c, "orc.tool.watch.list", json!({"project_id":project})).await;
    let watches = list["result"]["watchers"].as_array().unwrap();
    assert_eq!(watches.len(), ids.len());
    for id in ids {
        assert!(watches.iter().any(|w| w["watch_id"] == id));
        let result = call(
            &mut c,
            "orc.tool.watch.cancel",
            json!({"project_id":project,"watch_id":id}),
        )
        .await;
        assert_eq!(result["result"]["watch"]["state"], "cancelled");
    }
    daemon.shutdown().await;
}
