fn main() {
    // Declaring the app's commands in the manifest makes every command
    // deny-by-default: the webview can only call what a capability grants.
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&[
            "take_update_request",
            "check_update",
            "download_update",
            "install_update",
            "shell_info",
            "daemon_status",
            "validate_deep_link",
            "quit_ui",
            "stop_daemon",
            "open_externally",
            "set_close_behavior",
            "daemon_attach",
            "orc_send",
            "subthread_steer",
            "set_autonomy",
            "set_project_completed",
            "lawh_vote",
            "lawh_lock",
            "config_apply",
            "config_ask_orc",
            "task_focus",
            "daemon_call",
        ]),
    ))
    .expect("failed to run tauri-build");
}
