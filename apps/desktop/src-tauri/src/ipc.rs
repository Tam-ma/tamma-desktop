//! Typed IPC bridge between the Svelte 5 frontend and the native host.
//!
//! - Exactly ONE event channel ([`EVENT_CHANNEL`]) carries every host→UI event;
//!   the frontend's singleton daemon store is its only subscriber.
//! - Commands are narrow and typed; there is no generic passthrough to the
//!   daemon, filesystem, shell or keychain.
//! - Errors are structured `{ code, message }` and never echo secret input.

use crate::daemon_link::{DaemonInfo, DaemonLink};
use crate::deep_link::{self, DeepLinkRoute};
use crate::external::{self, ExternalTarget};
use crate::lifecycle::{self, CloseBehavior, LifecycleEvent, LifecycleState};
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, Runtime, State};

/// The single multiplexed host→UI event channel.
pub const EVENT_CHANNEL: &str = "tammad:events";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MenuAction {
    Open,
    NewWorkflow,
    AddProject,
    Settings,
    CheckUpdates,
    QuitUi,
}

impl MenuAction {
    pub const ALL: [Self; 6] = [
        Self::Open,
        Self::NewWorkflow,
        Self::AddProject,
        Self::Settings,
        Self::CheckUpdates,
        Self::QuitUi,
    ];
    pub fn id(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::NewWorkflow => "new_workflow",
            Self::AddProject => "add_project",
            Self::Settings => "settings",
            Self::CheckUpdates => "check_updates",
            Self::QuitUi => "quit_ui",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Open => "Open Tamma",
            Self::NewWorkflow => "New workflow",
            Self::AddProject => "Add project…",
            Self::Settings => "Settings",
            Self::CheckUpdates => "Check for updates",
            Self::QuitUi => "Quit Tamma",
        }
    }
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.id() == id)
    }
}

/// Every host→UI event. `kind` values are namespaced `shell.*` so they can
/// share the channel with daemon events without collision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind")]
pub enum ShellEvent {
    #[serde(rename = "shell.lifecycle")]
    Lifecycle { state: LifecycleState },
    #[serde(rename = "shell.deep_link", rename_all = "camelCase")]
    DeepLink {
        route: DeepLinkRoute,
        requires_confirmation: bool,
    },
    #[serde(rename = "shell.deep_link_rejected")]
    DeepLinkRejected { code: String, message: String },
    #[serde(rename = "shell.quit_prompt")]
    QuitPrompt { count: i64 },
    /// The quit prompt is no longer wanted (the window went to the background).
    #[serde(rename = "shell.quit_prompt_closed")]
    QuitPromptClosed,
    #[serde(rename = "shell.thread")]
    Thread { id: String },
    #[serde(rename = "shell.project_drop")]
    ProjectDrop { tokens: Vec<String> },
    #[serde(rename = "shell.menu")]
    Menu { action: MenuAction },
    /// A clone's progress (Add project). Only the request id, a phase and a percentage: never
    /// a path, URL or repository name.
    #[serde(rename = "shell.clone_progress", rename_all = "camelCase")]
    CloneProgress {
        request_id: String,
        phase: crate::project_create::ClonePhase,
        percent: Option<u8>,
    },
}

#[cfg(not(test))]
pub(crate) use tokio::task::spawn_blocking;

