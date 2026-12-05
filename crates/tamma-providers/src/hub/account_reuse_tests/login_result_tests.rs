use super::*;

#[test]
fn only_current_verified_login_results_reactivate_an_account() {
    use crate::setup::LoginMethod;

    let dir = tempfile::tempdir().unwrap();
    let (hub, refreshed) =
        hub_reporting_refreshes(dir.path(), crate::drivers::ScriptedFactory::new());
    add(&hub, "work");
    wait_for_refresh(&refreshed, "work");
    hub.sign_out("work").unwrap();
    let current = snapshot(&hub, "work");

    let cases = [
        (
            current.credential_generation + 1,
            current.instance_nonce.as_str(),
            true,
            "failed",
            false,
        ),
        (
            current.credential_generation,
            "earlier-instance",
            true,
            "failed",
            false,
        ),
        (
            current.credential_generation,
            current.instance_nonce.as_str(),
            false,
            "completed",
            false,
        ),
        (
            current.credential_generation,
            current.instance_nonce.as_str(),
            true,
            "completed",
            true,
        ),
    ];
    for (start, (generation, nonce, verified, status, applied)) in (1..).zip(cases) {
        let (view, _, _) = hub.logins.begin("work", LoginMethod::OfficialCli, start);
        let outcome = LoginOutcome {
            verified,
            detail: "fixture sign-in finished".into(),
            models: vec!["fixture-model".into()],
        };
        assert_eq!(
            hub.finish_login(&view.login_id, generation, nonce, None, Ok(outcome)),
            applied
        );
        let by_id = hub.login_status(Some(&view.login_id), None).unwrap();
        assert_eq!(by_id, hub.login_status(None, Some("work")).unwrap());
        assert_eq!(by_id["login"]["status"], status);
        assert_eq!(by_id["login"]["verified"], applied);
        let account = &hub.status("work").unwrap()["account"];
        assert_eq!(
            account["state"],
            if applied { "active" } else { "auth_required" }
        );
        assert_eq!(by_id["instance_state"], account["state"]);
        assert_eq!(
            account["config_generation"],
            current.config_generation + u64::from(applied)
        );
    }
}

#[test]
fn repeated_login_starts_reuse_the_pending_driver_and_publish_the_verified_account() {
    let dir = tempfile::tempdir().unwrap();
    let factory = crate::drivers::ScriptedFactory::new();
    let account = factory.account("work");
    let (tx, rx) = std::sync::mpsc::channel();
    let providers = dir.path().to_owned();
    let hub = open_hub(
        &providers,
        factory,
        Arc::new(move |event| {
            // The sign-in worker owns the temporary state until its last callback.
            let _keep_state = &dir;
            if event.event_type == ev::ACCOUNT_LOGIN_COMPLETED {
                let _ = tx.send(event.payload);
            }
        }),
    );
    add(&hub, "work");
    account.script_login(
        crate::setup::LoginProgress {
            verification_uri: Some("https://example.invalid/device".into()),
            user_code: Some("DEMO-0000".into()),
            ..Default::default()
        },
        Ok(LoginOutcome {
            verified: true,
            detail: "fixture accepted".into(),
            ..Default::default()
        }),
    );
    let started = hub.login_start("work").unwrap();
    let duplicate = hub.login_start("work").unwrap();
    assert_eq!(started["started"], true);
    assert_eq!(duplicate["started"], false);
    assert_eq!(started["login"]["login_id"], duplicate["login"]["login_id"]);
    assert_eq!(duplicate["login"]["status"], "pending");
    account.release_login();
    let event = rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
    assert_eq!(event["loginId"], started["login"]["login_id"]);
    assert_eq!(event["accountId"], "work");
    assert_eq!(event["verified"], true);
    assert_eq!(hub.status("work").unwrap()["account"]["state"], "active");
    assert_eq!(account.counters().logins, 1);
}
