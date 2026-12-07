use super::*;

#[test]
fn daemon_call_forwards_optional_fields_and_enforces_their_limits() {
    let (host, requests) = host_with_recording_transport();
    for (op, method, input, expected) in [
        (
            "orc_peer_send",
            "orc.peer.send",
            json!({"message_id":"m","from_project_id":"p","to_project_id":"q","to_computer":" desk ","text":"hi","wake":false,"metadata":{"label":"fixture"}}),
            json!({"message_id":"m","from_project_id":"p","to_project_id":"q","to_computer":"desk","text":"hi","wake":false,"metadata":{"label":"fixture"}}),
        ),
        (
            "orc_peer_reply",
            "orc.peer.reply",
            json!({"project_id":"p","message_id":"m","text":"answer","metadata":{"reply":true}}),
            json!({"project_id":"p","message_id":"m","text":"answer","metadata":{"reply":true}}),
        ),
        (
            "provider_account_list",
            "provider.account.list",
            json!({"include_removed":true}),
            json!({"include_removed":true}),
        ),
        (
            "connector_account_list",
            "connector.account.list",
            json!({"kind":" github "}),
            json!({"kind":"github"}),
        ),
        (
            "config_set_local",
            "config.set_local",
            json!({"path":" fixture.enabled ","value":false,"scope":"runtime","expected_generation":4}),
            json!({"path":"fixture.enabled","value":false,"scope":"runtime","expected_generation":4}),
        ),
        (
            "task_respond",
            "task.respond",
            json!({"task_id":"t","expected_revision":2,"command_id":"response","response":"request_revision","feedback":"Adjust this","reason":"review","wait":false}),
            json!({"task_id":"t","expected_revision":2,"command_id":"response","response":"request_revision","feedback":"Adjust this","reason":"review","wait":false}),
        ),
        (
            "orc_peer_messages",
            "orc.peer.messages",
            json!({"project_id":"p","limit":999}),
            json!({"project_id":"p","limit":500}),
        ),
        (
            "activity_list",
            "activity.list",
            json!({"project_id":"p","run_id":"r","agent":"a","kind":"changes","only_tamma":true,"before_seq":"82","limit":0}),
            json!({"project_id":"p","run_id":"r","agent":"a","kind":"changes","only_tamma":true,"before_seq":"82","limit":1}),
        ),
        (
            "activity_updates",
            "activity.updates",
            json!({"project_id":"p","after_seq":"4","limit":123}),
            json!({"project_id":"p","after_seq":"4","limit":100}),
        ),
        (
            "diff_page",
            "worktree.diff",
            json!({"turn_id":"t","worktree_id":"w","cursor":{"file":3,"hunk":2,"row":1},"max_rows":3000}),
            json!({"turn_id":"t","worktree_id":"w","cursor":{"file":3,"hunk":2,"row":1},"max_rows":2000}),
        ),
        (
            "provider_account_register",
            "provider.account.register",
            json!({"driver":"example","instance_id":"a","base_url":" https://api.example.invalid ","account":" team ","plan":" monthly ","billing":"api","account_home":"isolated","credential":{"source":"inline","value":"fixture"}}),
            json!({"driver":"example","instance_id":"a","config":{"base_url":"https://api.example.invalid"},"account":"team","plan":"monthly","billing":"api","account_home":"isolated","credential":{"source":"inline","value":"fixture"}}),
        ),
        (
            "provider_account_update",
            "provider.account.update",
            json!({"instance_id":"a","binary":" /fixture/tool ","models":[" first ","second"],"account_home":"system","default_model":"second"}),
            json!({"instance_id":"a","binary":"/fixture/tool","models":["first","second"],"account_home":"system","default_model":"second"}),
        ),
        (
            "provider_detect",
            "provider.detect",
            json!({"driver":"codex","instance_id":"a","binary":" /fixture/cli "}),
            json!({"driver":"codex","instance_id":"a","binary":"/fixture/cli"}),
        ),
        (
            "provider_turn_start",
            "provider.turn.start",
            json!({"workflow_id":"w","input":"go","task":"ask","approval_timeout_ms":2000,"interactive":true}),
            json!({"workflow_id":"w","input":"go","task":"ask","approval_timeout_ms":2000,"interactive":true}),
        ),
        (
            "document_list",
            "document.list",
            json!({"document_type":"plan","limit":555}),
            json!({"document_type":"plan","limit":100}),
        ),
        (
            "remote_config_set",
            "remote.config.set",
            json!({"lan_enabled":true,"relay_enabled":false,"lan_bind":" ::1 ","lan_port":9999}),
            json!({"lan":{"enabled":true,"bind":"::1","port":9999},"relay":{"enabled":false}}),
        ),
        (
            "device_peer_connect",
            "device.peer.connect",
            json!({"uri":"tamma://pair?v=1","route":" wss://example.invalid/socket "}),
            json!({"uri":"tamma://pair?v=1","route":"wss://example.invalid/socket"}),
        ),
    ] {
        let mut request = input;
        request["op"] = json!(op);
        assert_eq!(
            host.invoke("daemon_call", json!({"op":request})).unwrap(),
            json!({"received":true}),
            "{op}"
        );
        let sent = requests.try_recv().unwrap();
        assert_eq!(sent["method"], method);
        assert_eq!(sent["params"], expected, "{op}");
    }
    for request in [
        json!({"op":"orc_peer_reply","project_id":"p","message_id":"m","text":"reply","metadata":[]}),
        json!({"op":"orc_peer_reply","project_id":"p","message_id":"m","text":""}),
        json!({"op":"provider_detect"}),
        json!({"op":"provider_detect","driver":"codex","binary":"../tool"}),
        json!({"op":"provider_account_register","instance_id":"a","driver":"x","binary":"../tool"}),
        json!({"op":"provider_account_register","instance_id":"a","driver":"x","accent_color":"red"}),
        json!({"op":"provider_account_update","instance_id":"a","binary":"../tool"}),
        json!({"op":"provider_turn_start","workflow_id":"w","input":" "}),
        json!({"op":"config_set_local","path":"bad key","value":true}),
        json!({"op":"project_tamma_model_clear","project_id":"a".repeat(128)}),
        json!({"op":"task_respond","task_id":"t","expected_revision":1,"response":"skip"}),
        json!({"op":"task_respond","task_id":"t","expected_revision":1,"response":"retry","reason":"a".repeat(4001)}),
        json!({"op":"task_respond","task_id":"t","expected_revision":1,"response":"accept","answers":[{"questionId":"q","answer":"a".repeat(4001)}]}),
        json!({"op":"activity_list","project_id":"p","before_seq":"not-a-sequence"}),
        json!({"op":"activity_updates","project_id":"p","after_seq":"1","kind":"unexpected"}),
        json!({"op":"diff_page","worktree_id":"wt"}),
        json!({"op":"orc_peer_send","from_project_id":"p","to_project_id":"q","text":"x","metadata":[]}),
        json!({"op":"provider_account_register","driver":"x","instance_id":"a","base_url":"unsupported://host"}),
        json!({"op":"provider_account_register","driver":"x","instance_id":"a","billing":"other"}),
        json!({"op":"provider_turn_start","workflow_id":"w","input":"go","approval_timeout_ms":50}),
        json!({"op":"remote_config_set","lan_enabled":true,"relay_enabled":false,"lan_bind":"address"}),
        json!({"op":"device_peer_connect","uri":"tamma://pair?v=2","route":"https://example.invalid"}),
    ] {
        let error = host
            .invoke("daemon_call", json!({"op":request}))
            .unwrap_err();
        assert_eq!(error["code"], "DAEMON_OP.INVALID", "{request}");
        assert!(requests.try_recv().is_err());
    }
}

