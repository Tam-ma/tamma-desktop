use super::*;
#[allow(clippy::unwrap_used)]
#[tokio::test]
async fn malformed_notifications_leave_the_cursor_intact_and_reset_replays_from_it() {
    let dir = tempfile::Builder::new().prefix("tn").tempdir().unwrap();
    let root = StateRoot::open(dir.path()).unwrap();
    let daemon = tammad::start(tammad::DaemonConfig::new(root.clone()))
        .await
        .unwrap();
    let mut session = session::try_attach(&root).await.unwrap();
    let (tx, mut rx) = mpsc::channel(3);
    let mut cursor = Some(Seq::new(1).unwrap());
    for method in ["events.delta", "events.snapshot"] {
        let problem = notification(&mut session.client, method, json!({}), &mut cursor, &tx).await;
        assert!(problem.is_err() && rx.try_recv().is_err() && cursor == Some(Seq::new(1).unwrap()));
    }
    notification(
        &mut session.client,
        "events.reset",
        json!({"after_seq":"0"}),
        &mut cursor,
        &tx,
    )
    .await
    .unwrap();
    let Some(NetEvent::Events { events, high_water }) = rx.recv().await else {
        panic!("reset did not replay")
    };
    assert!(cursor == Some(high_water) && events.iter().all(|e| e.seq <= high_water));
    daemon.shutdown().await;
}

#[cfg(unix)]
#[allow(clippy::unwrap_used)]
#[test]
fn tui_reports_the_route_after_the_platform_opener_runs() {
    const CHILD: &str = "TAMMA_TEST_TUI_OPENER";
    if std::env::var_os(CHILD).is_none() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new().prefix("tu").tempdir().unwrap();
        let name = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        let opener = dir.path().join(name);
        std::fs::write(
            &opener,
            b"#!/bin/sh\nprintf '%s' \"$1\" > \"$TAMMA_TEST_TUI_OPENER\"\n",
        )
        .unwrap();
        std::fs::set_permissions(opener, std::fs::Permissions::from_mode(0o700)).unwrap();
        let captured = dir.path().join("url");
        let exact = concat!(
            "tui::net::notification_tests::",
            "tui_reports_the_route_after_the_platform_opener_runs"
        );
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", exact])
            .env(CHILD, &captured)
            .env("PATH", dir.path())
            .status()
            .unwrap();
        assert!(status.success());
        let route = std::fs::read_to_string(captured).unwrap();
        assert!(route.contains("wf"));
        return;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let home = tempfile::Builder::new().prefix("tn").tempdir().unwrap();
        let root = StateRoot::open(home.path()).unwrap();
        let daemon = tammad::start(tammad::DaemonConfig::new(root.clone())).await.unwrap();
        let mut session = session::try_attach(&root).await.unwrap();
        let (tx, mut rx) = mpsc::channel(1);
        let handoff = NetCommand::OpenDesktop {
            workflow: Some("wf".into()),
            cursor: Seq::new(3).unwrap(),
        };
        handle(&mut session.client, handoff, &tx).await.unwrap();
        let notice = rx.recv().await;
        assert!(matches!(notice, Some(NetEvent::Notice { ok:true, text }) if text.contains("cursor 3") && text.contains("wf")));
        daemon.shutdown().await;
    });
}
