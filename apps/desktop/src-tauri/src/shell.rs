//! Native shell wiring: menu, tray, deep links, detach-on-close and the
//! navigation guard that keeps remote content out of the privileged webview.

use crate::ipc::{self, BridgeState, MenuAction, ShellEvent};
use crate::lifecycle::LifecycleEvent;
#[cfg(target_os = "macos")]
use tauri::menu::Submenu;
use tauri::menu::{IsMenuItem, Menu, MenuItem, MenuItemKind, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{App, AppHandle, Manager, RunEvent, Runtime, Window, WindowEvent};
use url::Url;

/// Only bundled app assets (and the Vite dev server in debug builds) may be
/// loaded into the privileged main webview.
pub fn is_allowed_navigation(url: &Url, dev: bool) -> bool {
    match (url.scheme(), url.host_str()) {
        ("tauri", Some("localhost")) => true,
        ("http" | "https", Some("tauri.localhost")) => true,
        ("http", Some("localhost")) if dev => url.port() == Some(1420),
        _ => false,
    }
}

pub fn navigation_guard<R: Runtime>() -> tauri::plugin::TauriPlugin<R> {
    tauri::plugin::Builder::new("tamma-nav-guard")
        .on_navigation(|_webview, url| is_allowed_navigation(url, cfg!(debug_assertions)))
        .build()
}

/// Actions exposed by the tray icon.
fn tamma_items<R: Runtime, M: Manager<R>>(manager: &M) -> tauri::Result<Vec<MenuItemKind<R>>> {
    let item = |a: MenuAction| -> tauri::Result<MenuItemKind<R>> {
        Ok(MenuItemKind::MenuItem(MenuItem::with_id(
            manager,
            a.id(),
            a.label(),
            true,
            None::<&str>,
        )?))
    };
    let sep = || -> tauri::Result<MenuItemKind<R>> {
        Ok(MenuItemKind::Predefined(PredefinedMenuItem::separator(
            manager,
        )?))
    };
    tray_items_with(item, sep)
}

fn tray_items_with<T, E>(
    item: impl Fn(MenuAction) -> Result<T, E>,
    sep: impl Fn() -> Result<T, E>,
) -> Result<Vec<T>, E> {
    use MenuAction as A;
    Ok(vec![
        item(A::Open)?,
        item(A::NewWorkflow)?,
        item(A::Settings)?,
        item(A::CheckUpdates)?,
        sep()?,
        item(A::QuitUi)?,
    ])
}

fn as_refs<R: Runtime>(items: &[MenuItemKind<R>]) -> Vec<&dyn IsMenuItem<R>> {
    items.iter().map(|i| i as &dyn IsMenuItem<R>).collect()
}

pub(crate) fn on_menu_event<R: Runtime>(app: &AppHandle<R>, event: tauri::menu::MenuEvent) {
    on_menu(app, event.id().as_ref());
}

pub(crate) fn on_menu<R: Runtime>(app: &AppHandle<R>, id: &str) {
    let Some(action) = MenuAction::from_id(id) else {
        return;
    };
    match action {
        MenuAction::QuitUi => {
            tauri::async_runtime::spawn(ipc::request_quit(app.clone(), None));
        }
        MenuAction::Open => ipc::show_main_window(app),
        other => {
            if other == MenuAction::CheckUpdates {
                app.state::<BridgeState>()
                    .check_requested
                    .store(true, std::sync::atomic::Ordering::Release);
            }
            ipc::show_main_window(app);
            ipc::emit(app, &ShellEvent::Menu { action: other });
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn configure_window_menu<R: Runtime>(app: &App<R>) -> tauri::Result<()> {
    app.remove_menu()?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn configure_window_menu<R: Runtime>(app: &App<R>) -> tauri::Result<()> {
    // The webview shortcut registry handles key events, including saved rebindings.
    // Cocoa accelerators here would intercept those chords before the registry.
    let application = Submenu::with_items(
        app,
        "Tamma",
        true,
        &[
            &MenuItem::with_id(
                app,
                MenuAction::CheckUpdates.id(),
                "Check for Updates…",
                true,
                None::<&str>,
            )?,
            &PredefinedMenuItem::hide(app, None)?,
            &MenuItem::with_id(app, "open", "Open Tamma", true, None::<&str>)?,
            &MenuItem::with_id(app, "new_workflow", "New workflow", true, None::<&str>)?,
            &MenuItem::with_id(app, "settings", "Settings", true, None::<&str>)?,
            &MenuItem::with_id(app, "quit_ui", "Quit Tamma", true, None::<&str>)?,
        ],
    )?;
    let file = Submenu::with_items(
        app,
        "File",
        true,
        &[&MenuItem::with_id(
            app,
            MenuAction::AddProject.id(),
            MenuAction::AddProject.label(),
            true,
            None::<&str>,
        )?],
    )?;
    let edit = Submenu::with_items(
        app,
        "Edit",
        true,
        &[
            &PredefinedMenuItem::undo(app, None)?,
            &PredefinedMenuItem::redo(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::cut(app, None)?,
            &PredefinedMenuItem::copy(app, None)?,
            &PredefinedMenuItem::paste(app, None)?,
            &PredefinedMenuItem::select_all(app, None)?,
        ],
    )?;
    app.set_menu(Menu::with_items(app, &[&application, &file, &edit])?)?;
    Ok(())
}

/// macOS keeps the app icon it has always used; elsewhere a small dedicated
/// image so the tray never depends on which bundle icon became the default.
fn tray_icon<R: Runtime>(app: &App<R>) -> Option<tauri::image::Image<'_>> {
    if cfg!(target_os = "macos") {
        app.default_window_icon().cloned()
    } else {
        Some(tauri::include_image!("icons/32x32.png"))
    }
}

/// Outside macOS, a left click or double click on the tray icon opens Tamma.
fn opens_window_on_tray_event(mac: bool, event: &TrayIconEvent) -> bool {
    !mac && matches!(
        event,
        TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } | TrayIconEvent::DoubleClick {
            button: MouseButton::Left,
            ..
        }
    )
}

fn install_native_menus<R: Runtime>(app: &App<R>) -> tauri::Result<()> {
    // Tray status is generic: never prompt/code content (D5-1 AC4).
    let tray_items = tamma_items(app)?;
    let menu = Menu::with_items(app, &as_refs(&tray_items))?;
    // macOS opens the menu on left click; Windows and Linux follow their own
    // convention: left click opens Tamma, right click shows the menu.
    let mut tray = TrayIconBuilder::with_id("tamma-tray")
        .tooltip("Tamma")
        .menu(&menu)
        .show_menu_on_left_click(cfg!(target_os = "macos"))
        .on_tray_icon_event(|tray, event| {
            if opens_window_on_tray_event(cfg!(target_os = "macos"), &event) {
                ipc::show_main_window(tray.app_handle());
            }
        });
    if let Some(icon) = tray_icon(app) {
        tray = tray.icon(icon);
    }
    // The in-app actions remain available on desktops without a tray, and
    // closing the window then quits instead of hiding Tamma out of reach.
    match tray.build(app) {
        Ok(_) => app.state::<BridgeState>().set_tray_available(true),
        Err(e) => eprintln!("tray unavailable on this desktop: {e}"),
    }
    configure_window_menu(app)
}

pub fn setup<R: Runtime>(app: &mut App<R>) -> Result<(), Box<dyn std::error::Error>> {
    setup_with_menus(app, install_native_menus)
}

pub(crate) fn setup_with_menus<R: Runtime>(
    app: &mut App<R>,
    install_menus: impl FnOnce(&App<R>) -> tauri::Result<()>,
) -> Result<(), Box<dyn std::error::Error>> {
    let handle = app.handle().clone();
    app.state::<BridgeState>().load_preferences(&handle);
    app.on_menu_event(on_menu_event);

    // Attach to a running tammad in the background so the first paint never
    // waits on the socket; the UI's `daemon_status` joins this same attempt.
    {
        let h = handle.clone();
        tauri::async_runtime::spawn(async move {
            if let Some(link) = h.try_state::<std::sync::Arc<crate::daemon_link::DaemonLink>>() {
                let link = link.inner().clone();
                let _ = link.ensure_connected(&h).await;
            }
        });
    }

    install_menus(app)?;
    // Windows: the taskbar and Alt+Tab icon come from the app icon, not the shell's cache.
    if let Some(window) = app.get_webview_window("main") {
        crate::taskbar_identity::set_window_icons(&window);
    }
    crate::taskbar_identity::refresh_shell_icons_once(
        app.path().app_config_dir().ok(),
        app.package_info().version.to_string(),
    );

    {
        use tauri_plugin_deep_link::DeepLinkExt;
        // Only the copy on the default home claims `tamma://`; another home's copy (the
        // benchmark build) runs alongside it and must not redirect the person's links.
        #[cfg(any(windows, target_os = "linux"))]
        if crate::single_instance::is_default_home(
            std::env::var("TAMMA_HOME").ok().as_deref(),
            crate::daemon_link::user_home().as_deref(),
        ) {
            if let Err(e) = app.deep_link().register_all() {
                eprintln!("tamma:// registration failed: {e}");
            }
        }
        let h = handle.clone();
        app.deep_link().on_open_url(move |event| {
            for url in event.urls() {
                ipc::show_main_window(&h);
                ipc::route_deep_link(&h, url.as_str());
            }
        });
        if let Ok(Some(urls)) = app.deep_link().get_current() {
            for url in urls {
                ipc::route_deep_link(&handle, url.as_str());
            }
        }
    }
    Ok(())
}

/// Second launches on the same Tamma home (their deep links already handed to the
/// deep-link plugin by [`crate::single_instance`]) focus the existing instance.
pub fn on_second_instance<R: Runtime>(app: &AppHandle<R>, _argv: Vec<String>, _cwd: String) {
    ipc::show_main_window(app);
}

/// Intercept the native close button before the webview disappears.
pub fn on_window_event<R: Runtime>(window: &Window<R>, event: &WindowEvent) {
    if matches!(event, WindowEvent::Destroyed) && window.label() == "main" {
        crate::taskbar_identity::release_window_icons();
    }
    if let WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }) = event {
        let app = window.app_handle();
        let tokens = app.state::<BridgeState>().remember_drop(paths);
        if !tokens.is_empty() {
            ipc::emit(app, &ShellEvent::ProjectDrop { tokens });
        }
    }
    if let WindowEvent::CloseRequested { api, .. } = event {
        let app = window.app_handle();
        let Some(state) = app.try_state::<BridgeState>() else {
            return;
        };
        api.prevent_close();
        if state.background_on_close() {
            let _ = state.apply(app, LifecycleEvent::WindowCloseRequested);
            // Closing to the background is not quitting: a quit prompt left open would hold
            // automatic restarts forever.
            if let Some(link) = app.try_state::<std::sync::Arc<crate::daemon_link::DaemonLink>>() {
                link.quit_dismissed();
            }
            ipc::emit(app, &ShellEvent::QuitPromptClosed);
            let _ = window.hide();
        } else {
            tauri::async_runtime::spawn(ipc::request_quit(app.clone(), None));
        }
    }
}

pub fn on_run_event<R: Runtime>(app: &AppHandle<R>, event: RunEvent) {
    match event {
        // Platform quit requests pass through the same decision as the window.
        RunEvent::ExitRequested {
            code: None, api, ..
        } => {
            api.prevent_exit();
            tauri::async_runtime::spawn(ipc::request_quit(app.clone(), None));
        }
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => ipc::show_main_window(app),
        _ => {
            let _ = app;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn click(button: MouseButton, button_state: MouseButtonState) -> TrayIconEvent {
        TrayIconEvent::Click {
            id: "tamma-tray".into(),
            position: tauri::PhysicalPosition::default(),
            rect: tauri::Rect::default(),
            button,
            button_state,
        }
    }

    #[test]
    fn left_click_opens_tamma_outside_macos_only() {
        let left = click(MouseButton::Left, MouseButtonState::Up);
        assert!(opens_window_on_tray_event(false, &left));
        assert!(!opens_window_on_tray_event(true, &left));
        assert!(!opens_window_on_tray_event(
            false,
            &click(MouseButton::Left, MouseButtonState::Down)
        ));
        assert!(!opens_window_on_tray_event(
            false,
            &click(MouseButton::Right, MouseButtonState::Up)
        ));
        let double = TrayIconEvent::DoubleClick {
            id: "tamma-tray".into(),
            position: tauri::PhysicalPosition::default(),
            rect: tauri::Rect::default(),
            button: MouseButton::Left,
        };
        assert!(opens_window_on_tray_event(false, &double));
    }

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    // Linux only: on Windows the mock runtime pulls in comctl32 v6 entry points that the
    // test harness (which has no app manifest) cannot resolve (STATUS_ENTRYPOINT_NOT_FOUND).
    // Windows and Linux share this non-macOS code path.
    #[cfg(target_os = "linux")]
    #[test]
    fn desktop_window_has_no_native_menu_bar() {
        let app = tauri::test::mock_app();
        configure_window_menu(&app).unwrap();
        assert!(app.menu().is_none());
    }

    #[test]
    fn navigation_allows_only_bundled_assets() {
        assert!(is_allowed_navigation(
            &u("tauri://localhost/index.html"),
            false
        ));
        assert!(is_allowed_navigation(&u("http://tauri.localhost/"), false));
        assert!(!is_allowed_navigation(&u("https://evil.example/"), false));
        assert!(!is_allowed_navigation(&u("http://localhost:1420/"), false));
        assert!(!is_allowed_navigation(&u("file:///etc/passwd"), true));
    }

    #[test]
    fn dev_server_allowed_only_in_dev_on_its_port() {
        assert!(is_allowed_navigation(&u("http://localhost:1420/"), true));
        assert!(!is_allowed_navigation(&u("http://localhost:8080/"), true));
    }

    /// The only window permissions the in-app title bar needs (drag, double-click
    /// maximize, minimize, maximize/restore, close request, and reading the
    /// maximized / full-screen state). Anything else under `core:window` is refused.
    const TITLE_BAR_WINDOW_PERMISSIONS: [&str; 7] = [
        "core:window:allow-start-dragging",
        "core:window:allow-internal-toggle-maximize",
        "core:window:allow-minimize",
        "core:window:allow-toggle-maximize",
        "core:window:allow-close",
        "core:window:allow-is-maximized",
        "core:window:allow-is-fullscreen",
    ];

    #[test]
    fn capability_grants_no_generic_privileged_plugins() {
        let cap: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/main-window.json")).unwrap();
        let perms: Vec<&str> = cap["permissions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_str().expect("permissions are plain identifiers"))
            .collect();
        for p in &perms {
            if TITLE_BAR_WINDOW_PERMISSIONS.contains(p) || *p == "process:allow-restart" {
                continue;
            }
            for banned in [
                "fs:",
                "shell:",
                "opener:",
                "keychain",
                "stronghold",
                "deep-link:",
                "http:",
                "process:",
                "updater:",
                "core:default",
                "core:webview",
                "core:window",
            ] {
                assert!(
                    !p.starts_with(banned) && !p.contains(banned),
                    "{p} grants {banned}"
                );
            }
        }
        assert!(perms.contains(&"core:event:allow-listen"));
    }

    #[test]
    fn capability_grants_exactly_the_title_bar_window_permissions() {
        let cap: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/main-window.json")).unwrap();
        let mut granted: Vec<&str> = cap["permissions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p.as_str())
            .filter(|p| p.starts_with("core:window"))
            .collect();
        granted.sort_unstable();
        let mut expected = TITLE_BAR_WINDOW_PERMISSIONS.to_vec();
        expected.sort_unstable();
        assert_eq!(granted, expected);
        // The close button raises a close request the host can intercept; it must
        // never be able to tear the window down or exit the process directly.
        for forbidden in ["core:window:allow-destroy", "core:window:default"] {
            assert!(
                !granted.iter().any(|p| p.contains(forbidden)),
                "{forbidden} must stay ungranted"
            );
        }
    }

    #[test]
    fn window_chrome_is_drawn_by_the_app() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let win = &conf["app"]["windows"][0];
        assert_eq!(win["title"], "Tamma");
        // Windows / Linux: no OS title bar; the app draws its own and stays resizable.
        assert_eq!(win["decorations"], false);
        assert_eq!(win["resizable"], true);

        // macOS keeps native traffic lights over the app surface, with no title text.
        let mac: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.macos.conf.json")).unwrap();
        let mac_win = &mac["app"]["windows"][0];
        assert_eq!(mac_win["label"], win["label"]);
        assert_eq!(mac_win["decorations"], true);
        assert_eq!(mac_win["titleBarStyle"], "Overlay");
        assert_eq!(mac_win["hiddenTitle"], true);
        // The override replaces the whole window entry, so sizes must stay in step.
        for key in [
            "width",
            "height",
            "minWidth",
            "minHeight",
            "resizable",
            "title",
        ] {
            assert_eq!(mac_win[key], win[key], "{key} differs on macOS");
        }
    }

    #[test]
    fn csp_is_restrictive() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let csp = conf["app"]["security"]["csp"].as_str().unwrap();
        assert!(csp.contains("default-src 'self'"));
        assert!(csp.contains("script-src 'self'"));
        assert!(csp.contains("object-src 'none'"));
        // Only sandboxed Lawh content frames (https, exact content origin, `allow-scripts`
        // only, enforced by `@tamma/lawh-viewer`) may be embedded: never http, data:, blob:,
        // a wildcard or the app's own origin.
        let frame = csp
            .split(';')
            .map(str::trim)
            .find(|d| d.starts_with("frame-src"))
            .expect("frame-src directive");
        assert_eq!(frame, "frame-src https:");
        for dev in [csp, conf["app"]["security"]["devCsp"].as_str().unwrap()] {
            assert!(!dev.contains("frame-src 'self'") && !dev.contains("frame-src *"));
        }
        assert!(!csp.contains("unsafe-eval"));
        assert!(!csp.contains("script-src 'self' 'unsafe-inline'"));
        assert_eq!(conf["app"]["withGlobalTauri"], false);
    }
}

#[cfg(test)]
#[test]
fn tray_menu_orders_named_actions_and_separates_quit() {
    let items = tray_items_with(|action| Ok(Some(action.id())), || Ok::<_, ()>(None)).unwrap();
    assert_eq!(
        items,
        [
            Some("open"),
            Some("new_workflow"),
            Some("settings"),
            Some("check_updates"),
            None,
            Some("quit_ui")
        ]
    );
    assert_eq!(
        tray_items_with(|action| Ok(Some(action.id())), || Err("separator")),
        Err("separator")
    );
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
#[test]
fn tray_uses_the_bundle_image_on_macos_and_the_small_icon_on_linux() {
    let mut context = tauri::test::mock_context(tauri::test::noop_assets());
    context.set_default_window_icon(Some(tauri::image::Image::new_owned(
        vec![1, 2, 3, 255],
        1,
        1,
    )));
    let app = tauri::test::mock_builder().build(context).unwrap();
    let icon = tray_icon(&app).unwrap();
    if cfg!(target_os = "macos") {
        assert_eq!(icon.rgba(), [1, 2, 3, 255]);
    } else {
        assert_eq!((icon.width(), icon.height()), (32, 32));
    }
}