#[test]
fn startup_loads_preferences_and_routes_urls_from_the_registered_plugin() {
    use tauri::{Emitter, Listener};
    let test = "daemon_link::host_command_tests::bridge_contracts::startup_loads_preferences_and_routes_urls_from_the_registered_plugin";
    if crate::daemon_ops::daemon_op_cases::run_in_fixture(test) {
        return;
    }
    let (primary, context) = crate::startup_context();
    assert!(primary.is_some());
    assert_eq!(context.config().identifier, "dev.tamma.desktop");
    let state_dir = std::env::var_os("TAMMA_HOME").unwrap();
    assert!(tamma_core::tool_path::excluded_roots()
        .iter()
        .any(|root| root.canonicalize().unwrap()
            == PathBuf::from(&state_dir).canonicalize().unwrap()));
    let mut host = Host::new(Default::default());
    std::fs::write(host.directory.path().join("background-on-close"), "on").unwrap();
    let (send, recv) = std::sync::mpsc::channel();
    host.app.listen(ipc::EVENT_CHANNEL, move |event| {
        send.send(serde_json::from_str::<Value>(event.payload()).unwrap())
            .unwrap();
    });
    crate::shell::setup_with_menus(&mut host.app, |app| {
        app.state::<ipc::BridgeState>().set_tray_available(true);
        Ok(())
    })
    .unwrap();
    assert!(host.app.state::<ipc::BridgeState>().background_on_close());
    let url = "tamma://new?issue=issue-7&workflow=work-2&provider=codex";
    let route = host
        .invoke("validate_deep_link", json!({"url":url}))
        .unwrap();
    assert_eq!(
        route["route"]["prefill"],
        json!({"issue":"issue-7","workflow":"work-2","provider":"codex"})
    );
    host.app.emit("deep-link://new-url", vec![url]).unwrap();
    assert!(recv.try_iter().any(|event| event == route));
}

