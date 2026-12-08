//! TammaDesktop native host (Story D5-1).
//!
//! A narrow broker, not a second backend: typed commands and a single
//! multiplexed event stream to the Svelte 5 UI; workflow logic lives in `tammad`.
//! [`daemon_client`] speaks tammad's framed JSON-RPC; [`daemon_link`] attaches
//! on startup and forwards the event stream.
#![cfg_attr(test, allow(clippy::disallowed_types))]

pub mod account_env;
pub mod cli_install;
pub mod connectors;
pub mod daemon_client;
pub mod daemon_link;
pub mod daemon_ops;
pub mod daemon_service;
pub mod deep_link;
pub mod external;
pub mod ipc;
pub mod lifecycle;
pub mod native_consent;
mod notifications;
pub mod project_create;
pub mod providers;
pub mod shell;
pub mod single_instance;
pub mod system_tools;
pub mod taskbar_identity;
pub mod text_substitution;
mod updates;
pub mod window_buttons;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let (instance, context) = startup_context();
    build_desktop(
        tauri::Builder::default().setup(shell::setup),
        context,
        instance,
        Default::default(),
    )
    .expect("failed to build the TammaDesktop shell")
    .run(shell::on_run_event);
}

fn startup_context() -> (Option<single_instance::Primary>, tauri::Context<tauri::Wry>) {
    // One app per Tamma home: a later launch on the same home hands its arguments
    // (and deep link) to the running app and exits here, before anything starts
    // (D5-1 AC2/AC8). Another home, such as a benchmark copy's, runs on its own.
    let instance = single_instance::claim_or_exit();
    // Before anything looks up a tool (git, gh, a provider's program).
    providers::init_tool_lookup();
    // Before the first web view: WebKit reads its text substitution settings once.
    text_substitution::disable();
    let context = tauri::generate_context!();
    // Before any window exists: Windows reads the app ID when a window is first shown.
    taskbar_identity::set_app_user_model_id(&context.config().identifier);
    (instance, context)
}

fn build_desktop<R: tauri::Runtime>(
    builder: tauri::Builder<R>,
    context: tauri::Context<R>,
    instance: Option<single_instance::Primary>,
    link: std::sync::Arc<daemon_link::DaemonLink>,
) -> tauri::Result<tauri::App<R>> {
    builder
        .plugin(tauri_plugin_deep_link::init())
        .plugin(single_instance::plugin(instance, shell::on_second_instance))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_process::init())
        .manage(updates::PendingUpdate::default())
        .plugin(shell::navigation_guard())
        .manage(ipc::BridgeState::from_env_and_args())
        .manage(link)
        .manage(project_create::CloneJobs::default())
        .invoke_handler(tauri::generate_handler![
            updates::take_update_request,
            updates::check_update,
            updates::download_update,
            updates::install_update,
            ipc::shell_info,
            ipc::daemon_status,
            ipc::validate_deep_link,
            ipc::quit_ui,
            ipc::open_external,
            ipc::open_externally,
            ipc::focus_main_window,
            ipc::set_close_behavior,
            daemon_link::daemon_attach,
            daemon_link::daemon_restart,
            daemon_link::daemon_service_info,
            daemon_link::set_project_completed,
            daemon_link::task_focus,
            daemon_ops::daemon_call,
            daemon_ops::pick_account_folder,
            daemon_ops::pick_tool_binary,
            account_env::inherited_account_folders,
            project_create::projects_root_get,
            project_create::projects_root_set,
            project_create::projects_root_pick,
            project_create::project_new_preview,
            project_create::project_clone_preview,
            project_create::project_create,
            project_create::project_clone,
            project_create::project_clone_cancel,
            connectors::gh_cli_status,
            connectors::connector_connect_gh_cli,
            cli_install::cli_install_status,
            cli_install::cli_install,
            providers::detect_provider,
            providers::detect_providers,
            system_tools::detect_system_tools,
            window_buttons::label_window_buttons,
        ])
        .on_window_event(shell::on_window_event)
        .build(context)
}
