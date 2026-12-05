use super::*;
use tamma_git::checkpoint::IntegrationMode;

#[tokio::test]
async fn integration_moves_the_checkout_and_attributes_the_incoming_change() {
    let home = Home::new();
    let d = home.start().await;
    let mut c = client(&d).await;
    for mode in [IntegrationMode::FastForward, IntegrationMode::Merge] {
        let (_tmp, root) = repo();
        let name = match mode {
            IntegrationMode::FastForward => "fast-forward",
            IntegrationMode::Merge => "merge",
        };
        let work = c
            .call(
                "worktree.create",
                json!({"repo_path":root,"workflow_id":name,"base_ref":"main"}),
            )
            .await
            .unwrap();
        let id = &work["worktree"]["worktree_id"];
        let path = Path::new(work["worktree"]["worktree_path"].as_str().unwrap());
        let start = c
            .call(
                "worktree.checkpoint",
                json!({"worktree_id":id,"phase":"begin","run_id":name,"turn_id":"integrate"}),
            )
            .await
            .unwrap();
        let checkpoint = &start["checkpoint"]["checkpoint_id"];
        std::fs::write(root.join("invoice.txt"), "reviewed").unwrap();
        git(&root, &["add", "invoice.txt"]);
        git(&root, &["commit", "-qm", "Add invoice"]);
        let oid = git(&root, &["rev-parse", "HEAD"]);
        let params = json!({"checkpoint_id":checkpoint,"target_ref":"main","mode":mode});
        c.call("worktree.integrate", params.clone()).await.unwrap();
        assert_eq!(git(path, &["rev-parse", "HEAD"]), oid);
        assert_eq!(
            std::fs::read_to_string(path.join("invoice.txt")).unwrap(),
            "reviewed"
        );
        let end = c
            .call(
                "worktree.checkpoint",
                json!({"worktree_id":id,"phase":"end","turn_id":"integrate"}),
            )
            .await
            .unwrap();
        assert_eq!(end["checkpoint"]["boundaries"][0]["target_oid"], oid);
        assert_eq!(
            code(&c.call("worktree.integrate", params).await.unwrap_err()),
            Some(ErrorCode::Conflict)
        );
    }
    d.shutdown().await;
}
