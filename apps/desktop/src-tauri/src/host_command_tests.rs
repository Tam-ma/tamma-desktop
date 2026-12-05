//! Exercise the same camelCase invoke bodies as the webview, without a native app.
use super::*;
use crate::{cli_install, connectors, ipc, project_create, providers, system_tools, updates};
use serde_json::{json, Value};
use tauri::ipc::{CallbackFn, InvokeBody};
use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets, MockRuntime};
use tauri::webview::InvokeRequest;
use tauri::{Manager, WebviewWindow, WebviewWindowBuilder};
use tokio::io::AsyncWriteExt;

struct Host {
    app: tauri::App<MockRuntime>,
    window: WebviewWindow<MockRuntime>,
    directory: tempfile::TempDir,
}

impl Host {
    fn new(link: Arc<DaemonLink>) -> Self {
        let directory = tempfile::Builder::new()
            .prefix("tamma-host-")
            .tempdir()
            .unwrap();
        let mut context = mock_context(noop_assets());
        context.config_mut().app.app_directories_override = Some(
            tauri::utils::config::AppDirectoriesOverride::Root(directory.path().to_owned()),
        );
        context
            .config_mut()
            .plugins
            .0
            .insert("updater".into(), json!({"pubkey":"fixture","endpoints":[]}));
        let app = mock_builder()
            .plugin(tauri_plugin_updater::Builder::new().build())
            .manage(link)
            .manage(ipc::BridgeState::from_env_and_args())
            .manage(project_create::CloneJobs::default())
            .manage(updates::PendingUpdate::default())
            .invoke_handler(tauri::generate_handler![
                crate::daemon_ops::daemon_call,
                crate::daemon_ops::pick_account_folder,
                crate::daemon_ops::pick_tool_binary,
                task_focus,
                set_project_completed,
                daemon_service_info,
                daemon_attach,
                daemon_restart,
                ipc::focus_main_window,
                ipc::daemon_status,
                ipc::shell_info,
                ipc::validate_deep_link,
                ipc::quit_ui,
                ipc::set_close_behavior,
                ipc::open_external,
                ipc::open_externally,
                project_create::projects_root_get,
                project_create::projects_root_set,
                project_create::project_create,
                project_create::project_clone,
                project_create::project_new_preview,
                project_create::project_clone_preview,
                project_create::project_clone_cancel,
                providers::detect_provider,
                providers::detect_providers,
                system_tools::detect_system_tools,
                connectors::gh_cli_status,
                connectors::connector_connect_gh_cli,
                cli_install::cli_install,
                cli_install::cli_install_status,
                crate::account_env::inherited_account_folders,
                updates::download_update,
                updates::check_update,
                updates::take_update_request,
                updates::install_update,
                crate::window_buttons::label_window_buttons
            ])
            .build(context)
            .unwrap();
        assert_eq!(app.path().app_config_dir().unwrap(), directory.path());
        let window = WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        Self {
            app,
            window,
            directory,
        }
    }

