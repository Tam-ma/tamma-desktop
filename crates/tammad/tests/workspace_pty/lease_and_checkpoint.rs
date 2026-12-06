use super::*;

#[tokio::test]
async fn workflow_terminal_handoff_release_transfers_input_to_the_next_holder() {
    let home = Home::new();
    let (_dir, repo) = repo();
    let daemon = home.start().await;
    let mut first = client(&daemon).await;
    let mut second = client(&daemon).await;
    let error = first
        .call("pty.spawn", json!({"argv":["/bin/cat"]}))
        .await
        .unwrap_err();
    assert_eq!(code(&error), Some(ErrorCode::InvalidParams));
    assert_eq!(error.rpc().unwrap().message, "pass worktree_id or cwd");
    assert_eq!(
        first.call("pty.list", json!({})).await.unwrap()["terminals"],
        json!([])
    );

    let created = first
        .call(
            "worktree.create",
            json!({
                "workflow_id":"terminal-handoff", "repo_path":repo, "base_ref":"main"
            }),
        )
        .await
        .unwrap();
    let wt = &created["worktree"]["worktree_id"];
    let term = first
        .call("pty.spawn", json!({"worktree_id":wt, "argv":["/bin/cat"]}))
        .await
        .unwrap();
    let id = term["terminal"]["terminal_id"].as_str().unwrap();
    let args = |action: &str| json!({"terminal_id":id,"action":action});
    let grant = first
        .call("pty.lease.handoff", args("acquire"))
        .await
        .unwrap();
    let first_fence = grant["fence"].as_u64().unwrap();
    assert_eq!(
        second
            .call("pty.lease.release", json!({"terminal_id":id}))
            .await
            .unwrap()["released"],
        false
    );
    assert_eq!(
        first
            .call("pty.lease.handoff", args("release"))
            .await
            .unwrap()["released"],
        true
    );
    assert!(terminal_info(&mut second, id).await["lease_holder"].is_null());
    let grant = second
        .call("pty.lease.handoff", args("acquire"))
        .await
        .unwrap();
    let fence = grant["fence"].as_u64().unwrap();
    assert!(fence > first_fence);
    let bad = second
        .call(
            "pty.write",
            json!({"terminal_id":id,"fence":fence,"frame":1,"data_b64":"%"}),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&bad), Some(ErrorCode::InvalidParams));
    let written = second
        .call(
            "pty.write",
            json!({"terminal_id":id,"fence":fence,"frame":1,"data":"ok\n"}),
        )
        .await
        .unwrap();
    assert_eq!(written["accepted"], 3);
    assert_eq!(
        second
            .call("pty.lease.release", json!({"terminal_id":id}))
            .await
            .unwrap()["released"],
        true
    );
    assert!(terminal_info(&mut first, id).await["lease_holder"].is_null());
    first
        .call("pty.kill", json!({"terminal_id":id}))
        .await
        .unwrap();
    daemon.shutdown().await;
}

#[tokio::test]
async fn incomplete_checkpoint_requests_leave_only_failure_events_until_a_valid_begin() {
    let home = Home::new();
    let (_dir, repo) = repo();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    let created = c
        .call(
            "worktree.create",
            json!({
                "workflow_id":"checkpoint-input", "repo_path":repo, "base_ref":"main"
            }),
        )
        .await
        .unwrap();
    let id = &created["worktree"]["worktree_id"];
    for (extra, expected) in [
        (json!({"phase":"begin","turn_id":"t"}), "run_id is required"),
        (json!({"phase":"begin","run_id":"r"}), "turn_id is required"),
        (
            json!({"phase":"end"}),
            "checkpoint_id or turn_id is required",
        ),
    ] {
        let mut params = extra;
        params["worktree_id"] = id.clone();
        let error = c.call("worktree.checkpoint", params).await.unwrap_err();
        assert_eq!(code(&error), Some(ErrorCode::InvalidParams));
        assert!(error.rpc().unwrap().message.contains(expected), "{error}");
    }
    let types = event_types(&mut c).await;
    assert_eq!(
        types
            .iter()
            .filter(|ty| *ty == "CHECKPOINT.CAPTURE.FAILED")
            .count(),
        3
    );
    let valid = c
        .call(
            "worktree.checkpoint",
            json!({"worktree_id":id,"turn_id":"t","run_id":"r","phase":"begin"}),
        )
        .await
        .unwrap();
    let finished = c
        .call(
            "worktree.checkpoint",
            json!({"worktree_id":id,"turn_id":"t","phase":"end"}),
        )
        .await
        .unwrap();
    assert_eq!(finished["checkpoint"]["state"], "sealed");
    assert_eq!(
        valid["checkpoint"]["checkpoint_id"],
        finished["checkpoint"]["checkpoint_id"]
    );
    daemon.shutdown().await;
}
