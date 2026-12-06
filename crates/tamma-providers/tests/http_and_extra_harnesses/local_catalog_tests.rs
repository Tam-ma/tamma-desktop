use super::*;
use std::os::unix::fs::PermissionsExt;

#[test]
fn account_models_are_read_from_the_configured_peer() {
    for (wire, mode) in [
        ("pi", "--list-models"),
        ("opencode", "models"),
        ("gemini", ""),
        ("cursor", ""),
    ] {
        let (tmp, mut ctx) = mk_ctx(wire, json!({}), None);
        let tool = tmp.path().join("fixture-peer");
        let script = |s: &str| {
            std::fs::write(&tool, s).unwrap();
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o700)).unwrap();
        };
        ctx.instance.config = json!({"binary":tool});
        let driver = ExtraHarnessDriver::for_driver(&ctx.instance.driver).unwrap();
        script("#!/bin/sh\ncase \"$1\" in\nmodels) echo fixture/m ;;\n--list-models) echo 'provider model'; echo 'fixture m' ;;\n*) exit 3 ;;\nesac\n");
        if mode.is_empty() {
            assert_eq!(
                driver.discover_models(&ctx).unwrap_err().kind,
                ErrorKind::Unsupported
            );
        } else {
            assert_eq!(driver.discover_models(&ctx).unwrap(), ["fixture/m"]);
            if wire == "pi" {
                // Pi has a list: an answer Tamma can't read is a failed call, not "no list".
                script("#!/bin/sh\necho 'something else'\n");
                assert_eq!(
                    driver.discover_models(&ctx).unwrap_err().kind,
                    ErrorKind::Unknown
                );
            }
            script("#!/bin/sh\nexit 3\n");
            assert_eq!(
                driver.discover_models(&ctx).unwrap_err().kind,
                ErrorKind::Unavailable
            );
        }
    }
}

#[test]
fn login_success_is_checked_against_the_official_status_answer() {
    use tamma_providers::driver::TurnControl;
    use tamma_providers::setup::default_login;
    let (tmp, mut ctx) = mk_ctx("opencode", json!({}), None);
    let tool = tmp.path().join("fixture-peer");
    ctx.instance.config = json!({"binary":tool,"auth_status_args":["check"]});
    let driver = ExtraHarnessDriver::for_driver(&ctx.instance.driver).unwrap();
    for expected in [true, false] {
        let value = if expected { "true" } else { "false" };
        std::fs::write(&tool,format!("#!/bin/sh\ncase \"$*\" in\n'auth login') exit 0 ;;\ncheck) echo '{{\"loggedIn\":{value}}}' ;;\n*) exit 8 ;;\nesac\n")).unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o700)).unwrap();
        let outcome = default_login(&driver, &ctx, &TurnControl::new(), &|_| {});
        if expected {
            assert!(outcome.unwrap().verified);
        } else {
            assert_eq!(outcome.unwrap_err().kind, ErrorKind::AuthExpired);
        }
    }
}

#[test]
fn process_connector_round_trips_a_frame_and_reaps_the_peer() {
    use tamma_providers::drivers::ProcessConnector;
    let (dir, ctx) = mk_ctx("pi", json!({}), None);
    let launch = PeerLaunch {
        program: "/bin/sh".into(),
        args: vec![
            "-c".into(),
            "read line; echo 'fixture-error' >&2; echo \"$MODE $line\"; read next".into(),
        ],
        env: vec![("MODE".into(), "isolated".into())],
        cwd: dir.path().to_owned(),
    };
    let mut peer = ProcessConnector.connect(&launch, &ctx).unwrap();
    assert!(peer.control.pid().is_some());
    let stdin = peer.stdin.as_mut().unwrap();
    writeln!(stdin, "frame").unwrap();
    stdin.flush().unwrap();
    assert_eq!(
        peer.lines.recv_timeout(Duration::from_secs(5)).unwrap(),
        "isolated frame\n"
    );
    peer.control.kill();
    assert!(peer.control.wait_for(Duration::from_secs(5)));
    assert_eq!(
        peer.stderr.take().unwrap().join().unwrap().trim(),
        "fixture-error"
    );
    assert!(peer.lines.recv().is_err());
}

#[test]
fn health_reads_the_version_from_each_configured_cli() {
    for wire in ["codex", "opencode", "gemini", "pi", "cursor"] {
        let (dir, mut ctx) = mk_ctx(wire, json!({}), None);
        let tool = dir.path().join("fixture-version");
        std::fs::write(
            &tool,
            "#!/bin/sh\n[ \"$1\" = '--version' ] || exit 2\necho fixture-1.0\n",
        )
        .unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o700)).unwrap();
        ctx.instance.config = json!({"binary":tool});
        let driver = OfficialDriverFactory.driver(&ctx.instance);
        let result = driver.health(&ctx);
        assert_eq!(result.status, HealthStatus::Healthy, "{wire}: {result:?}");
        assert_eq!(result.version.as_deref(), Some("fixture-1.0"));
    }
}

#[test]
fn simulated_charge_and_limit_headers_are_preserved_in_the_turn_result() {
    use tamma_providers::drivers::ScriptedFactory;
    let (_dir, ctx) = mk_ctx("codex", json!({}), None);
    let factory = ScriptedFactory::new();
    let account = factory.account(ctx.instance.instance_id.as_str());
    let driver = factory.driver(&ctx.instance);
    let mut caps = driver.capabilities(&ctx);
    caps.native_fork = !caps.native_fork;
    account.set_capabilities(caps.clone());
    assert_eq!(driver.capabilities(&ctx).native_fork, caps.native_fork);
    account.set_reported_cost(Some(125));
    account.set_headers(&[("x-ratelimit-remaining", "7")]);
    let response = driver.run_turn(&ctx, &req("model", "task")).unwrap();
    assert_eq!(response.reported_cost_micros, Some(125));
    assert_eq!(
        response.headers,
        [("x-ratelimit-remaining".into(), "7".into())]
    );
}