// A private subprocess can make a worker fail before it calls any external tool.
#[cfg(test)]
pub(crate) fn spawn_blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> tokio::task::JoinHandle<T> {
    tokio::task::spawn_blocking(move || {
        assert!(
            std::env::var_os("TAMMA_TEST_WORKER_FAILURE").is_none(),
            "fixture worker failure"
        );
        work()
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandError {
    pub code: String,
    pub message: String,
    /// Allow-listed, non-secret facts about the failure the webview can act
    /// on (for example the status-check run to open). Absent for most errors.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

pub(crate) fn settings_directory(path: tauri::Result<PathBuf>) -> Result<PathBuf, CommandError> {
    path.map_err(|_| CommandError::new("SETTINGS.PATH", "Cannot find settings"))
}

impl CommandError {
    pub(crate) fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
            details: None,
        }
    }
}

pub use tamma_core::experimental::parse_experimental_flags;

#[derive(Debug, Default)]
pub struct BridgeState {
    pub(crate) check_requested: std::sync::atomic::AtomicBool,
    dropped_folders: Mutex<HashMap<String, (Instant, PathBuf)>>,
    lifecycle: Mutex<Option<LifecycleState>>,
    close_behavior: Mutex<CloseBehavior>,
    tray_available: std::sync::atomic::AtomicBool,
    experimental: Vec<String>,
}

impl BridgeState {
    pub fn from_env_and_args() -> Self {
        let env_val = std::env::var("TAMMA_EXPERIMENTAL").ok();
        let experimental = parse_experimental_flags(std::env::args().skip(1), env_val.as_deref());
        Self {
            experimental,
            ..Self::default()
        }
    }

    // Only the native drop event can grant a folder. The webview receives one-use
    // tokens, so it cannot substitute an arbitrary path for the native picker.
    pub fn remember_drop(&self, paths: &[PathBuf]) -> Vec<String> {
        let mut folders = self.dropped_folders.lock().unwrap();
        let now = Instant::now();
        folders.retain(|_, (added, _)| now.duration_since(*added) < Duration::from_secs(300));
        paths
            .iter()
            .filter(|path| path.is_dir())
            .map(|path| {
                let token = uuid::Uuid::now_v7().to_string();
                folders.insert(token.clone(), (now, path.clone()));
                token
            })
            .collect()
    }

    pub fn take_dropped_folder(&self, token: &str) -> Option<PathBuf> {
        self.dropped_folders
            .lock()
            .unwrap()
            .remove(token)
            .map(|(_, path)| path)
    }

    pub fn experimental(&self) -> &[String] {
        &self.experimental
    }

    pub fn lifecycle(&self) -> LifecycleState {
        self.lifecycle
            .lock()
            .map(|g| g.unwrap_or(LifecycleState::Starting))
            .unwrap_or(LifecycleState::Failed)
    }

    pub fn load_preferences<R: Runtime>(&self, app: &AppHandle<R>) {
        let saved = app
            .path()
            .app_config_dir()
            .ok()
            .and_then(|dir| std::fs::read_to_string(dir.join("background-on-close")).ok());
        *self.close_behavior.lock().expect("settings lock") = match saved.as_deref() {
            Some("on") => CloseBehavior::Background,
            Some("off") => CloseBehavior::Quit,
            _ => CloseBehavior::Platform,
        };
    }

    pub fn close_behavior(&self) -> CloseBehavior {
        self.close_behavior.lock().map(|g| *g).unwrap_or_default()
    }

    pub fn set_tray_available(&self, available: bool) {
        self.tray_available
            .store(available, std::sync::atomic::Ordering::Release);
    }

    /// Whether closing the window hides Tamma instead of quitting.
    pub fn background_on_close(&self) -> bool {
        background_on_close(
            cfg!(target_os = "macos"),
            self.tray_available
                .load(std::sync::atomic::Ordering::Acquire),
            self.close_behavior(),
        )
    }

    /// The setting as it applies on this computer: `Platform` resolved.
    pub fn effective_close_behavior(&self) -> CloseBehavior {
        if self.background_on_close() {
            CloseBehavior::Background
        } else {
            CloseBehavior::Quit
        }
    }

    /// Apply a lifecycle event; on success, broadcast the new state.
    pub fn apply<R: Runtime>(&self, app: &AppHandle<R>, event: LifecycleEvent) -> Option<()> {
        let mut guard = self.lifecycle.lock().ok()?;
        let from = guard.unwrap_or(LifecycleState::Starting);
        let next = lifecycle::transition(from, event)?;
        *guard = Some(next);
        drop(guard);
        emit(app, &ShellEvent::Lifecycle { state: next });
        Some(())
    }
}

/// The default keeps Tamma running whenever there is a way back to it: the
/// Dock on macOS, the tray icon elsewhere. Without a tray it quits.
pub fn background_on_close(mac: bool, tray: bool, setting: CloseBehavior) -> bool {
    match setting {
        CloseBehavior::Background => true,
        CloseBehavior::Quit => false,
        CloseBehavior::Platform => mac || tray,
    }
}

pub fn emit<R: Runtime>(app: &AppHandle<R>, event: &ShellEvent) {
    // Emitting only fails when the app is shutting down; nothing to recover.
    let _ = app.emit(EVENT_CHANNEL, event);
}

/// Validate a raw deep link and forward the outcome on the event channel.
pub fn route_deep_link<R: Runtime>(app: &AppHandle<R>, raw: &str) {
    let event = match deep_link::parse(raw) {
        Ok(route) => ShellEvent::DeepLink {
            requires_confirmation: route.requires_confirmation(),
            route,
        },
        Err(e) => ShellEvent::DeepLinkRejected {
            code: e.code().to_owned(),
            message: e.to_string(),
        },
    };
    emit(app, &event);
}

// ---------------------------------------------------------------------------
// Daemon endpoint discovery (D1-1 conventions; the live client is `daemon_link`)
// ---------------------------------------------------------------------------

/// Canonical state root: `TAMMA_HOME` if absolute, else `~/.tamma`.
pub fn tamma_home(env_home: Option<&str>, user_home: Option<&Path>) -> Option<PathBuf> {
    match env_home.map(str::trim).filter(|s| !s.is_empty()) {
        Some(h) => {
            let p = PathBuf::from(h);
            p.is_absolute().then_some(p)
        }
        None => user_home.map(|h| h.join(".tamma")),
    }
}

/// Display form that never leaks the user's home directory path.
pub fn redact_home(path: &Path, user_home: Option<&Path>) -> String {
    if let Some(home) = user_home {
        if let Ok(rest) = path.strip_prefix(home) {
            return format!("~/{}", rest.display());
        }
    }
    path.display().to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonStatus {
    /// True only when a protocol handshake with `tammad` succeeded.
    pub connected: bool,
    /// Connected, starting, disconnected, or stopped after too many automatic restarts.
    pub phase: crate::daemon_link::LinkPhase,
    pub endpoint: String,
    pub endpoint_present: bool,
    pub reason: Option<String>,
    /// Stable start-failure code (`START.*`) whenever `reason` is set.
    pub error_code: Option<&'static str>,
    /// For `START.FOLDER_ACCESS` only: the configured folder macOS refused,
    /// shown in the Start step's message and nowhere else.
    pub error_folder: Option<String>,
    pub lifecycle: LifecycleState,
    /// Negotiated daemon identity; `None` unless `connected`.
    pub daemon: Option<DaemonInfo>,
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellInfo {
    pub app_version: &'static str,
    pub platform: &'static str,
    pub event_channel: &'static str,
    pub close_behavior: CloseBehavior,
    pub lifecycle: LifecycleState,
    pub experimental: Vec<String>,
}

#[tauri::command]
pub fn shell_info(state: State<'_, BridgeState>) -> ShellInfo {
    ShellInfo {
        app_version: env!("CARGO_PKG_VERSION"),
        platform: std::env::consts::OS,
        event_channel: EVENT_CHANNEL,
        close_behavior: state.effective_close_behavior(),
        lifecycle: state.lifecycle(),
        experimental: state.experimental().to_vec(),
    }
}

/// Resolve and (re)attach to `tammad`. A missing daemon is not an error: the
/// UI falls back to its clearly labelled demo transport.
///
/// With `report_only` (the status bar's heartbeat) it only reports where the link stands: it
/// never dials or starts the service, so polling can't bring back one that stopped. Connecting
/// and starting are for app start and the person's own Retry / Reconnect.
#[tauri::command]
pub async fn daemon_status<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, BridgeState>,
    link: State<'_, Arc<DaemonLink>>,
    report_only: Option<bool>,
) -> Result<DaemonStatus, CommandError> {
    if report_only == Some(true) {
        return Ok(daemon_status_from(link.current().await, state.lifecycle()));
    }
    if matches!(
        state.lifecycle(),
        LifecycleState::Starting | LifecycleState::Detached | LifecycleState::Failed
    ) {
        let _ = state.apply(&app, LifecycleEvent::BeginConnect);
    }
    let status = link.inner().ensure_connected(&app).await;
    if state.lifecycle() == LifecycleState::Connecting {
        let event = if status.connected {
            LifecycleEvent::DaemonAttached
        } else {
            LifecycleEvent::DaemonUnavailable
        };
        let _ = state.apply(&app, event);
    }
    Ok(daemon_status_from(status, state.lifecycle()))
}

fn daemon_status_from(
    status: crate::daemon_link::LinkStatus,
    lifecycle: LifecycleState,
) -> DaemonStatus {
    DaemonStatus {
        connected: status.connected,
        phase: status.phase,
        endpoint: status.endpoint,
        endpoint_present: status.endpoint_present,
        reason: status.reason,
        error_code: status.error_code,
        error_folder: status.error_folder,
        lifecycle,
        daemon: status.daemon,
    }
}

#[tauri::command]
pub fn validate_deep_link(url: String) -> Result<ShellEvent, CommandError> {
    deep_link::parse(&url)
        .map(|route| ShellEvent::DeepLink {
            requires_confirmation: route.requires_confirmation(),
            route,
        })
        .map_err(|e| CommandError::new(e.code(), e.to_string()))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuitChoice {
    Quit,
    Background,
    /// The person closed the quit prompt without quitting.
    Cancel,
}

/// How long the app may take to exit once it decided to, before the process ends anyway.
pub const EXIT_GRACE: Duration = Duration::from_secs(5);

/// Quits: stops the service this app launched ([`DaemonLink::quit`], bounded by
/// [`crate::daemon_link::QUIT_BUDGET`]), then exits. With running work and no `choice` yet it
/// asks the person first.
pub async fn request_quit<R: Runtime>(app: AppHandle<R>, choice: Option<QuitChoice>) {
    let link = app.state::<Arc<DaemonLink>>().inner().clone();
    match choice {
        Some(QuitChoice::Background) => {
            link.quit_dismissed();
            let _ = app
                .state::<BridgeState>()
                .apply(&app, LifecycleEvent::WindowCloseRequested);
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.hide();
            }
            return;
        }
        Some(QuitChoice::Cancel) => {
            link.quit_dismissed();
            return;
        }
        Some(QuitChoice::Quit) | None => {}
    }
    if let Some(count) = link.quit(choice.is_some()).await {
        // Raising or recreating the window uses native UI calls. A stuck WebView must
        // leave the quit task free for a second request to stop the service and exit.
        let handle = app.clone();
        tauri::async_runtime::spawn_blocking(move || {
            if link.quit_prompt_open() {
                show_main_window(&handle);
                if link.quit_prompt_open() {
                    emit(&handle, &ShellEvent::QuitPrompt { count });
                }
            }
        });
    } else {
        exit_app(&app);
    }
}

/// Exits the app. Exiting goes through the main thread's event loop; if that is stuck, the
/// process still ends [`EXIT_GRACE`] later (and the service it launched stops on its own),
/// unless an update is being installed.
pub fn exit_app<R: Runtime>(app: &AppHandle<R>) {
    let installing = app
        .try_state::<Arc<DaemonLink>>()
        .is_some_and(|link| link.installing());
    if !installing && claim_exit_timer(&EXIT_TIMER) {
        exit_after(EXIT_GRACE);
    }
    app.exit(0);
}

/// Set once the forced-exit timer runs: repeated quits start only one.
static EXIT_TIMER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether this caller is the first to start the forced-exit timer.
fn claim_exit_timer(timer: &std::sync::atomic::AtomicBool) -> bool {
    !timer.swap(true, std::sync::atomic::Ordering::SeqCst)
}

fn exit_after(grace: Duration) {
    let _ = std::thread::Builder::new()
        .name("tamma-exit".into())
        .spawn(move || {
            std::thread::sleep(grace);
            eprintln!("Tamma: the app did not exit in time; ending it");
            std::process::exit(0);
        });
}

#[tauri::command]
pub async fn quit_ui<R: Runtime>(app: AppHandle<R>, choice: Option<QuitChoice>) {
    request_quit(app, choice).await;
}

#[tauri::command]
pub async fn open_external(
    link: State<'_, Arc<DaemonLink>>,
    url: String,
) -> Result<(), CommandError> {
    open_externally(link, ExternalTarget::Url { url }).await
}

#[tauri::command]
pub async fn open_externally(
    link: State<'_, Arc<DaemonLink>>,
    target: ExternalTarget,
) -> Result<(), CommandError> {
    external::open(&target, &link)
        .await
        .map_err(|e| CommandError::new(e.code(), e.message()))
}

#[tauri::command]
pub fn set_close_behavior<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, BridgeState>,
    behavior: CloseBehavior,
) -> Result<CloseBehavior, CommandError> {
    let mut g = state
        .close_behavior
        .lock()
        .map_err(|_| CommandError::new("SHELL.STATE_POISONED", "close behaviour unavailable"))?;
    let dir = settings_directory(app.path().app_config_dir())?;
    std::fs::create_dir_all(&dir)
        .and_then(|()| {
            std::fs::write(
                dir.join("background-on-close"),
                match behavior {
                    CloseBehavior::Background => "on",
                    CloseBehavior::Quit => "off",
                    CloseBehavior::Platform => "platform",
                },
            )
        })
        .map_err(|_| CommandError::new("SETTINGS.WRITE", "Cannot save settings"))?;
    *g = behavior;
    Ok(behavior)
}

/// Result of asking the OS to bring the main window to the front.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusResult {
    pub focused: bool,
    pub attention_requested: bool,
}

/// Narrow window-focus surface so unit tests can verify the focus and
/// attention-fallback sequence without a display server.
pub trait FocusTarget {
    fn activate_app(&self) -> Result<(), String>;
    fn unminimize(&self) -> Result<(), String>;
    fn show(&self) -> Result<(), String>;
    fn set_focus(&self) -> Result<(), String>;
    fn is_focused(&self) -> Result<bool, String>;
    fn request_user_attention(&self, attention: tauri::UserAttentionType) -> Result<(), String>;
}

struct MainWindowFocus<'a, R: Runtime> {
    app: &'a AppHandle<R>,
    window: tauri::WebviewWindow<R>,
}