    fn invoke(&self, cmd: &str, body: Value) -> Result<Value, Value> {
        get_ipc_response(
            &self.window,
            InvokeRequest {
                cmd: cmd.into(),
                callback: CallbackFn(0),
                error: CallbackFn(1),
                url: "tauri://localhost".parse().unwrap(),
                body: InvokeBody::Json(body),
                headers: Default::default(),
                invoke_key: tauri::test::INVOKE_KEY.into(),
            },
        )
        .map(|body| body.deserialize().unwrap())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn webview_event_commands_commit_the_ui_arguments_to_replay() {
    let daemon = daemon_client::tests::mock::spawn("wire").await;
    let (client, _notes) = DaemonClient::connect(
        &daemon_client::discover_endpoint(&daemon.root).unwrap(),
        "0.1.0",
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    let link = Arc::new(DaemonLink::default());
    link.inner.lock().await.client = Some(client.clone());
    let host = Host::new(link);
    for (cmd, args, kind, payload, tags) in [
        (
            "task_focus",
            json!({"taskId":"task-7","projectId":"proj.3"}),
            "ORC.FOCUS.REQUESTED",
            json!({"taskId":"task-7","projectId":"proj.3"}),
            json!([{"key":"project","value":"proj.3"},{"key":"task","value":"task-7"}]),
        ),
        (
            "set_project_completed",
            json!({"projectId":"proj.3","completed":true}),
            "PROJECT.COMPLETION.FLAGGED",
            json!({"projectId":"proj.3","project_id":"proj.3","completed":true}),
            json!([{"key":"project","value":"proj.3"}]),
        ),
        (
            "set_project_completed",
            json!({"projectId":"proj.3","completed":false}),
            "PROJECT.COMPLETION.FLAGGED",
            json!({"projectId":"proj.3","project_id":"proj.3","completed":false}),
            json!([{"key":"project","value":"proj.3"}]),
        ),
    ] {
        let receipt = host.invoke(cmd, args).unwrap();
        assert_eq!(receipt["state"], "committed");
        assert!(receipt["commandId"].is_string());
        let page = client.replay(0, 128).await.unwrap();
        let event = page.events.last().unwrap();
        assert_eq!(event["command_id"], receipt["commandId"]);
        assert_eq!(event["type"], kind);
        assert_eq!(event["payload"], payload);
        assert_eq!(event["tags"], tags);
    }
    let before = client.replay(0, 128).await.unwrap().events;
    for (cmd, args) in [
        ("task_focus", json!({"taskId":"","projectId":"proj"})),
        ("task_focus", json!({"taskId":"task","projectId":"bad id"})),
        (
            "set_project_completed",
            json!({"projectId":"","completed":false}),
        ),
    ] {
        assert_eq!(
            host.invoke(cmd, args).unwrap_err()["code"],
            "COMMAND.INVALID_ARGUMENT"
        );
    }
    assert_eq!(client.replay(0, 128).await.unwrap().events, before);
    client.shutdown().await.unwrap();
    std::fs::remove_dir_all(daemon.root).unwrap();
}

#[test]
fn saved_projects_root_drives_both_previews_and_reset() {
    let host = Host::new(Default::default());
    let default = host.invoke("projects_root_get", json!({})).unwrap();
    assert_eq!(default["isDefault"], true);
    let root = host
        .directory
        .path()
        .canonicalize()
        .unwrap()
        .join("projects");
    let saved = host
        .invoke("projects_root_set", json!({"path": root}))
        .unwrap();
    assert_eq!(saved, json!({"path":root,"isDefault":false}));
    assert_eq!(host.invoke("projects_root_get", json!({})).unwrap(), saved);
    for (cmd, args) in [
        ("project_new_preview", json!({"name":" Desk "})),
        (
            "project_clone_preview",
            json!({"url":"https://example.org/repositories/Desk.git"}),
        ),
    ] {
        assert_eq!(
            host.invoke(cmd, args).unwrap(),
            json!({"path":root.join("Desk")})
        );
    }
    assert!(!root.exists());
    let created = host
        .invoke("project_create", json!({"name":" Desk "}))
        .unwrap();
    assert_eq!(created, json!({"path":root.join("Desk")}));
    assert!(root.join("Desk").is_dir());
    assert_eq!(
        host.invoke("project_new_preview", json!({"name":"Desk"}))
            .unwrap_err()["code"],
        "PROJECT.EXISTS"
    );
    assert_eq!(
        host.invoke("projects_root_set", json!({"path":null}))
            .unwrap(),
        default
    );
    assert_eq!(
        host.invoke("projects_root_get", json!({})).unwrap(),
        default
    );
}

fn check_saved_close_behavior(mode: crate::lifecycle::CloseBehavior) {
    let host = Host::new(Default::default());
    let value = json!(mode);
    assert_eq!(
        host.invoke("set_close_behavior", json!({"behavior":mode}))
            .unwrap(),
        value
    );
    let reloaded = ipc::BridgeState::default();
    reloaded.load_preferences(host.app.handle());
    assert_eq!(reloaded.close_behavior(), mode);
}

#[test]
fn explicit_close_behaviors_survive_relaunch() {
    use crate::lifecycle::CloseBehavior::*;
    check_saved_close_behavior(Quit);
    check_saved_close_behavior(Background);
}

#[test]
#[ignore = "BUG: selecting Platform persists off and reloads as Quit"]
fn platform_close_behavior_survives_relaunch() {
    check_saved_close_behavior(crate::lifecycle::CloseBehavior::Platform);
}

#[test]
fn invalid_command_inputs_return_their_ui_errors_before_external_actions() {
    let host = Host::new(Default::default());
    for (cmd, args, code) in [
        (
            "open_external",
            json!({"url":"invalid"}),
            "EXTERNAL.MALFORMED",
        ),
        (
            "open_externally",
            json!({"target":{"kind":"url","url":"invalid"}}),
            "EXTERNAL.MALFORMED",
        ),
        (
            "validate_deep_link",
            json!({"url":"tamma://missing"}),
            "DEEPLINK.UNKNOWN_ROUTE",
        ),
        (
            "project_new_preview",
            json!({"name":""}),
            "PROJECT.NAME_EMPTY",
        ),
        (
            "project_clone",
            json!({"url":"","requestId":"clone-7"}),
            "PROJECT.URL_EMPTY",
        ),
        ("daemon_attach", json!({}), "DAEMON.NOT_CONNECTED"),
        (
            "project_clone_preview",
            json!({"url":""}),
            "PROJECT.URL_EMPTY",
        ),
        (
            "detect_provider",
            json!({"driver":"codex","binary":"../bin"}),
            "PROVIDER.INVALID_BINARY",
        ),
        (
            "detect_providers",
            json!({"drivers":["codex","other"]}),
            "PROVIDER.UNKNOWN_DRIVER",
        ),
        (
            "detect_system_tools",
            json!({"tools":["git","other"]}),
            "SYSTEM_TOOL.UNKNOWN",
        ),
        (
            "gh_cli_status",
            json!({"host":"bad host"}),
            "CONNECTOR.INVALID_HOST",
        ),
        (
            "connector_connect_gh_cli",
            json!({"confirmed":false,"accountId":"acct"}),
            "CONNECTOR.CONSENT_REQUIRED",
        ),
        (
            "cli_install",
            json!({"target":"local","confirmed":false}),
            "CLI.CONSENT_REQUIRED",
        ),
        (
            "label_window_buttons",
            json!({"labels":{"close":"Close","minimize":"Minimize","zoom":""}}),
            "SHELL.BAD_LABEL",
        ),
    ] {
        assert_eq!(host.invoke(cmd, args).unwrap_err()["code"], code, "{cmd}");
    }
}

#[test]
fn disconnected_status_and_cancel_quit_leave_the_bridge_idle() {
    let host = Host::new(Default::default());
    let status = host
        .invoke("daemon_status", json!({"reportOnly":true}))
        .unwrap();
    assert_eq!(status["connected"], false);
    assert_eq!(status["phase"], "disconnected");
    assert_eq!(status["lifecycle"], "starting");
    assert_eq!(
        host.invoke("daemon_service_info", json!({})).unwrap()["connected"],
        false
    );
    assert_eq!(
        host.invoke("quit_ui", json!({"choice":"cancel"})).unwrap(),
        Value::Null
    );
    let shell = host.invoke("shell_info", json!({})).unwrap();
    assert_eq!(shell["eventChannel"], "tammad:events");
    assert_eq!(shell["lifecycle"], "starting");
}

#[test]
fn menu_actions_reach_the_listener_and_update_requests_are_consumed_once() {
    use ipc::MenuAction as A;
    use tauri::Listener;
    let host = Host::new(Default::default());
    let (send, recv) = std::sync::mpsc::channel();
    host.app.listen(ipc::EVENT_CHANNEL, move |event| {
        send.send(serde_json::from_str::<Value>(event.payload()).unwrap())
            .unwrap();
    });
    for action in A::ALL {
        let id = match action {
            A::Open => "open",
            A::NewWorkflow => "new_workflow",
            A::AddProject => "add_project",
            A::Settings => "settings",
            A::CheckUpdates => "check_updates",
            // Quit may exit the test process. Its prompt is exercised against a busy service.
            A::QuitUi => continue,
        };
        crate::shell::on_menu(host.app.handle(), id);
        if action == A::Open {
            assert!(recv.try_recv().is_err());
        } else {
            assert_eq!(
                recv.try_recv().unwrap(),
                json!({"kind":"shell.menu","action":id})
            );
        }
        assert_eq!(
            host.invoke("take_update_request", json!({})).unwrap(),
            action == A::CheckUpdates
        );
        assert_eq!(
            host.invoke("take_update_request", json!({})).unwrap(),
            false
        );
    }
    crate::shell::on_menu(host.app.handle(), "unknown");
    assert!(recv.try_recv().is_err());
}

#[test]
fn reopening_a_background_window_updates_shell_info_and_broadcasts_once() {
    use crate::lifecycle::LifecycleEvent::*;
    use tauri::Listener;
    let host = Host::new(Default::default());
    let state = host.app.state::<ipc::BridgeState>();
    for event in [BeginConnect, DaemonAttached, WindowCloseRequested] {
        state.apply(host.app.handle(), event).unwrap();
    }
    let (send, recv) = std::sync::mpsc::channel();
    host.app.listen(ipc::EVENT_CHANNEL, move |e| {
        send.send(serde_json::from_str::<Value>(e.payload()).unwrap())
            .unwrap();
    });
    host.invoke("focus_main_window", json!({})).unwrap();
    assert_eq!(
        recv.try_recv().unwrap(),
        json!({"kind":"shell.lifecycle","state":"ready"})
    );
    assert_eq!(
        host.invoke("shell_info", json!({})).unwrap()["lifecycle"],
        "ready"
    );
    crate::shell::on_second_instance(host.app.handle(), vec![], String::new());
    assert!(recv.try_recv().is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quit_menu_prompts_with_daemon_activity_and_dismissal_releases_the_link() {
    use std::sync::atomic::Ordering;
    use tauri::Listener;
    let daemon = daemon_client::tests::mock::spawn("prompt").await;
    daemon.activity.store(4, Ordering::SeqCst);
    let (_, client, _) = DaemonLink::try_dial_once(&daemon.root, CONNECT_TIMEOUT, None)
        .await
        .unwrap();
    let link = Arc::new(DaemonLink::default());
    {
        let mut state = link.inner.lock().await;
        state.owned_instance = Some("current".into());
        state.client = Some(client.clone());
    }
    let host = Host::new(link.clone());
    let (send, recv) = std::sync::mpsc::channel();
    host.app.listen(ipc::EVENT_CHANNEL, move |e| {
        send.send(serde_json::from_str::<Value>(e.payload()).unwrap())
            .unwrap();
    });
    for choice in ["background", "cancel"] {
        crate::shell::on_menu(host.app.handle(), "quit_ui");
        assert_eq!(
            recv.recv_timeout(Duration::from_secs(5)).unwrap(),
            json!({"kind":"shell.quit_prompt","count":4})
        );
        assert!(link.quit_prompt_open());
        host.invoke("quit_ui", json!({"choice":choice})).unwrap();
        assert!(!link.quit_blocked());
        assert!(!daemon.shutdown_seen.load(Ordering::SeqCst));
    }
    client.shutdown().await.unwrap();
    std::fs::remove_dir_all(daemon.root).unwrap();
}

#[test]
fn every_daemon_call_forwards_the_ui_operation_to_the_transport() {
    use crate::daemon_ops::daemon_op_cases::{compare, run_in_fixture, CASES};
    if run_in_fixture("daemon_link::host_command_tests::every_daemon_call_forwards_the_ui_operation_to_the_transport") {
        return;
    }
    let (host, rx) = host_with_recording_transport();
    for &(op, method, fields, expected) in CASES {
        let mut args: Value = serde_json::from_str(fields).unwrap();
        let mut expected: Value = expected
            .map(|s| serde_json::from_str(s).unwrap())
            .unwrap_or_else(|| args.clone());
        if op == "project_add" {
            let folder = host.directory.path().to_owned();
            let token = host
                .app
                .state::<ipc::BridgeState>()
                .remember_drop(std::slice::from_ref(&folder));
            args["drop_token"] = json!(token[0]);
            expected["path"] = json!(folder);
        }
        args["op"] = json!(op);
        assert_eq!(
            host.invoke("daemon_call", json!({"op":args})).unwrap(),
            json!({"received":true}),
            "{op}"
        );
        let request = rx.try_recv().unwrap();
        compare(
            method,
            expected,
            request["method"].as_str().unwrap(),
            request["params"].clone(),
        )
        .unwrap_or_else(|e| panic!("{op}: {e}"));
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn failed_update_check_leaves_nothing_to_download_or_install() {
    let host = Host::new(Default::default());
    assert_eq!(host.invoke("check_update", json!({})), Err(Value::Null));
    assert_eq!(
        host.invoke("download_update", json!({"progress":"__CHANNEL__:42"})),
        Err(Value::Null)
    );
    for confirmed in [false, true] {
        assert_eq!(
            host.invoke("install_update", json!({"confirmed":confirmed})),
            Err(Value::Null)
        );
    }
}

#[test]
fn account_folder_settings_show_the_inherited_tool_folder() {
    if crate::daemon_ops::daemon_op_cases::run_in_fixture(
        "daemon_link::host_command_tests::account_folder_settings_show_the_inherited_tool_folder",
    ) {
        return;
    }
    let host = Host::new(Default::default());
    assert_eq!(
        host.invoke("shell_info", json!({})).unwrap()["experimental"],
        json!(["beta", "case"])
    );
    assert_eq!(
        host.invoke("inherited_account_folders", json!({})).unwrap(),
        json!([{"variable":"CLAUDE_CONFIG_DIR","folder":"/example/account","default_folder":"~/.claude"}])
    );
    assert!(crate::account_env::launch_env()
        .iter()
        .all(|(key, _)| key != "CLAUDE_CONFIG_DIR"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_command_preserves_a_cli_owned_service_for_both_confirmation_choices() {
    let daemon = daemon_client::tests::mock::spawn("restart-cmd").await;
    let (_, client, _) = DaemonLink::try_dial_once(&daemon.root, CONNECT_TIMEOUT, None)
        .await
        .unwrap();
    let link = Arc::new(DaemonLink::default());
    link.inner.lock().await.client = Some(client.clone());
    let host = Host::new(link);
    for confirmed in [false, true] {
        assert_eq!(
            host.invoke("daemon_restart", json!({"confirmed":confirmed}))
                .unwrap_err()["code"],
            "DAEMON.NOT_OWNED"
        );
        assert!(!daemon
            .shutdown_seen
            .load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(
            host.invoke("daemon_service_info", json!({})).unwrap()["version"],
            "0.1.0-mock"
        );
    }
    client.shutdown().await.unwrap();
    std::fs::remove_dir_all(daemon.root).unwrap();
}

#[test]
fn native_deep_links_deliver_the_same_route_or_error_as_the_webview_validator() {
    use tauri::Listener;
    let host = Host::new(Default::default());
    let (send, recv) = std::sync::mpsc::channel();
    host.app.listen(ipc::EVENT_CHANNEL, move |e| {
        send.send(serde_json::from_str::<Value>(e.payload()).unwrap())
            .unwrap();
    });
    for raw in [
        "tamma://inbox",
        "tamma://new?prompt=hello",
        "tamma://missing",
    ] {
        ipc::route_deep_link(host.app.handle(), raw);
        let emitted = recv.try_recv().unwrap();
        match host.invoke("validate_deep_link", json!({"url":raw})) {
            Ok(reply) => assert_eq!(emitted, reply),
            Err(error) => assert_eq!(
                emitted,
                json!({"kind":"shell.deep_link_rejected","code":error["code"],"message":error["message"]})
            ),
        }
    }
}

#[test]
fn native_drop_event_delivers_tokens_that_resolve_to_exactly_the_dropped_folders() {
    use tauri::Listener;
    let host = Host::new(Default::default());
    let (send, recv) = std::sync::mpsc::channel();
    host.app.listen(ipc::EVENT_CHANNEL, move |e| {
        send.send(serde_json::from_str::<Value>(e.payload()).unwrap())
            .unwrap();
    });
    let dir = host.directory.path().join("dropped");
    std::fs::create_dir(&dir).unwrap();
    let event = tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop {
        paths: vec![dir.clone(), dir.join("missing")],
        position: tauri::PhysicalPosition::default(),
    });
    crate::shell::on_window_event(&host.window.as_ref().window(), &event);
    let emitted = recv.try_recv().unwrap();
    assert_eq!(emitted["kind"], "shell.project_drop");
    let tokens = emitted["tokens"].as_array().unwrap();
    assert_eq!(tokens.len(), 1);
    let token = tokens[0].as_str().unwrap();
    let bridge = host.app.state::<ipc::BridgeState>();
    assert_eq!(bridge.take_dropped_folder(token), Some(dir));
    assert_eq!(bridge.take_dropped_folder(token), None);
}

fn host_with_recording_transport() -> (Host, std::sync::mpsc::Receiver<Value>) {
    let link = Arc::new(DaemonLink::default());
    let (tx, rx) = std::sync::mpsc::channel();
    tauri::async_runtime::block_on(async {
        let (client, mut server) = tokio::io::duplex(8192);
        link.inner.lock().await.client = Some(DaemonClient::over(client).0);
        tokio::spawn(async move {
            while let Some(frame) = daemon_client::read_frame(&mut server).await.unwrap() {
                let req: Value = serde_json::from_slice(&frame).unwrap();
                let reply = json!({"jsonrpc":"2.0","id":req["id"],"result":{"received":true}});
                tx.send(req).unwrap();
                server
                    .write_all(
                        &daemon_client::encode_frame(&serde_json::to_vec(&reply).unwrap()).unwrap(),
                    )
                    .await
                    .unwrap();
            }
        });
    });
    (Host::new(link), rx)
}

#[test]
fn settings_read_the_cli_and_bind_the_selected_gh_account_to_the_daemon() {
    use std::os::unix::fs::PermissionsExt;
    if crate::daemon_ops::daemon_op_cases::run_in_fixture("daemon_link::host_command_tests::settings_read_the_cli_and_bind_the_selected_gh_account_to_the_daemon") {
        return;
    }
    let bin = std::path::PathBuf::from(std::env::var_os("PATH").unwrap());
    let gh = bin.join("gh");
    std::fs::write(&gh, r#"#!/bin/sh
case "$*" in
  "auth status --hostname code.example") echo "Logged in to code.example account fixture (keyring)" ;;
  "auth token --hostname code.example") echo fixture-value ;;
  *) exit 1 ;;
esac
"#).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();
    let cli = bin.join("tamma");
    std::fs::write(&cli, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut env: Vec<_> = std::env::vars().collect();
    tamma_core::tool_path::apply_to_vars(&mut env);
    assert_eq!(
        connectors::resolve_gh_binary_in_env(&env, false)
            .unwrap()
            .canonicalize()
            .unwrap(),
        gh.canonicalize().unwrap()
    );
    let (host, rx) = host_with_recording_transport();
    let status = host.invoke("cli_install_status", json!({})).unwrap();
    assert_eq!(status["onPath"], true);
    assert_eq!(status["installedPath"], json!(cli));
    let status = host
        .invoke("gh_cli_status", json!({"host":"https://CODE.example/"}))
        .unwrap();
    assert_eq!(status["host"], "code.example");
    assert_eq!(status["login"], "fixture");
    assert_eq!(
        host.invoke(
            "connector_connect_gh_cli",
            json!({"host":"https://CODE.example/","confirmed":true,"accountId":"team"})
        )
        .unwrap(),
        json!({"received":true})
    );
    let req = rx.try_recv().unwrap();
    assert_eq!(req["method"], "connector.account.bind");
    assert_eq!(
        req["params"],
        json!({"account_id":"team","kind":"github","host":"code.example","credential":{"kind":"oauth","secret":"fixture-value"},"scopes":["repo","project"]})
    );
}

#[test]
#[ignore = "BUG: a non-executable tamma file on PATH is reported as an installed CLI"]
fn cli_status_requires_an_executable_on_path() {
    if crate::daemon_ops::daemon_op_cases::run_in_fixture(
        "daemon_link::host_command_tests::cli_status_requires_an_executable_on_path",
    ) {
        return;
    }
    let path = std::path::PathBuf::from(std::env::var_os("PATH").unwrap()).join("tamma");
    std::fs::write(path, b"readme").unwrap();
    let host = Host::new(Default::default());
    assert_eq!(
        host.invoke("cli_install_status", json!({})).unwrap()["onPath"],
        false
    );
}

#[test]
fn a_failed_preference_write_preserves_the_previous_behavior() {
    let host = Host::new(Default::default());
    host.invoke("set_close_behavior", json!({"behavior":"background"}))
        .unwrap();
    let file = host.directory.path().join("background-on-close");
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    assert_eq!(
        host.invoke("set_close_behavior", json!({"behavior":"quit"}))
            .unwrap_err()["code"],
        "SETTINGS.WRITE"
    );
    assert_eq!(
        host.invoke("shell_info", json!({})).unwrap()["closeBehavior"],
        "background"
    );
}

#[test]
fn shell_info_resolves_platform_default_after_tray_availability_changes() {
    let host = Host::new(Default::default());
    let state = host.app.state::<ipc::BridgeState>();
    for tray in [false, true, false] {
        state.set_tray_available(tray);
        let behavior = if cfg!(target_os = "macos") || tray {
            "background"
        } else {
            "quit"
        };
        assert_eq!(
            host.invoke("shell_info", json!({})).unwrap()["closeBehavior"],
            behavior
        );
    }
}

#[test]
fn project_root_picker_saves_its_selection_and_cancel_preserves_it() {
    let host = Host::new(Default::default());
    let selected = host
        .directory
        .path()
        .canonicalize()
        .unwrap()
        .join("Projects");
    std::fs::create_dir(&selected).unwrap();
    let result = project_create::save_picked_root(
        host.app.handle(),
        Some(tauri_plugin_dialog::FilePath::Path(selected.clone())),
    )
    .unwrap()
    .unwrap();
    assert_eq!(result.path, selected);
    assert!(project_create::save_picked_root(host.app.handle(), None)
        .unwrap()
        .is_none());
    let bad = selected.join(".hidden");
    assert!(project_create::save_picked_root(
        host.app.handle(),
        Some(tauri_plugin_dialog::FilePath::Path(bad))
    )
    .is_err());
    assert_eq!(
        host.invoke("projects_root_get", json!({})).unwrap(),
        json!({"path":selected,"isDefault":false})
    );
}

#[cfg(target_os = "macos")]
#[test]
fn account_and_program_pickers_return_null_when_no_appkit_main_thread_is_available() {
    // Rust's harness runs this test off the AppKit thread. The mock runtime runs its
    // callbacks inline, reaching the native pickers' unavailable-panel path.
    assert!(objc2::MainThreadMarker::new().is_none());
    let host = Host::new(Default::default());
    for cmd in ["pick_account_folder", "pick_tool_binary"] {
        assert_eq!(host.invoke(cmd, json!({})), Ok(Value::Null));
    }
}

#[test]
fn second_launch_reaches_the_existing_instance_with_its_arguments_and_working_directory() {
    if crate::daemon_ops::daemon_op_cases::run_in_fixture("daemon_link::host_command_tests::second_launch_reaches_the_existing_instance_with_its_arguments_and_working_directory") {
        return;
    }
    let runtime = tauri::async_runtime::handle();
    let _entered = runtime.inner().enter();
    forward_second_launch();
}

#[test]
#[ignore = "BUG: a second launch on the synchronous startup thread panics before forwarding"]
fn second_launch_from_synchronous_startup_forwards_without_an_entered_reactor() {
    if crate::daemon_ops::daemon_op_cases::run_in_fixture("daemon_link::host_command_tests::second_launch_from_synchronous_startup_forwards_without_an_entered_reactor") {
        return;
    }
    forward_second_launch();
}

fn forward_second_launch() {
    use crate::single_instance::{self, Claim, InstanceKey, Payload};
    let key = InstanceKey::current().unwrap();
    let primary = single_instance::claim_or_exit().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let _app = mock_builder()
        .plugin(single_instance::plugin(
            Some(primary),
            move |_app, args, cwd| {
                tx.send((args, cwd)).unwrap();
            },
        ))
        .build(mock_context(noop_assets()))
        .unwrap();
    let payload = Payload {
        args: vec!["desktop".into(), "tamma://inbox".into()],
        cwd: "/work tree".into(),
    };
    assert!(matches!(
        single_instance::claim(&key, &payload, tauri::async_runtime::handle().inner()).unwrap(),
        Claim::Forwarded
    ));
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        (payload.args, payload.cwd)
    );
}

#[test]
fn clone_command_uses_the_preview_destination_and_emits_progress_for_its_request() {
    use std::os::unix::fs::PermissionsExt;
    use tauri::Listener;
    if crate::daemon_ops::daemon_op_cases::run_in_fixture("daemon_link::host_command_tests::clone_command_uses_the_preview_destination_and_emits_progress_for_its_request") {
        return;
    }
    let bin = PathBuf::from(std::env::var_os("PATH").unwrap());
    let git = bin.join("git");
    std::fs::write(
        &git,
        r#"#!/bin/sh
while [ "$#" -gt 0 ] && [ "$1" != "clone" ]; do shift; done
[ "$#" -gt 0 ] || exit 1
while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do shift; done
[ "$#" = 3 ] || exit 2
printf '%s' "$2" > "$3/url-received"
echo 'Receiving objects: 42%' >&2
"#,
    )
    .unwrap();
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o700)).unwrap();
    let host = Host::new(Default::default());
    let root = host
        .directory
        .path()
        .canonicalize()
        .unwrap()
        .join("Projects");
    providers::init_tool_lookup();
    assert_eq!(
        project_create::resolve_git(
            &std::env::vars().collect::<Vec<_>>(),
            std::slice::from_ref(&root)
        )
        .unwrap()
        .canonicalize()
        .unwrap(),
        git.canonicalize().unwrap()
    );
    host.invoke("projects_root_set", json!({"path":root}))
        .unwrap();
    let (send, recv) = std::sync::mpsc::channel();
    host.app.listen(ipc::EVENT_CHANNEL, move |e| {
        send.send(serde_json::from_str::<Value>(e.payload()).unwrap())
            .unwrap();
    });
    let url = "https://example.invalid/work/Desk.git";
    let preview = host
        .invoke("project_clone_preview", json!({"url":url}))
        .unwrap();
    assert_eq!(
        host.invoke("project_clone", json!({"requestId":"clone-35","url":url}))
            .unwrap(),
        preview
    );
    assert_eq!(
        std::fs::read_to_string(root.join("Desk/url-received")).unwrap(),
        url
    );
    let events = recv.try_iter().collect::<Vec<_>>();
    assert_eq!(
        events,
        vec![
            json!({"kind":"shell.clone_progress","requestId":"clone-35","phase":"connecting","percent":null}),
            json!({"kind":"shell.clone_progress","requestId":"clone-35","phase":"receiving","percent":42})
        ]
    );
    assert_eq!(
        host.invoke("project_clone_cancel", json!({"requestId":"clone-35"}))
            .unwrap(),
        false
    );
}

#[test]
#[ignore = "BUG: choosing Background on the quit prompt hides the window but shell_info still says ready"]
fn background_quit_choice_reports_the_same_lifecycle_as_closing_to_tray() {
    use crate::lifecycle::LifecycleEvent::*;
    let host = Host::new(Default::default());
    let state = host.app.state::<ipc::BridgeState>();
    for event in [BeginConnect, DaemonAttached] {
        state.apply(host.app.handle(), event).unwrap();
    }
    host.invoke("quit_ui", json!({"choice":"background"}))
        .unwrap();
    assert_eq!(
        host.invoke("shell_info", json!({})).unwrap()["lifecycle"],
        "background"
    );
}
