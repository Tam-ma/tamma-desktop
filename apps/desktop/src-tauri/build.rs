#![cfg_attr(test, allow(clippy::disallowed_types))]
fn main() {
    if let Ok(target) = std::env::var("TARGET") {
        println!("cargo:rustc-env=TAMMA_TARGET_TRIPLE={target}");
    }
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
            "open_external",
            "open_externally",
            "focus_main_window",
            "set_close_behavior",
            "daemon_attach",
            "daemon_restart",
            "daemon_service_info",
            "set_project_completed",
            "task_focus",
            "daemon_call",
            "pick_account_folder",
            "pick_tool_binary",
            "inherited_account_folders",
            "projects_root_get",
            "projects_root_set",
            "projects_root_pick",
            "project_new_preview",
            "project_clone_preview",
            "project_create",
            "project_clone",
            "project_clone_cancel",
            "gh_cli_status",
            "connector_connect_gh_cli",
            "cli_install_status",
            "cli_install",
            "detect_provider",
            "detect_providers",
            "detect_system_tools",
            "label_window_buttons",
        ]),
    ))
    .expect("failed to run tauri-build");
}
