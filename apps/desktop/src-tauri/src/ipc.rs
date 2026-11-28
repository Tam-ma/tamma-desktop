//! Typed IPC bridge between the Svelte 5 frontend and the native host.
//!
//! - Exactly ONE event channel ([`EVENT_CHANNEL`]) carries every host→UI event;
//!   the frontend's singleton daemon store is its only subscriber.
//! - Commands are narrow and typed; there is no generic passthrough to the
//!   daemon, filesystem, shell or keychain.
//! - Errors are structured `{ code, message }` and never echo secret input.

use crate::deep_link::{self, DeepLinkRoute};
use crate::external::{self, ExternalTarget};
use crate::lifecycle::{self, CloseBehavior, DaemonEffect, LifecycleEvent, LifecycleState};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager, Runtime, State};

/// The single multiplexed host→UI event channel.
pub const EVENT_CHANNEL: &str = "tammad:events";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MenuAction {
    Open,
    NewWorkflow,
    Inbox,
    CommandPalette,
    Settings,
    OpenInTerminal,
    StopDaemon,
    QuitUi,
}

impl MenuAction {
    pub const ALL: [MenuAction; 8] = [
        MenuAction::Open,
        MenuAction::NewWorkflow,
        MenuAction::Inbox,
        MenuAction::CommandPalette,
        MenuAction::Settings,
        MenuAction::OpenInTerminal,
        MenuAction::StopDaemon,
        MenuAction::QuitUi,
    ];

    pub fn id(self) -> &'static str {
        match self {
            MenuAction::Open => "open",
            MenuAction::NewWorkflow => "new_workflow",
            MenuAction::Inbox => "inbox",
            MenuAction::CommandPalette => "command_palette",
            MenuAction::Settings => "settings",
            MenuAction::OpenInTerminal => "open_in_terminal",
            MenuAction::StopDaemon => "stop_daemon",
            MenuAction::QuitUi => "quit_ui",
        }
    }

    /// Labels make the UI-vs-daemon distinction explicit (D5-1 dev notes).
    pub fn label(self) -> &'static str {
        match self {
            MenuAction::Open => "Open TammaDesktop",
            MenuAction::NewWorkflow => "New Workflow…",
            MenuAction::Inbox => "Inbox",
            MenuAction::CommandPalette => "Command Palette…",
            MenuAction::Settings => "Settings (Config Studio)…",
            MenuAction::OpenInTerminal => "Open in Terminal",
            MenuAction::StopDaemon => "Stop Tamma Daemon…",
            MenuAction::QuitUi => "Quit TammaDesktop UI (daemon keeps running)",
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
    #[serde(rename = "shell.menu")]
    Menu { action: MenuAction },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandError {
    pub code: String,
    pub message: String,
}

impl CommandError {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
        }
    }
}

impl From<lifecycle::LifecycleError> for CommandError {
    fn from(e: lifecycle::LifecycleError) -> Self {
        let msg = match e {
            lifecycle::LifecycleError::ConfirmationRequired => {
                "stopping the daemon pauses all autonomous work and must be confirmed".to_owned()
            }
            lifecycle::LifecycleError::Invalid { from, .. } => {
                format!("not allowed while the desktop is {from:?}")
            }
        };
        CommandError::new(e.code(), msg)
    }
}

#[derive(Debug, Default)]
pub struct BridgeState {
    lifecycle: Mutex<Option<LifecycleState>>,
    close_behavior: Mutex<CloseBehavior>,
}

impl BridgeState {
    pub fn lifecycle(&self) -> LifecycleState {
        self.lifecycle
            .lock()
            .map(|g| g.unwrap_or(LifecycleState::Starting))
            .unwrap_or(LifecycleState::Failed)
    }

    pub fn close_behavior(&self) -> CloseBehavior {
        self.close_behavior.lock().map(|g| *g).unwrap_or_default()
    }