fn focus_error(error: tauri::Error) -> String {
    error.to_string()
}

impl<R: Runtime> FocusTarget for MainWindowFocus<'_, R> {
    fn activate_app(&self) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            self.app.show().map_err(focus_error)?;
        }
        #[cfg(not(target_os = "macos"))]
        let _ = self.app;
        Ok(())
    }

    fn unminimize(&self) -> Result<(), String> {
        self.window.unminimize().map_err(focus_error)
    }

    fn show(&self) -> Result<(), String> {
        self.window.show().map_err(focus_error)
    }

    fn set_focus(&self) -> Result<(), String> {
        self.window.set_focus().map_err(focus_error)
    }

    fn is_focused(&self) -> Result<bool, String> {
        self.window.is_focused().map_err(focus_error)
    }

    fn request_user_attention(&self, attention: tauri::UserAttentionType) -> Result<(), String> {
        self.window
            .request_user_attention(Some(attention))
            .map_err(focus_error)
    }
}

/// Unminimize, show, focus (and on macOS activate) the target window. If the OS
/// refuses to steal focus (e.g. Windows foreground lock), request user
/// attention instead (flash taskbar / bounce dock icon).
pub fn bring_to_front<T: FocusTarget>(target: &T) -> FocusResult {
    let _ = target.activate_app();
    let _ = target.unminimize();
    let _ = target.show();
    let set_ok = target.set_focus().is_ok();
    let focused = set_ok && target.is_focused().unwrap_or(false);
    if focused {
        return FocusResult {
            focused: true,
            attention_requested: false,
        };
    }
    let attention_requested = target
        .request_user_attention(tauri::UserAttentionType::Informational)
        .is_ok();
    FocusResult {
        focused: false,
        attention_requested,
    }
}

