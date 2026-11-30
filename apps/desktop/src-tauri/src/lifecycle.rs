//! Connection and window visibility states. Service ownership and quit decisions live in DaemonLink.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleState {
    Starting,
    Connecting,
    Ready,
    Background,
    Closing,
    Detached,
    DaemonDraining,
    DaemonStopping,
    Failed,
}

/// Explicit choices override the platform's default window-close policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseBehavior {
    #[serde(alias = "hide")]
    Background,
    #[serde(alias = "destroy")]
    Quit,
    #[default]
    Platform,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleEvent {
    BeginConnect,
    DaemonAttached,
    DaemonUnavailable,
    DaemonLost,
    WindowCloseRequested,
    WindowReopened,
}

pub fn transition(from: LifecycleState, event: LifecycleEvent) -> Option<LifecycleState> {
    use LifecycleEvent as E;
    use LifecycleState as S;
    Some(match (from, event) {
        (S::Starting | S::Detached | S::Failed, E::BeginConnect) => S::Connecting,
        (S::Connecting, E::DaemonAttached) => S::Ready,
        (S::Connecting, E::DaemonUnavailable) => S::Detached,
        (S::Ready | S::Background | S::Connecting, E::DaemonLost) => S::Detached,
        (S::Ready | S::Detached, E::WindowCloseRequested) => S::Background,
        (S::Background, E::WindowReopened) => S::Ready,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connect_close_and_reopen() {
        use LifecycleEvent::*;
        use LifecycleState::*;
        assert_eq!(transition(Starting, BeginConnect), Some(Connecting));
        assert_eq!(transition(Connecting, DaemonAttached), Some(Ready));
        assert_eq!(transition(Ready, WindowCloseRequested), Some(Background));
        assert_eq!(transition(Background, WindowReopened), Some(Ready));
        assert_eq!(transition(Background, DaemonLost), Some(Detached));
        assert_eq!(transition(Connecting, DaemonUnavailable), Some(Detached));
    }
}