    /// Apply a lifecycle event; on success, broadcast the new state.
    pub fn apply<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        event: LifecycleEvent,
    ) -> Result<lifecycle::Transition, lifecycle::LifecycleError> {
        let mut guard = self
            .lifecycle
            .lock()
            .map_err(|_| lifecycle::LifecycleError::Invalid {
                from: LifecycleState::Failed,
                event,
            })?;
        let from = guard.unwrap_or(LifecycleState::Starting);
        let t = lifecycle::transition(from, event)?;
        *guard = Some(t.next);
        drop(guard);
        emit(app, &ShellEvent::Lifecycle { state: t.next });
        Ok(t)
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
// Daemon endpoint discovery (D1-1 conventions; the client protocol lands there)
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

fn user_home() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonStatus {
    /// True only when a protocol handshake with `tammad` succeeded.
    pub connected: bool,
    pub endpoint: String,
    pub endpoint_present: bool,
    pub reason: Option<String>,
    pub lifecycle: LifecycleState,
}

fn discover_daemon(lifecycle: LifecycleState) -> DaemonStatus {
    let home = user_home();
    let env = std::env::var("TAMMA_HOME").ok();
    let Some(root) = tamma_home(env.as_deref(), home.as_deref()) else {
        return DaemonStatus {
            connected: false,
            endpoint: "(unresolved)".into(),
            endpoint_present: false,
            reason: Some("TAMMA_HOME is not an absolute path".into()),
            lifecycle,
        };
    };
    let (endpoint, present) = if cfg!(windows) {
        (r"\\.\pipe\tamma-<user-sid>".to_owned(), false)
    } else {
        let sock = root.join("daemon.sock");
        (redact_home(&sock, home.as_deref()), sock.exists())
    };
    let reason = if present {
        "tammad endpoint found; the desktop daemon client lands with D1-1 — using demo transport"
    } else {
        "tammad is not running — using demo transport"
    };
    DaemonStatus {
        connected: false,
        endpoint,
        endpoint_present: present,
        reason: Some(reason.into()),
        lifecycle,
    }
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
}

#[tauri::command]
pub fn shell_info(state: State<'_, BridgeState>) -> ShellInfo {
    ShellInfo {
        app_version: env!("CARGO_PKG_VERSION"),
        platform: std::env::consts::OS,
        event_channel: EVENT_CHANNEL,
        close_behavior: state.close_behavior(),
        lifecycle: state.lifecycle(),
    }
}

#[tauri::command]
pub fn daemon_status<R: Runtime>(app: AppHandle<R>, state: State<'_, BridgeState>) -> DaemonStatus {
    if state.lifecycle() == LifecycleState::Starting {
        let _ = state.apply(&app, LifecycleEvent::BeginConnect);
    }
    let status = discover_daemon(state.lifecycle());
    if state.lifecycle() == LifecycleState::Connecting {
        let event = if status.connected {
            LifecycleEvent::DaemonAttached
        } else {
            LifecycleEvent::DaemonUnavailable
        };
        let _ = state.apply(&app, event);
    }
    DaemonStatus {
        lifecycle: state.lifecycle(),
        ..status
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

/// Quit the desktop UI only. `tammad` and its workflows keep running.
#[tauri::command]
pub fn quit_ui<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, BridgeState>,
) -> Result<(), CommandError> {
    state.apply(&app, LifecycleEvent::QuitUiRequested)?;
    app.exit(0);
    Ok(())
}

/// Governed, drain-aware daemon stop. Requires explicit confirmation.
#[tauri::command]
pub fn stop_daemon(state: State<'_, BridgeState>, confirmed: bool) -> Result<(), CommandError> {
    // Validate (confirmation + attached state) without committing: the state
    // only moves to `daemon_draining` once the drain request is delivered.
    let t = lifecycle::transition(
        state.lifecycle(),
        LifecycleEvent::StopDaemonRequested { confirmed },
    )?;
    debug_assert_eq!(t.daemon, DaemonEffect::RequestDrain);
    // The drain RPC is a D1-1 client call; until it exists we must not pretend.
    Err(CommandError::new(
        "DAEMON.CLIENT_UNAVAILABLE",
        "drain request could not be delivered: the tammad client is not available yet",
    ))
}

#[tauri::command]
pub fn open_externally(target: ExternalTarget) -> Result<(), CommandError> {
    external::open(&target).map_err(|e| CommandError::new(e.code(), e.message()))
}

#[tauri::command]
pub fn set_close_behavior(
    state: State<'_, BridgeState>,
    behavior: CloseBehavior,
) -> Result<CloseBehavior, CommandError> {
    let mut g = state
        .close_behavior
        .lock()
        .map_err(|_| CommandError::new("SHELL.STATE_POISONED", "close behaviour unavailable"))?;
    *g = behavior;
    Ok(behavior)
}

/// Show (or recreate, if destroyed) the main window.
pub fn show_main_window<R: Runtime>(app: &AppHandle<R>) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    } else if let Some(cfg) = app.config().app.windows.iter().find(|w| w.label == "main") {
        let _ = tauri::WebviewWindowBuilder::from_config(app, cfg).and_then(|b| b.build());
    }
    if let Some(state) = app.try_state::<BridgeState>() {
        if state.lifecycle() == LifecycleState::Background {
            let _ = state.apply(app, LifecycleEvent::WindowReopened);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn quit_and_stop_labels_are_unambiguous() {
        assert!(MenuAction::QuitUi.label().contains("daemon keeps running"));
        assert!(MenuAction::StopDaemon.label().contains("Daemon"));
        assert!(!MenuAction::QuitUi.label().contains("Stop"));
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
            action: MenuAction::StopDaemon,
        })
        .unwrap();
        assert_eq!(
            v,
            serde_json::json!({ "kind": "shell.menu", "action": "stop_daemon" })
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

    #[test]
    fn discovery_never_claims_a_connection_without_a_handshake() {
        let s = discover_daemon(LifecycleState::Connecting);
        assert!(!s.connected);
        assert!(s.reason.is_some());
    }
}