/// Show (or recreate, if destroyed) the main window and bring it to the front.
pub fn focus_window<R: Runtime>(app: &AppHandle<R>) -> FocusResult {
    let window = app.get_webview_window("main").or_else(|| {
        app.config()
            .app
            .windows
            .iter()
            .find(|w| w.label == "main")
            .and_then(|cfg| tauri::WebviewWindowBuilder::from_config(app, cfg).ok())
            .and_then(|b| b.build().ok())
    });
    if let Some(state) = app.try_state::<BridgeState>() {
        if state.lifecycle() == LifecycleState::Background {
            let _ = state.apply(app, LifecycleEvent::WindowReopened);
        }
    }
    match window {
        Some(window) => bring_to_front(&MainWindowFocus { app, window }),
        None => FocusResult {
            focused: false,
            attention_requested: false,
        },
    }
}

/// Show (or recreate, if destroyed) the main window.
pub fn show_main_window<R: Runtime>(app: &AppHandle<R>) {
    let _ = focus_window(app);
}

#[tauri::command]
pub fn focus_main_window<R: Runtime>(app: AppHandle<R>) -> FocusResult {
    focus_window(&app)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn quit_prompt_background_updates_shell_info() {
        let app = tauri::test::mock_builder()
            .manage(Arc::new(DaemonLink::default()))
            .manage(BridgeState::default())
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let state = app.state::<BridgeState>();
        for event in [LifecycleEvent::BeginConnect, LifecycleEvent::DaemonAttached] {
            state.apply(app.handle(), event).unwrap();
        }
        assert_eq!(shell_info(state).lifecycle, LifecycleState::Ready);

        tauri::async_runtime::block_on(quit_ui(app.handle().clone(), Some(QuitChoice::Background)));

        assert_eq!(
            shell_info(app.state::<BridgeState>()).lifecycle,
            LifecycleState::Background
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn platform_setting_replaces_a_saved_quit_override() {
        let dir = tempfile::tempdir().unwrap();
        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        context.config_mut().app.app_directories_override = Some(
            tauri::utils::config::AppDirectoriesOverride::Root(dir.path().to_owned()),
        );
        let app = tauri::test::mock_builder()
            .manage(BridgeState::default())
            .build(context)
            .unwrap();
        let reloaded = BridgeState::default();

        set_close_behavior(app.handle().clone(), app.state(), CloseBehavior::Quit).unwrap();
        reloaded.load_preferences(app.handle());
        assert_eq!(reloaded.close_behavior(), CloseBehavior::Quit);

        set_close_behavior(app.handle().clone(), app.state(), CloseBehavior::Platform).unwrap();
        reloaded.load_preferences(app.handle());
        assert_eq!(reloaded.close_behavior(), CloseBehavior::Platform);
    }

    #[test]
    fn only_one_forced_exit_timer_starts() {
        let timer = std::sync::atomic::AtomicBool::new(false);
        assert!(claim_exit_timer(&timer));
        assert!(!claim_exit_timer(&timer));
        assert!(!claim_exit_timer(&timer));
    }

    #[test]
    fn default_close_goes_to_background_wherever_there_is_a_way_back() {
        for mac in [false, true] {
            assert!(background_on_close(mac, true, CloseBehavior::default()));
            for tray in [false, true] {
                assert!(background_on_close(mac, tray, CloseBehavior::Background));
                assert!(!background_on_close(mac, tray, CloseBehavior::Quit));
            }
        }
        // Windows or Linux with no tray: hiding would leave no way back.
        assert!(!background_on_close(false, false, CloseBehavior::default()));
        assert!(background_on_close(true, false, CloseBehavior::default()));
    }

    #[test]
    fn parses_experimental_flags_from_cli_and_env() {
        assert!(parse_experimental_flags::<[&str; 0], _>([], None).is_empty());
        assert_eq!(
            parse_experimental_flags(["--experimental=arabic"], None),
            vec!["arabic"]
        );
        assert_eq!(
            parse_experimental_flags(["--other", "--experimental", " Arabic , foo "], None),
            vec!["arabic", "foo"]
        );
        assert_eq!(
            parse_experimental_flags::<[&str; 0], _>([], Some("arabic,beta,arabic")),
            vec!["arabic", "beta"]
        );
        assert_eq!(
            parse_experimental_flags(["--experimental=beta"], Some("arabic")),
            vec!["arabic", "beta"]
        );
        // Reject invalid characters in flag tokens.
        assert_eq!(
            parse_experimental_flags(["--experimental=arabic,bad flag,../nope"], None),
            vec!["arabic"]
        );
    }

    #[test]
    fn jev_flag_is_off_by_default_and_parses_cli_and_env() {
        assert!(!parse_experimental_flags::<[&str; 0], _>([], None)
            .iter()
            .any(|f| f == "jev"));
        assert!(!parse_experimental_flags(["--experimental=arabic"], None)
            .iter()
            .any(|f| f == "jev"));
        assert_eq!(
            parse_experimental_flags(["--experimental=jev"], None),
            vec!["jev"]
        );
        assert_eq!(
            parse_experimental_flags(["--experimental", " JEV "], None),
            vec!["jev"]
        );
        assert_eq!(
            parse_experimental_flags::<[&str; 0], _>([], Some("jev")),
            vec!["jev"]
        );
        assert_eq!(
            parse_experimental_flags(["--experimental=jev"], Some("arabic")),
            vec!["arabic", "jev"]
        );
    }

    #[test]
    fn menu_ids_round_trip_and_are_unique() {
        let mut ids: Vec<_> = MenuAction::ALL.iter().map(|a| a.id()).collect();
        for a in MenuAction::ALL {
            assert_eq!(MenuAction::from_id(a.id()), Some(a));
        }
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), MenuAction::ALL.len());
        assert_eq!(MenuAction::from_id("rm -rf"), None);
    }

    #[test]
    fn native_drop_only_grants_directories_once() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("readme");
        std::fs::write(&file, "").unwrap();
        let state = BridgeState::default();
        assert!(state.remember_drop(std::slice::from_ref(&file)).is_empty());
        let tokens = state.remember_drop(&[file, root.path().to_owned()]);
        assert_eq!(tokens.len(), 1);
        assert_eq!(
            state.take_dropped_folder(&tokens[0]).as_deref(),
            Some(root.path())
        );
        assert_eq!(state.take_dropped_folder(&tokens[0]), None);
    }

    #[test]
    fn quit_and_stop_labels_are_unambiguous() {
        assert_eq!(
            MenuAction::ALL.map(MenuAction::label),
            [
                "Open Tamma",
                "New workflow",
                "Add project…",
                "Settings",
                "Check for updates",
                "Quit Tamma"
            ]
        );
    }

    #[test]
    fn shell_events_use_namespaced_kinds() {
        let v = serde_json::to_value(ShellEvent::Lifecycle {
            state: LifecycleState::Ready,
        })
        .unwrap();
        assert_eq!(
            v,
            serde_json::json!({ "kind": "shell.lifecycle", "state": "ready" })
        );
        let v = serde_json::to_value(ShellEvent::Menu {
            action: MenuAction::Settings,
        })
        .unwrap();
        assert_eq!(
            v,
            serde_json::json!({ "kind": "shell.menu", "action": "settings" })
        );
        let route = deep_link::parse("tamma://new?prompt=hi").unwrap();
        let v = serde_json::to_value(ShellEvent::DeepLink {
            requires_confirmation: true,
            route,
        })
        .unwrap();
        assert_eq!(v["kind"], "shell.deep_link");
        assert_eq!(v["requiresConfirmation"], true);
        assert_eq!(v["route"]["route"], "new");
        assert_eq!(v["route"]["prefill"]["prompt"], "hi");
    }

    #[test]
    fn validate_deep_link_returns_structured_errors() {
        let err = validate_deep_link("tamma://nope".into()).unwrap_err();
        assert_eq!(err.code, "DEEPLINK.UNKNOWN_ROUTE");
        assert!(validate_deep_link("tamma://inbox".into()).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn tamma_home_resolution() {
        let home = Path::new("/home/dev");
        assert_eq!(
            tamma_home(None, Some(home)),
            Some(PathBuf::from("/home/dev/.tamma"))
        );
        assert_eq!(
            tamma_home(Some("/srv/tamma"), Some(home)),
            Some(PathBuf::from("/srv/tamma"))
        );
        assert_eq!(tamma_home(Some("relative/dir"), Some(home)), None);
        assert_eq!(
            tamma_home(Some("  "), Some(home)),
            Some(PathBuf::from("/home/dev/.tamma"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn endpoint_display_redacts_home() {
        let home = Path::new("/home/dev");
        assert_eq!(
            redact_home(Path::new("/home/dev/.tamma/daemon.sock"), Some(home)),
            "~/.tamma/daemon.sock"
        );
        assert_eq!(
            redact_home(Path::new("/srv/tamma/daemon.sock"), Some(home)),
            "/srv/tamma/daemon.sock"
        );
    }

    struct MockFocusTarget {
        calls: Mutex<Vec<&'static str>>,
        set_focus_ok: bool,
        focused_after: bool,
        attention_calls: Mutex<Vec<tauri::UserAttentionType>>,
        window_gone: bool,
    }

    impl MockFocusTarget {
        fn new(set_focus_ok: bool, focused_after: bool) -> Self {
            MockFocusTarget {
                calls: Mutex::new(Vec::new()),
                set_focus_ok,
                focused_after,
                attention_calls: Mutex::new(Vec::new()),
                window_gone: false,
            }
        }
    }

    impl FocusTarget for MockFocusTarget {
        fn activate_app(&self) -> Result<(), String> {
            self.calls.lock().unwrap().push("activate_app");
            Ok(())
        }
        fn unminimize(&self) -> Result<(), String> {
            self.calls.lock().unwrap().push("unminimize");
            Ok(())
        }
        fn show(&self) -> Result<(), String> {
            self.calls.lock().unwrap().push("show");
            Ok(())
        }
        fn set_focus(&self) -> Result<(), String> {
            self.calls.lock().unwrap().push("set_focus");
            if self.set_focus_ok {
                Ok(())
            } else {
                Err("focus denied".into())
            }
        }
        fn is_focused(&self) -> Result<bool, String> {
            self.calls.lock().unwrap().push("is_focused");
            if self.window_gone {
                return Err(focus_error(tauri::Error::FailedToReceiveMessage));
            }
            Ok(self.focused_after)
        }
        fn request_user_attention(
            &self,
            attention: tauri::UserAttentionType,
        ) -> Result<(), String> {
            self.calls.lock().unwrap().push("request_user_attention");
            self.attention_calls.lock().unwrap().push(attention);
            if self.window_gone {
                return Err(focus_error(tauri::Error::FailedToReceiveMessage));
            }
            Ok(())
        }
    }

    #[test]
    fn bring_to_front_activates_shows_and_focuses_without_flashing_when_focused() {
        let mock = MockFocusTarget::new(true, true);
        let res = bring_to_front(&mock);
        assert_eq!(
            res,
            FocusResult {
                focused: true,
                attention_requested: false,
            }
        );
        assert_eq!(
            *mock.calls.lock().unwrap(),
            vec![
                "activate_app",
                "unminimize",
                "show",
                "set_focus",
                "is_focused"
            ]
        );
        assert!(mock.attention_calls.lock().unwrap().is_empty());
    }

    #[test]
    fn bring_to_front_requests_attention_when_os_refuses_focus_steal() {
        let mock = MockFocusTarget::new(true, false);
        let res = bring_to_front(&mock);
        assert_eq!(
            res,
            FocusResult {
                focused: false,
                attention_requested: true,
            }
        );
        assert_eq!(
            *mock.calls.lock().unwrap(),
            vec![
                "activate_app",
                "unminimize",
                "show",
                "set_focus",
                "is_focused",
                "request_user_attention"
            ]
        );
        assert_eq!(mock.attention_calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_window_closed_during_focus_cannot_request_attention() {
        let mut target = MockFocusTarget::new(true, false);
        target.window_gone = true;
        assert_eq!(
            bring_to_front(&target),
            FocusResult {
                focused: false,
                attention_requested: false
            }
        );
        assert_eq!(
            target.attention_calls.lock().unwrap().as_slice(),
            &[tauri::UserAttentionType::Informational]
        );
    }

    #[test]
    fn bring_to_front_requests_attention_when_set_focus_errors() {
        let mock = MockFocusTarget::new(false, false);
        let res = bring_to_front(&mock);
        assert_eq!(
            res,
            FocusResult {
                focused: false,
                attention_requested: true,
            }
        );
        assert_eq!(
            *mock.calls.lock().unwrap(),
            vec![
                "activate_app",
                "unminimize",
                "show",
                "set_focus",
                "request_user_attention"
            ]
        );
    }
}

#[cfg(test)]
#[test]
fn new_drops_prune_expired_grants_and_preserve_recent_single_use_grants() {
    let directory = tempfile::tempdir().unwrap();
    let state = BridgeState::default();
    let initial = state.remember_drop(&[directory.path().to_owned(), directory.path().to_owned()]);
    state
        .dropped_folders
        .lock()
        .unwrap()
        .get_mut(&initial[0])
        .unwrap()
        .0 = Instant::now() - Duration::from_secs(301);
    let fresh = state.remember_drop(&[directory.path().to_owned()]);
    assert!(state.take_dropped_folder(&initial[0]).is_none());
    for token in [&initial[1], &fresh[0]] {
        assert_eq!(
            state.take_dropped_folder(token).as_deref(),
            Some(directory.path())
        );
        assert!(state.take_dropped_folder(token).is_none());
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
#[test]
fn a_poisoned_preference_lock_reports_an_error_instead_of_writing_settings() {
    use tauri::Manager;
    let app = tauri::test::mock_app();
    app.manage(BridgeState::default());
    let state = app.state::<BridgeState>();
    std::thread::scope(|scope| {
        assert!(scope
            .spawn(|| {
                let _guard = state.close_behavior.lock().unwrap();
                panic!("interrupted write")
            })
            .join()
            .is_err());
    });
    let error = set_close_behavior(app.handle().clone(), state, CloseBehavior::Quit).unwrap_err();
    assert_eq!(error.code, "SHELL.STATE_POISONED");
}