#[test]
fn settings_detects_requested_providers_and_system_tools_in_order() {
    use std::os::unix::fs::PermissionsExt;
    let test = "daemon_link::host_command_tests::bridge_contracts::settings_detects_requested_providers_and_system_tools_in_order";
    if crate::daemon_ops::daemon_op_cases::run_in_fixture(test) {
        return;
    }
    let bin = PathBuf::from(std::env::var_os("PATH").unwrap());
    let env = crate::account_env::launch_env();
    for name in providers::KNOWN_CLI_DRIVERS
        .iter()
        .map(|driver| providers::binary_candidates(driver)[0])
        .chain(["git", "node", "npm", "gh"])
    {
        let path = bin.join(name);
        std::fs::write(
            &path,
            "#!/bin/sh\nif [ \"$1\" = --version ]; then echo '3.2.1'; else echo 'signed in'; fi\n",
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            providers::resolve_executable_in_env(name, &env, false),
            Some(path)
        );
    }
    let host = Host::new(Default::default());
    let single = host
        .invoke(
            "detect_provider",
            json!({"driver":"claude","binary":bin.join("claude")}),
        )
        .unwrap();
    assert_eq!(single["auth_state"], "authenticated");
    assert_eq!(single["driver"], "claudeAgent");
    assert_eq!(single["binary_path"], json!(bin.join("claude")));
    assert_eq!(single["version"], "3.2.1");
    for (request, ids) in [
        (
            json!({"drivers":["codex","claude"]}),
            vec!["codex", "claudeAgent"],
        ),
        (json!({}), providers::KNOWN_CLI_DRIVERS.to_vec()),
    ] {
        let list = host.invoke("detect_providers", request).unwrap();
        let rows = list.as_array().unwrap();
        assert_eq!(rows.len(), ids.len());
        let time = rows[0]["checked_at_ms"].as_i64().unwrap();
        assert!(time > 0);
        for (row, id) in rows.iter().zip(ids) {
            assert_eq!(row["driver"], id);
            assert_eq!(row["version"], "3.2.1");
            assert_eq!(row["checked_at_ms"], time);
        }
    }
    for (request, ids) in [
        (json!({"tools":["npx","nodejs","npm"]}), vec!["npm", "node"]),
        (json!({}), crate::system_tools::CORE_SYSTEM_TOOLS.to_vec()),
    ] {
        let list = host.invoke("detect_system_tools", request).unwrap();
        let rows = list.as_array().unwrap();
        assert_eq!(rows.len(), ids.len());
        for (row, id) in rows.iter().zip(ids) {
            assert_eq!(row["id"], id);
            assert_eq!(row["installed"], true);
            assert_eq!(row["binaryPath"], json!(bin.join(id)));
        }
    }
}

