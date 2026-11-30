//! TammaDesktop native host (Story D5-1).
//!
//! A narrow broker, not a second backend: typed commands and a single
//! multiplexed event stream to the Svelte 5 UI; workflow logic lives in `tammad`.
//! [`daemon_client`] speaks tammad's framed JSON-RPC; [`daemon_link`] attaches
//! on startup and forwards the event stream.

pub mod daemon_client;
pub mod daemon_link;
pub mod daemon_ops;
pub mod deep_link;
pub mod external;
pub mod ipc;
pub mod lifecycle;
pub mod native_consent;
pub mod providers;
pub mod shell;
mod updates;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // Must be registered first so second launches are forwarded before
        // any other plugin initialises (D5-1 AC2/AC8).
        .plugin(tauri_plugin_single_instance::init(
            shell::on_second_instance,
        ))
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .manage(updates::PendingUpdate::default())
        .plugin(shell::navigation_guard())
        .manage(ipc::BridgeState::default())
        .manage(std::sync::Arc::new(daemon_link::DaemonLink::default()))
        .invoke_handler(tauri::generate_handler![
            updates::take_update_request,
            updates::check_update,
            updates::download_update,
            updates::install_update,
            ipc::shell_info,
            ipc::daemon_status,
            ipc::validate_deep_link,
            ipc::quit_ui,
            ipc::stop_daemon,
            ipc::open_externally,
            ipc::set_close_behavior,
            daemon_link::daemon_attach,
            daemon_link::orc_send,
            daemon_link::subthread_steer,
            daemon_link::set_autonomy,
            daemon_link::set_project_completed,
            daemon_link::lawh_vote,
            daemon_link::lawh_lock,
            daemon_link::config_apply,
            daemon_link::config_ask_orc,
            daemon_link::task_focus,
            daemon_ops::daemon_call,
            providers::detect_provider,
            providers::detect_providers,
        ])
        .setup(|app| shell::setup(app))
        .on_window_event(shell::on_window_event)
        .build(tauri::generate_context!())
        .expect("failed to build the TammaDesktop shell")
        .run(shell::on_run_event);
}
