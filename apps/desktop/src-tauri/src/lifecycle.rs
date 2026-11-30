//! Desktop UI lifecycle state machine (D5-1 AC3, plan step 4).
//!
//! The UI process lifetime and the daemon lifetime are independent. Closing a
//! window or quitting the UI *detaches*; only an explicit, confirmed
//! `StopDaemonRequested` can ever produce a daemon effect. This invariant is
//! encoded in [`transition`] and pinned by tests.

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

/// What closing the last window does to the webview. Neither option stops work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseBehavior {
    /// Hide the window; the webview stays resident for instant reopen.
    Hide,
    /// Destroy the webview to reclaim memory; the tray keeps the UI process alive.
    Destroy,
    #[default]
    Platform,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleEvent {
    BeginConnect,
    DaemonAttached,
    DaemonUnavailable,
    /// The live connection to an attached daemon dropped (crash or external stop).
    DaemonLost,
    WindowCloseRequested,
    WindowReopened,
    QuitUiRequested,
    StopDaemonRequested {
        confirmed: bool,
    },
    DaemonDrained,
    DaemonStopped,
    Fatal,
}

/// The only side effect the UI lifecycle may request from the daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonEffect {
    None,
    /// Ask `tammad` to drain (checkpoint active workflows) before stopping.
    RequestDrain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Transition {
    pub next: LifecycleState,
    pub daemon: DaemonEffect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleError {
    /// Stopping the daemon is destructive to autonomy and must be confirmed.
    ConfirmationRequired,
    Invalid {
        from: LifecycleState,
        event: LifecycleEvent,
    },
}

impl LifecycleError {
    pub fn code(&self) -> &'static str {
        match self {
            LifecycleError::ConfirmationRequired => "LIFECYCLE.CONFIRMATION_REQUIRED",
            LifecycleError::Invalid { .. } => "LIFECYCLE.INVALID_TRANSITION",
        }
    }
}

fn to(next: LifecycleState) -> Result<Transition, LifecycleError> {
    Ok(Transition {
        next,
        daemon: DaemonEffect::None,
    })
}

pub fn transition(
    from: LifecycleState,
    event: LifecycleEvent,
) -> Result<Transition, LifecycleError> {
    use LifecycleEvent as E;
    use LifecycleState as S;
    match (from, event) {
        (_, E::Fatal) => to(S::Failed),
        (S::Starting | S::Detached | S::Failed, E::BeginConnect) => to(S::Connecting),
        (S::Connecting, E::DaemonAttached) => to(S::Ready),
        (S::Connecting, E::DaemonUnavailable) => to(S::Detached),
        (S::Ready | S::Background | S::Connecting, E::DaemonLost) => to(S::Detached),
        (S::Ready | S::Detached, E::WindowCloseRequested) => to(S::Background),
        (S::Background, E::WindowReopened) => to(S::Ready),
        // Quitting the UI never touches the daemon: work keeps running in tammad.
        (s, E::QuitUiRequested) if s != S::DaemonStopping => to(S::Closing),
        (_, E::StopDaemonRequested { confirmed: false }) => {
            Err(LifecycleError::ConfirmationRequired)
        }
        (S::Ready | S::Background, E::StopDaemonRequested { confirmed: true }) => Ok(Transition {
            next: S::DaemonDraining,
            daemon: DaemonEffect::RequestDrain,
        }),
        (S::DaemonDraining, E::DaemonDrained) => to(S::DaemonStopping),
        (S::DaemonStopping, E::DaemonStopped) => to(S::Detached),
        (from, event) => Err(LifecycleError::Invalid { from, event }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use LifecycleEvent as E;
    use LifecycleState as S;

    const ALL: [S; 9] = [
        S::Starting,
        S::Connecting,
        S::Ready,
        S::Background,
        S::Closing,
        S::Detached,
        S::DaemonDraining,
        S::DaemonStopping,
        S::Failed,
    ];

    #[test]
    fn happy_path_connect_close_reopen() {
        let t = transition(S::Starting, E::BeginConnect).unwrap();
        assert_eq!(t.next, S::Connecting);
        let t = transition(t.next, E::DaemonAttached).unwrap();
        assert_eq!(t.next, S::Ready);
        let t = transition(t.next, E::WindowCloseRequested).unwrap();
        assert_eq!(t.next, S::Background);
        assert_eq!(t.daemon, DaemonEffect::None);
        assert_eq!(
            transition(t.next, E::WindowReopened).unwrap().next,
            S::Ready
        );
    }

    #[test]
    fn missing_daemon_detaches_instead_of_failing() {
        let t = transition(S::Connecting, E::DaemonUnavailable).unwrap();
        assert_eq!(t.next, S::Detached);
        assert_eq!(
            transition(S::Detached, E::BeginConnect).unwrap().next,
            S::Connecting
        );
    }

    #[test]
    fn close_and_quit_never_request_a_daemon_effect() {
        for s in ALL {
            for e in [E::WindowCloseRequested, E::QuitUiRequested] {
                if let Ok(t) = transition(s, e) {
                    assert_eq!(
                        t.daemon,
                        DaemonEffect::None,
                        "{s:?} + {e:?} touched the daemon"
                    );
                }
            }
        }
    }

    #[test]
    fn only_confirmed_stop_requests_drain() {
        for s in ALL {
            assert_eq!(
                transition(s, E::StopDaemonRequested { confirmed: false }),
                Err(LifecycleError::ConfirmationRequired)
            );
        }
        let t = transition(S::Ready, E::StopDaemonRequested { confirmed: true }).unwrap();
        assert_eq!(t.next, S::DaemonDraining);
        assert_eq!(t.daemon, DaemonEffect::RequestDrain);
        let t = transition(t.next, E::DaemonDrained).unwrap();
        assert_eq!(t.next, S::DaemonStopping);
        assert_eq!(
            transition(t.next, E::DaemonStopped).unwrap().next,
            S::Detached
        );
    }

    #[test]
    fn losing_the_daemon_detaches_without_a_daemon_effect() {
        for s in [S::Ready, S::Background, S::Connecting] {
            let t = transition(s, E::DaemonLost).unwrap();
            assert_eq!(t.next, S::Detached);
            assert_eq!(t.daemon, DaemonEffect::None);
        }
        // A drain in progress is completed by DaemonDrained, not "lost".
        assert!(transition(S::DaemonDraining, E::DaemonLost).is_err());
    }

    #[test]
    fn cannot_stop_a_daemon_we_are_not_attached_to() {
        assert!(matches!(
            transition(S::Detached, E::StopDaemonRequested { confirmed: true }),
            Err(LifecycleError::Invalid { .. })
        ));
    }

    #[test]
    fn quit_is_refused_mid_stop_so_the_stop_can_report_honestly() {
        assert!(transition(S::DaemonStopping, E::QuitUiRequested).is_err());
        assert_eq!(
            transition(S::DaemonDraining, E::QuitUiRequested)
                .unwrap()
                .next,
            S::Closing
        );
    }

    #[test]
    fn serializes_snake_case() {
        assert_eq!(
            serde_json::to_string(&S::DaemonDraining).unwrap(),
            "\"daemon_draining\""
        );
        assert_eq!(
            serde_json::from_str::<CloseBehavior>("\"destroy\"").unwrap(),
            CloseBehavior::Destroy
        );
    }
}