#[test]
fn each_rejected_deep_link_delivers_its_stable_code_and_display_message() {
    use tauri::Listener;
    let host = Host::new(Default::default());
    let (send, recv) = std::sync::mpsc::channel();
    host.app.listen(ipc::EVENT_CHANNEL, move |event| {
        send.send(serde_json::from_str::<Value>(event.payload()).unwrap())
            .unwrap();
    });
    let long = "a".repeat(crate::deep_link::MAX_URL_LEN + 1);
    for (raw, code, message) in [
        (
            "tamma://decision/a/b",
            "UNEXPECTED_PATH",
            "does not accept this path",
        ),
        (long.as_str(), "TOO_LONG", "deep link exceeds"),
        ("invalid", "MALFORMED", "not a valid URL"),
        ("https://inbox", "WRONG_SCHEME", "only tamma://"),
        (
            "tamma://user@inbox",
            "EMBEDDED_CREDENTIALS",
            "may not embed credentials",
        ),
        (
            "tamma://inbox:91",
            "PORT_NOT_ALLOWED",
            "may not specify a port",
        ),
        (
            "tamma://inbox#page",
            "FRAGMENT_NOT_ALLOWED",
            "may not carry a fragment",
        ),
        ("tamma://oops", "UNKNOWN_ROUTE", "unknown route 'oops'"),
        (
            "tamma://new/extra",
            "UNEXPECTED_PATH",
            "does not accept this path",
        ),
        (
            "tamma://new?other=1",
            "UNKNOWN_PARAM",
            "unknown parameter 'other'",
        ),
        (
            "tamma://new?repo=a&repo=b",
            "DUPLICATE_PARAM",
            "'repo' given twice",
        ),
        (
            "tamma://new?repo=.",
            "INVALID_ID",
            "'repo' is not a valid identifier",
        ),
        (
            "tamma://new?autonomy=many",
            "INVALID_VALUE",
            "must be an integer",
        ),
        ("tamma://new?autonomy=101", "INVALID_VALUE", "within 0-100"),
        (
            "tamma://new?source=%21",
            "INVALID_VALUE",
            "short plain label",
        ),
        (
            "tamma://new?prompt=password%3Dfixture",
            "SECRET_LIKE_VALUE",
            "secrets are prohibited in links",
        ),
    ] {
        let error = host
            .invoke("validate_deep_link", json!({"url":raw}))
            .unwrap_err();
        assert_eq!(error["code"], format!("DEEPLINK.{code}"));
        assert!(
            error["message"].as_str().unwrap().contains(message),
            "{error}"
        );
        ipc::route_deep_link(host.app.handle(), raw);
        assert_eq!(
            recv.try_recv().unwrap(),
            json!({"kind":"shell.deep_link_rejected","code":error["code"],"message":error["message"]})
        );
    }
}

#[test]
fn reopening_recreates_only_the_configured_main_window() {
    let mut context = mock_context(noop_assets());
    context.config_mut().app.windows = vec![tauri::utils::config::WindowConfig {
        label: "main".into(),
        ..Default::default()
    }];
    let app = mock_builder().build(context).unwrap();
    // MockRuntime creates configured windows during setup, which this app has not run.
    assert!(app.get_webview_window("main").is_none());
    let focus = ipc::focus_window(app.handle());
    assert!(app.get_webview_window("main").is_some());
    assert!(focus.focused || focus.attention_requested);
    let mut context = mock_context(noop_assets());
    context.config_mut().app.windows.clear();
    let app = mock_builder().build(context).unwrap();
    let focus = ipc::focus_window(app.handle());
    assert!(!focus.focused && !focus.attention_requested);
    assert!(app.webview_windows().is_empty());
}

#[test]
fn gh_failures_report_status_without_binding_an_account() {
    use std::os::unix::fs::PermissionsExt;
    let test = "daemon_link::host_command_tests::bridge_contracts::gh_failures_report_status_without_binding_an_account";
    if crate::daemon_ops::daemon_op_cases::run_in_fixture(test) {
        return;
    }
    let bin = PathBuf::from(std::env::var_os("PATH").unwrap());
    let gh = bin.join("gh");
    let (host, requests) = host_with_recording_transport();
    std::fs::write(&gh, "#!/bin/sh\nprintf fixture").unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();
    let offline = Host::new(Default::default());
    assert_eq!(
        offline
            .invoke("connector_connect_gh_cli", json!({"confirmed":true}))
            .unwrap_err()["code"],
        "DAEMON.NOT_CONNECTED"
    );
    std::fs::write(&gh, "#!/absent-test-interpreter\n").unwrap();
    let unavailable = host.invoke("gh_cli_status", json!({})).unwrap();
    assert_eq!(unavailable["available"], false);
    assert_eq!(
        host.invoke("connector_connect_gh_cli", json!({"confirmed":true}))
            .unwrap_err()["code"],
        "CONNECTOR.GH_CLI_UNAVAILABLE"
    );
    for (body, code) in [
        (
            "echo 'Logged in to github.com as a' >&2; exit 1",
            "CONNECTOR.GH_CLI_NOT_SIGNED_IN",
        ),
        ("printf '\\377'", "CONNECTOR.GH_CLI_BAD_TOKEN"),
        ("echo first; echo second", "CONNECTOR.GH_CLI_BAD_TOKEN"),
        ("echo '   '", "CONNECTOR.GH_CLI_BAD_TOKEN"),
    ] {
        std::fs::write(&gh, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            connectors::resolve_gh_binary_in_env(&crate::account_env::launch_env(), false),
            Some(gh.clone())
        );
        let status = host.invoke("gh_cli_status", json!({})).unwrap();
        assert_eq!(status["available"], true);
        assert_eq!(status["loggedIn"], false);
        assert_eq!(status["login"], Value::Null);
        let failure = host
            .invoke(
                "connector_connect_gh_cli",
                json!({"confirmed":true,"accountId":"bound"}),
            )
            .unwrap_err();
        assert_eq!(failure["code"], code);
        assert!(requests.try_recv().is_err());
    }
}

