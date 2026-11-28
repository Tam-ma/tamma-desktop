//! TammaDesktop native host (Story D5-1).
//!
//! A narrow broker, not a second backend: typed commands and a single
//! multiplexed event stream to the Svelte 5 UI; workflow logic lives in `tammad`.

pub mod deep_link;
pub mod external;
pub mod ipc;
pub mod lifecycle;
pub mod shell;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // Must be registered first so second launches are forwarded before
        // any other plugin initialises (D5-1 AC2/AC8).
        .plugin(tauri_plugin_single_instance::init(
            shell::on_second_instance,
        ))
        .plugin(tauri_plugin_deep_link::init())
        .plugin(shell::navigation_guard())
        .manage(ipc::BridgeState::default())
        .invoke_handler(tauri::generate_handler![
            ipc::shell_info,
            ipc::daemon_status,
            ipc::validate_deep_link,
            ipc::quit_ui,
            ipc::stop_daemon,
            ipc::open_externally,
            ipc::set_close_behavior,
        ])
        .setup(|app| shell::setup(app))
        .on_window_event(shell::on_window_event)
        .build(tauri::generate_context!())
        .expect("failed to build the TammaDesktop shell")
        .run(shell::on_run_event);
}
