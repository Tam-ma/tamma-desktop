use super::*;

#[tokio::test]
async fn confirming_an_issue_change_updates_the_item_the_orchestrator_reads() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    let repo = stacked_repo(fx.home.dir.path());
    git(
        &repo,
        &["remote", "add", "origin", "https://github.com/acme/app.git"],
    );
    let project = call(&mut c, "project.add", json!({"path":repo})).await["project_id"].clone();
    call(
        &mut c,
        "connector.account.bind",
        json!({
            "account_id":"issue-tests", "kind":"github", "credential":{"secret":TOKEN_WORK},
            "scopes":["repo"], "bindings":[{"project_id":project,"purpose":"forge"}]
        }),
    )
    .await;
    call(
        &mut c,
        "connector.project_repo.confirm",
        json!({"project_id": project, "host": "github.com", "repo": "acme/app"}),
    )
    .await;
    fx.fake.gh_add_issue(
        "acme/app",
        7,
        "Invoice export",
        "Include currency",
        &["bug"],
    );
    let found = call(
        &mut c,
        "orc.tool.issue.find",
        json!({"project_id":project, "kind":"untriaged"}),
    )
    .await;
    let item = found["result"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["title"] == "Invoice export")
        .unwrap();
    assert_eq!(item["reference"], "acme/app#7");
    call(&mut c, "governance.dial.set", json!({"value":0})).await;
    let note = "Reviewed the invoice column";
    let mut update = json!({"project_id":project,"issue":item["reference"],"comment":note,
        "command_id":"invoice-note"});
    let held = call(&mut c, "orc.tool.issue.update", update.clone()).await;
    assert_eq!(held["status"], "needs_you");
    let params = json!({"project_id":project,"issue":item["reference"],"confirmed":true});
    let pending = call(&mut c, "orc.tool.issue.read", params.clone()).await;
    assert!(pending["result"]["comments"].as_array().unwrap().is_empty());
    update["confirmed"] = json!(true);
    call(&mut c, "orc.tool.issue.update", update).await;
    let read = call(&mut c, "orc.tool.issue.read", params).await;
    assert_eq!(read["result"]["comments"][0]["body"], note);

    for (method, mut args) in [
        (
            "orc.tool.issue.create",
            json!({"title":"Follow-up invoice"}),
        ),
        ("orc.tool.issue.work", json!({"issue":item["reference"]})),
    ] {
        args["project_id"] = project.clone();
        let held = call(&mut c, method, args).await;
        assert_eq!(held["status"], "needs_you", "{method}: {held}");
    }
    daemon.shutdown().await;
}