#[test]
fn settings_edit_errors_name_the_invalid_field_and_send_no_daemon_request() {
    use crate::daemon_ops::daemon_op_cases::CASES;
    let (host, requests) = host_with_recording_transport();
    let answers = vec![json!({"question_id":"q","answer":"choice"}); 9];
    for (name, changes, detail) in [
        (
            "pr_review",
            json!({"comments":vec![json!({"path":"file","line":1,"body":"note"});51]}),
            "inline comments",
        ),
        (
            "pty_spawn",
            json!({"worktree_id":null}),
            "worktree_id or cwd",
        ),
        ("pty_write", json!({"data":""}), "data must not be empty"),
        (
            "provider_account_register",
            json!({"models":vec!["model";65]}),
            "64 models",
        ),
        (
            "provider_account_update",
            json!({"models":vec!["model";257]}),
            "256 models",
        ),
        (
            "provider_account_update",
            json!({"accent_color":"yellow"}),
            "accent_color",
        ),
        (
            "provider_account_update",
            json!({"context_tokens": 10_000_001u64}),
            "context_tokens",
        ),
        (
            "provider_account_credential_set",
            json!({"credential":{"source":"inline","value":" "}}),
            "credential value",
        ),
        (
            "provider_account_credential_set",
            json!({"credential":{"source":"env","var":"_"}}),
            "credential env var",
        ),
        ("usage_totals", json!({"group_by":["other"]}), "group_by"),
        (
            "governance_dial_set",
            json!({"value":101}),
            "between 0 and 100",
        ),
        (
            "governance_tutorial_complete",
            json!({"level":101}),
            "starting level",
        ),
        (
            "governance_tutorial_complete",
            json!({"ticks":[]}),
            "ticked statements",
        ),
        (
            "config_provenance",
            json!({"path":"unsaved field"}),
            "dotted config key",
        ),
        (
            "config_set_local",
            json!({"value":null}),
            "value must not be null",
        ),
        (
            "config_set_local",
            json!({"scope":"device"}),
            "scope must be",
        ),
        (
            "connector_account_bind",
            json!({"credential_kind":"manual"}),
            "credential_kind",
        ),
        (
            "connector_account_bind",
            json!({"secret":""}),
            "credential must be",
        ),
        (
            "connector_account_bind",
            json!({"kind":"jira","host":null}),
            "server host",
        ),
        (
            "connector_account_bind",
            json!({"kind":"jira","username":null}),
            "email address",
        ),
        (
            "connector_account_bind",
            json!({"scopes":vec!["repo";33]}),
            "too many connector scopes",
        ),
        (
            "connector_account_bind",
            json!({"scopes":["bad scope"]}),
            "invalid connector scope",
        ),
        ("brain_run_start", json!({"title":""}), "title must be"),
        (
            "brain_run_start",
            json!({"summary":"x".repeat(4001)}),
            "summary must be",
        ),
        (
            "brain_run_start",
            json!({"labels":vec!["bug";17]}),
            "16 labels",
        ),
        (
            "brain_run_start",
            json!({"language":""}),
            "language must be",
        ),
        (
            "requirements_respond",
            json!({"answers":answers}),
            "8 answers",
        ),
        ("devruns_respond", json!({"answers":answers}), "8 answers"),
        (
            "device_pair_approve",
            json!({"sas":"0".repeat(17)}),
            "short verification code",
        ),
        (
            "device_peer_complete",
            json!({"sas":"12"}),
            "verification code",
        ),
        (
            "device_peer_complete",
            json!({"label":"a".repeat(65)}),
            "computer name",
        ),
    ] {
        let (_, _, fields, _) = CASES
            .iter()
            .find(|case| case.0 == name)
            .unwrap_or_else(|| panic!("fixture for {name}"));
        let mut op: Value = serde_json::from_str(fields).unwrap();
        op["op"] = json!(name);
        op.as_object_mut()
            .unwrap()
            .extend(changes.as_object().unwrap().clone());
        let error = host.invoke("daemon_call", json!({"op":op})).unwrap_err();
        assert_eq!(error["code"], "DAEMON_OP.INVALID", "{name}: {error}");
        assert!(
            error["message"].as_str().unwrap().contains(detail),
            "{name}: {error}"
        );
        assert!(requests.try_recv().is_err());
    }
}

#[test]
fn project_root_reset_and_save_propagate_configuration_write_failures() {
    let host = Host::new(Default::default());
    // Resetting with no preference file is already at the default root.
    let default = host
        .invoke("projects_root_set", json!({"path":null}))
        .unwrap();
    assert_eq!(default["isDefault"], true);
    let file = host.directory.path().join("projects-root");
    std::fs::create_dir(&file).unwrap();
    let root = host.directory.path().canonicalize().unwrap().join("work");
    for path in [json!(root), Value::Null] {
        let err = host
            .invoke("projects_root_set", json!({"path":path}))
            .unwrap_err();
        assert_eq!(err["code"], "SETTINGS.WRITE");
        assert_eq!(
            host.invoke("projects_root_get", json!({})).unwrap(),
            default
        );
        assert!(file.is_dir());
    }
}

#[test]
fn debug_output_for_settings_credentials_matches_what_can_be_logged() {
    use crate::daemon_ops::{ConnectorSecretInput, ProviderCredentialInput};
    let fixture = "fixture-secret-value";
    assert_eq!(
        format!("{:?}", ConnectorSecretInput::new(fixture.into())),
        "ConnectorSecret([REDACTED])"
    );
    assert_eq!(
        format!(
            "{:?}",
            ProviderCredentialInput::Inline {
                value: fixture.into()
            }
        ),
        "Inline([REDACTED])"
    );
    assert_eq!(
        format!(
            "{:?}",
            ProviderCredentialInput::Env {
                var: "TEST_ACCOUNT_KEY".into()
            }
        ),
        "Env(TEST_ACCOUNT_KEY)"
    );
}

#[test]
fn native_close_to_tray_keeps_the_window_and_dismisses_the_quit_prompt() {
    use crate::lifecycle::{LifecycleEvent, LifecycleState};
    use tauri::{Listener, RunEvent, WindowEvent};
    let temp = tempfile::tempdir().unwrap();
    let mut context = mock_context(noop_assets());
    context.config_mut().app.windows.clear();
    context.config_mut().app.app_directories_override = Some(
        tauri::utils::config::AppDirectoriesOverride::Root(temp.path().to_owned()),
    );
    std::fs::write(temp.path().join("background-on-close"), "on").unwrap();
    let link = Arc::new(DaemonLink::default());
    link.quit_requested
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let app = mock_builder()
        .manage(ipc::BridgeState::default())
        .manage(link.clone())
        .build(context)
        .unwrap();
    let window = WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    let state = app.state::<ipc::BridgeState>();
    state.load_preferences(app.handle());
    state.set_tray_available(true);
    for event in [LifecycleEvent::BeginConnect, LifecycleEvent::DaemonAttached] {
        state.apply(app.handle(), event).unwrap();
    }
    let (tx, rx) = std::sync::mpsc::channel();
    app.listen(ipc::EVENT_CHANNEL, move |event| {
        tx.send(serde_json::from_str::<Value>(event.payload()).unwrap())
            .unwrap();
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let code = app.run_return(move |app, event| match event {
        RunEvent::Ready => window.close().unwrap(),
        RunEvent::WindowEvent {
            event: event @ WindowEvent::CloseRequested { .. },
            ..
        } => {
            crate::shell::on_window_event(&window.as_ref().window(), &event);
        }
        RunEvent::MainEventsCleared => {
            assert!(
                std::time::Instant::now() < deadline,
                "the mock window did not close"
            );
            let state = app.state::<ipc::BridgeState>();
            if state.lifecycle() == LifecycleState::Background {
                assert!(!link.quit_blocked());
                assert!(app.get_webview_window("main").is_some());
                window.destroy().unwrap();
            }
        }
        RunEvent::ExitRequested { .. } => assert_eq!(
            app.state::<ipc::BridgeState>().lifecycle(),
            LifecycleState::Background
        ),
        other => crate::shell::on_run_event(app, other),
    });
    assert_eq!(code, 0);
    assert_eq!(
        rx.try_iter().collect::<Vec<_>>(),
        vec![
            json!({"kind":"shell.lifecycle","state":"background"}),
            json!({"kind":"shell.quit_prompt_closed"})
        ]
    );
}

#[test]
fn an_operation_without_a_daemon_returns_the_connection_error() {
    let host = Host::new(Default::default());
    let error = host
        .invoke(
            "daemon_call",
            json!({"op":{"op":"workflow_status","workflow_id":"job"}}),
        )
        .unwrap_err();
    assert_eq!(error["code"], "DAEMON.NOT_CONNECTED");
}

#[test]
fn confirmed_quit_exits_even_if_the_event_loop_cannot_process_the_exit_request() {
    const CHILD: &str = "TAMMA_TEST_QUIT_PROCESS";
    if std::env::var_os(CHILD).is_some() {
        let host = Host::new(Default::default());
        // MockRuntime has no native request_exit implementation. The timer started by
        // quit_ui must still end this isolated process if the mocked event loop gets stuck.
        let handle = host.app.handle().clone();
        let _request = tauri::async_runtime::spawn(async move {
            ipc::request_quit(handle, Some(ipc::QuitChoice::Quit)).await;
        });
        let (_keep_open, wait) = std::sync::mpsc::channel::<()>();
        let _ = wait.recv_timeout(ipc::EXIT_GRACE + Duration::from_secs(10));
        panic!("the fallback timer did not exit the process");
    }
    let temp = tempfile::tempdir().unwrap();
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact","daemon_link::host_command_tests::bridge_contracts::confirmed_quit_exits_even_if_the_event_loop_cannot_process_the_exit_request","--nocapture"])
        .env(CHILD,"1").env("TAMMA_HOME",temp.path()).env("HOME",temp.path()).output().unwrap();
    assert_eq!(
        child.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&child.stderr)
    );
    assert!(
        String::from_utf8_lossy(&child.stderr).contains("the app did not exit in time; ending it")
    );
}

#[test]
fn every_native_human_signal_reaches_the_daemon_with_its_attestation() {
    use crate::daemon_ops::HumanSignal;
    let name = "daemon_link::host_command_tests::bridge_contracts::every_native_human_signal_reaches_the_daemon_with_its_attestation";
    if crate::daemon_ops::daemon_op_cases::run_in_fixture(name) {
        return;
    }
    fn expected(signal: HumanSignal) -> Value {
        match signal {
            HumanSignal::MouseMoved { x, y } => json!({"signal":"mouse_moved", "x":x, "y":y}),
            HumanSignal::AppRestarted { pid } => json!({"signal":"app_restarted","pid":pid}),
            HumanSignal::KeyPressed => json!({"signal":"key_pressed"}),
            HumanSignal::KillSwitch => json!({"signal":"kill_switch"}),
            HumanSignal::ScreenLocked => json!({"signal":"screen_locked"}),
            HumanSignal::ObserverLost => json!({"signal":"observer_lost"}),
        }
    }
    let (host, requests) = host_with_recording_transport();
    for signal in [
        HumanSignal::MouseMoved { x: -8, y: 144 },
        HumanSignal::AppRestarted { pid: 189 },
        HumanSignal::KeyPressed,
        HumanSignal::KillSwitch,
        HumanSignal::ScreenLocked,
        HumanSignal::ObserverLost,
    ] {
        let mut params = expected(signal);
        let response = host.invoke("daemon_call", json!({"op":{"op":"computer_use_human_input","human_confirmed":true,"signal":params}})).unwrap();
        assert_eq!(response, json!({"received":true}));
        params["consent_attestation"] = json!("testattestation");
        let request = requests.try_recv().unwrap();
        assert_eq!(request["method"], "computer_use.human_input");
        assert_eq!(request["params"], params);
    }
}

#[test]
fn worker_failures_reach_the_webview_and_release_the_clone_request() {
    let test="daemon_link::host_command_tests::bridge_contracts::worker_failures_reach_the_webview_and_release_the_clone_request";
    if crate::daemon_ops::daemon_op_cases::run_in_fixture(test) {
        return;
    }
    std::env::set_var("TAMMA_TEST_WORKER_FAILURE", "1");
    let host = Host::new(Default::default());
    for (command, args, code, message) in [
        (
            "gh_cli_status",
            json!({}),
            "CONNECTOR.GH_CLI_UNAVAILABLE",
            "Could not check GitHub CLI status",
        ),
        (
            "connector_connect_gh_cli",
            json!({"confirmed":true}),
            "CONNECTOR.GH_CLI_UNAVAILABLE",
            "Could not read GitHub CLI sign-in",
        ),
        (
            "detect_provider",
            json!({"driver":"codex"}),
            "PROVIDER.DETECT_FAILED",
            "provider detection task failed",
        ),
        (
            "detect_providers",
            json!({"drivers":["claude"]}),
            "PROVIDER.DETECT_FAILED",
            "provider detection task failed",
        ),
        (
            "detect_system_tools",
            json!({"tools":["git"]}),
            "SYSTEM_TOOL.DETECT_FAILED",
            "Could not check tools",
        ),
        (
            "project_create",
            json!({"name":"worker-test"}),
            "PROJECT.ROOT_UNAVAILABLE",
            "Tamma couldn't make the project's folder",
        ),
        (
            "project_clone",
            json!({"url":"https://example.invalid/o/repo","requestId":"failed"}),
            "GIT.CLONE_FAILED",
            "git couldn't clone that repository",
        ),
    ] {
        assert_eq!(
            host.invoke(command, args).unwrap_err(),
            json!({"code":code,"message":message}),
            "{command}"
        );
    }
    assert_eq!(
        host.invoke("project_clone_cancel", json!({"requestId":"failed"}))
            .unwrap(),
        false
    );
}

#[tokio::test]
async fn project_chooser_uses_the_saved_start_and_keeps_it_on_invalid_or_lost_replies() {
    use tauri_plugin_dialog::FilePath;
    let host = Host::new(Default::default());
    let selected = host
        .directory
        .path()
        .canonicalize()
        .unwrap()
        .join("Selected");
    std::fs::create_dir(&selected).unwrap();
    let saved = project_create::pick_root_with(host.app.handle(), |_, tx| {
        tx.send(Some(FilePath::Path(selected.clone()))).unwrap()
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(saved.path, selected);
    for invalid_path in [true, false] {
        let result = project_create::pick_root_with(host.app.handle(), |start, tx| {
            assert_eq!(start.as_deref(), Some(selected.as_path()));
            if invalid_path {
                tx.send(Some(FilePath::Url(
                    "https://example.invalid/".parse().unwrap(),
                )))
                .unwrap();
            }
        })
        .await
        .unwrap_err();
        assert_eq!(
            result.code,
            if invalid_path {
                "DIALOG.PATH"
            } else {
                "DIALOG.CLOSED"
            }
        );
        assert_eq!(
            host.invoke("projects_root_get", json!({})).unwrap()["path"],
            json!(selected)
        );
    }
}

#[test]
fn navigation_plugin_reads_the_mock_webview_and_rejects_external_documents() {
    use tauri::plugin::Plugin;
    let host = Host::new(Default::default());
    let mut guard = crate::shell::navigation_guard();
    assert!(guard.on_navigation(
        host.window.as_ref(),
        &"tauri://localhost/index.html".parse().unwrap()
    ));
    assert!(!guard.on_navigation(
        host.window.as_ref(),
        &"https://example.invalid".parse().unwrap()
    ));
    crate::shell::on_window_event(
        &host.window.as_ref().window(),
        &tauri::WindowEvent::Destroyed,
    );
    assert!(host.app.get_webview_window("main").is_some());
}

#[test]
fn missing_gh_and_git_report_where_to_repair_the_installation() {
    let name = "daemon_link::host_command_tests::bridge_contracts::missing_gh_and_git_report_where_to_repair_the_installation";
    if crate::daemon_ops::daemon_op_cases::run_in_fixture(name) {
        return;
    }
    let bin = PathBuf::from(std::env::var_os("PATH").unwrap());
    let mut other_dirs = providers::search_dirs(&crate::account_env::launch_env(), false);
    other_dirs.retain(|dir| dir != &bin);
    tamma_core::tool_path::set_excluded_roots(other_dirs);
    let (host, requests) = host_with_recording_transport();
    assert_eq!(
        host.invoke("gh_cli_status", json!({})).unwrap(),
        json!({"available":false,"loggedIn":false,"login":null,"host":"github.com"})
    );
    let error = host
        .invoke("connector_connect_gh_cli", json!({"confirmed":true}))
        .unwrap_err();
    assert_eq!(error["code"], "CONNECTOR.GH_CLI_UNAVAILABLE");
    assert!(error["message"]
        .as_str()
        .unwrap()
        .contains("could not be found"));
    let error = host
        .invoke(
            "project_clone",
            json!({"url":"https://example.invalid/o/repo","requestId":"missing"}),
        )
        .unwrap_err();
    assert_eq!(error["code"], "GIT.NOT_FOUND");
    assert_eq!(
        host.invoke("project_clone_cancel", json!({"requestId":"missing"}))
            .unwrap(),
        false
    );
    assert!(requests.try_recv().is_err());
}
