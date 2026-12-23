//! Typed client errors that preserve the Brain's structured `ErrorCode` and HTTP status.

use crate::protocol::ErrorCode;

/// Stable code for the local Free-mode refusal (identical to the server's entitlement code, so
/// callers handle "Tamma AI is off" and "the seat is not entitled" with one branch).
pub const ENTITLEMENT_REQUIRED: &str = "ENTITLEMENT.TAMMA_AI_REQUIRED";

/// Stable code for an action refused because this app uses another computer's sign-in
/// (`TAMMA_BORROWED_SEAT=1`).
pub const BORROWED_SEAT: &str = "BRAIN.BORROWED_SEAT";

/// Stable code for a locked or unavailable OS keychain (the seat sign-in and the device key
/// live only there).
pub const KEYCHAIN_UNAVAILABLE: &str = "BRAIN.KEYCHAIN_UNAVAILABLE";

/// Stable code when the Brain gateway holds back a workflow (`WORKFLOW.NOT_AVAILABLE`).
pub const WORKFLOW_NOT_AVAILABLE: &str = "WORKFLOW.NOT_AVAILABLE";

/// Plain message shown when a requested workflow is held back (`WORKFLOW.NOT_AVAILABLE`).
pub const WORKFLOW_NOT_AVAILABLE_MESSAGE: &str = "This flow is not available yet.";

/// Stable code when a Brain cell refuses a start because this Desktop lacks a required capability
/// (matches [`ErrorCode::ClientUpdateRequired::stable`]).
pub const CLIENT_UPDATE_REQUIRED: &str = "BRAIN.CLIENT_UPDATE_REQUIRED";

/// Stable code when the Brain gateway refuses a start with HTTP 426 (`PROTOCOL.UPDATE_REQUIRED`).
pub const PROTOCOL_UPDATE_REQUIRED: &str = "PROTOCOL.UPDATE_REQUIRED";

/// Plain message shown when a workflow needs a newer version of Tamma Desktop.
pub const CLIENT_UPDATE_REQUIRED_MESSAGE: &str =
    "Tamma needs an update to run this workflow. Update Tamma and try again.";

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum BrainClientError {
    /// Tamma AI is OFF locally: refused before any network I/O.
    #[error("Tamma AI is off: remote workflows need Tamma AI (Free mode runs the Basic Local Orchestrator)")]
    TammaAiDisabled,
    #[error("not signed in to Tamma Desktop: use Sign in (Preferences → Tamma AI) or run `tamma ai login`")]
    NotSignedIn,
    #[error("this device is not registered with Tamma AI: run `tamma ai device register`")]
    DeviceNotRegistered,
    #[error("Review and accept the Tamma AI data notice in Tamma Desktop before connecting this computer.")]
    ConsentRequired,
    /// A structured error response from the Brain.
    #[error("Tamma AI Brain refused the request ({status}): {message}")]
    Api {
        status: u16,
        code: Option<ErrorCode>,
        message: String,
        retry_after_ms: Option<u64>,
    },
    #[error("could not reach the Tamma AI Brain: {0}")]
    Transport(String),
    /// A sign-in refresh was sent but its answer was lost (timeout, dropped connection, a
    /// response that couldn't be read): the portal may have used up the refresh value, so it
    /// is never sent again.
    #[error("the Tamma Desktop sign-in service's answer was lost: {0}")]
    OutcomeUnknown(String),
    #[error("invalid Brain URL: {0}")]
    InvalidUrl(String),
    #[error("invalid input: {0}")]
    Invalid(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("unexpected Brain response: {0}")]
    Protocol(String),
    #[error("local Tamma AI state: {0}")]
    Local(String),
    #[error(
        "Choose a provider account that can enforce this step’s allowed tools and turn limit."
    )]
    RestrictionsUnenforced,
    #[error("Choose a project folder before running this Tamma AI step.")]
    NoWorkspace,
    /// A sub-workflow's question was not answered in time. The child has no final token to
    /// prove completion with, so it fails instead of reporting a halt.
    #[error("nobody answered a sub-workflow's question before it expired")]
    WaitExpired,
    #[error("cancelled")]
    Cancelled,
    /// A step did not run because Tamma is stopping (the machine-load gate closed): the run
    /// is left `interrupted`, as at a hard stop, never as a person's cancel.
    #[error("Tamma is stopping")]
    Stopping,
    /// This app runs on a copy of another computer's sign-in (`TAMMA_BORROWED_SEAT=1`):
    /// actions that would change that computer's sign-in or device are refused before any
    /// network I/O or local change.
    #[error("This app is using another computer's Tamma AI sign-in, so it can't sign in, sign out, unlink or disconnect GitHub.")]
    BorrowedSeat,
    /// The OS keychain, the only place the seat sign-in and the device key are kept, is
    /// locked or unavailable. Nothing is written to a file instead.
    #[error("the OS keychain is locked or unavailable: Tamma AI keeps its sign-in and device key only there; unlock it and try again")]
    KeychainUnavailable,
    /// A run started before Tamma kept its `for_each` lists reached its first `for_each`
    /// stage: it cannot tell which list is the right one, so it ends instead of guessing.
    #[error("This work started before Tamma was updated, so it cannot go on. Start it again.")]
    StartedBeforeUpdate,
}

impl BrainClientError {
    /// Stable machine code (`ENTITLEMENT.TAMMA_AI_REQUIRED`, `WORKFLOW.VERSION_RETIRED`,
    /// `CELL.UNAVAILABLE`, `BRAIN.UNAUTHORIZED`, …).
    pub fn stable_code(&self) -> String {
        match self {
            BrainClientError::TammaAiDisabled => ENTITLEMENT_REQUIRED.to_owned(),
            BrainClientError::ConsentRequired => "BRAIN.CONSENT_REQUIRED".to_owned(),
            BrainClientError::NotSignedIn => "BRAIN.NOT_SIGNED_IN".to_owned(),
            BrainClientError::DeviceNotRegistered => "BRAIN.DEVICE_NOT_REGISTERED".to_owned(),
            BrainClientError::Api { code: Some(c), .. } => c.stable(),
            BrainClientError::Api { status, .. } => match status {
                401 => "BRAIN.UNAUTHORIZED".to_owned(),
                403 => "BRAIN.FORBIDDEN".to_owned(),
                426 => PROTOCOL_UPDATE_REQUIRED.to_owned(),
                429 => "BRAIN.RATE_LIMITED".to_owned(),
                _ => "BRAIN.HTTP_ERROR".to_owned(),
            },
            BrainClientError::Transport(_) => "BRAIN.UNREACHABLE".to_owned(),
            BrainClientError::OutcomeUnknown(_) => "BRAIN.OUTCOME_UNKNOWN".to_owned(),
            BrainClientError::InvalidUrl(_) => "BRAIN.INVALID_URL".to_owned(),
            BrainClientError::Invalid(_) => "BRAIN.INVALID_INPUT".to_owned(),
            BrainClientError::NotFound(_) => "BRAIN.NOT_FOUND".to_owned(),
            BrainClientError::Protocol(_) => "BRAIN.PROTOCOL".to_owned(),
            BrainClientError::Local(_) => "BRAIN.LOCAL_STATE".to_owned(),
            BrainClientError::RestrictionsUnenforced => "BRAIN.RESTRICTIONS_UNENFORCED".to_owned(),
            BrainClientError::NoWorkspace => "BRAIN.NO_WORKSPACE".to_owned(),
            BrainClientError::WaitExpired => "BRAIN.WAIT_EXPIRED".to_owned(),
            BrainClientError::Cancelled => "BRAIN.CANCELLED".to_owned(),
            BrainClientError::Stopping => "BRAIN.STOPPING".to_owned(),
            BrainClientError::BorrowedSeat => BORROWED_SEAT.to_owned(),
            BrainClientError::KeychainUnavailable => KEYCHAIN_UNAVAILABLE.to_owned(),
            BrainClientError::StartedBeforeUpdate => "BRAIN.STARTED_BEFORE_UPDATE".to_owned(),
        }
    }

    /// Whether the Brain refused the request because this app needs updating (HTTP 426
    /// `PROTOCOL.UPDATE_REQUIRED`, or cell HTTP 422 `client_update_required`).
    pub fn is_update_required(&self) -> bool {
        matches!(
            self,
            BrainClientError::Api {
                code: Some(ErrorCode::ClientUpdateRequired | ErrorCode::ProtocolUpdateRequired),
                ..
            } | BrainClientError::Api { status: 426, .. }
        )
    }

    /// The server's `ErrorCode`, when the Brain answered with one (Free mode maps to the
    /// entitlement code too).
    pub fn code(&self) -> Option<ErrorCode> {
        match self {
            BrainClientError::Api { code, .. } => *code,
            BrainClientError::TammaAiDisabled => Some(ErrorCode::EntitlementTammaAiRequired),
            _ => None,
        }
    }

    pub fn http_status(&self) -> Option<u16> {
        match self {
            BrainClientError::Api { status, .. } => Some(*status),
            _ => None,
        }
    }

    pub fn retry_after_ms(&self) -> Option<u64> {
        match self {
            BrainClientError::Api { retry_after_ms, .. } => *retry_after_ms,
            _ => None,
        }
    }

    /// Worth retrying after a pause (cell offline, 503 recovery, rate limit, transport blip).
    pub fn is_transient(&self) -> bool {
        matches!(self, BrainClientError::Transport(_))
            || matches!(self.http_status(), Some(503))
            || matches!(
                self.code(),
                Some(ErrorCode::CellUnavailable)
                    | Some(ErrorCode::RateLimited)
                    | Some(ErrorCode::Unavailable)
            )
    }

    /// The cell could not answer now but may later: it could not be reached, was busy (429), or
    /// failed on its side (5xx). Any other refusal (a 4xx) is its answer, and asking again gives
    /// the same one.
    pub(crate) fn cell_may_answer_later(&self) -> bool {
        matches!(
            self,
            BrainClientError::Transport(_) | BrainClientError::OutcomeUnknown(_)
        ) || matches!(self.http_status(), Some(429 | 500..=599))
            || self.is_transient()
    }

    /// Only this computer can put it right, and asking again once it has is worth it: Tamma AI
    /// turned off, signed out, the data notice not accepted, the device not registered, the
    /// keychain locked, or the seat's own sign-in refused (`401 unauthorized`). Anything else
    /// the cell said is its answer.
    pub(crate) fn this_computer_can_fix(&self) -> bool {
        matches!(
            self,
            BrainClientError::TammaAiDisabled
                | BrainClientError::NotSignedIn
                | BrainClientError::ConsentRequired
                | BrainClientError::DeviceNotRegistered
                | BrainClientError::KeychainUnavailable
        ) || (self.http_status() == Some(401) && self.code() == Some(ErrorCode::Unauthorized))
    }

    /// A refusal that is the cell's own answer for good: a structured answer of the cell's that
    /// it may not answer otherwise later and that this computer cannot put right. Anything
    /// that failed here (a cancel, a stop, the local store, an answer that cannot be read) is
    /// not.
    pub(crate) fn cells_answer_for_good(&self) -> bool {
        matches!(self, BrainClientError::Api { .. })
            && !self.cell_may_answer_later()
            && !self.this_computer_can_fix()
    }

    /// A try that failed on this computer, before or after the cell was asked (its local state,
    /// its input, its Brain URL): not the cell's answer, and nothing the person can put right.
    pub(crate) fn failed_here(&self) -> bool {
        matches!(
            self,
            BrainClientError::Local(_)
                | BrainClientError::Invalid(_)
                | BrainClientError::InvalidUrl(_)
        )
    }

    /// The seat is not (or no longer) authorized: bearer rejected or device revoked.
    pub fn is_unauthorized(&self) -> bool {
        matches!(self.http_status(), Some(401))
    }

    /// True when the gateway/cell rejected a stale bookmark token (either typed
    /// `ErrorCode::StaleBookmark` or `ErrorCode::Conflict` with message containing
    /// `"stale_bookmark"` per `tamma-brain` #85).
    pub fn is_stale_bookmark(&self) -> bool {
        matches!(
            self,
            BrainClientError::Api {
                code: Some(ErrorCode::StaleBookmark),
                ..
            }
        ) || matches!(
            self,
            BrainClientError::Api {
                code: Some(ErrorCode::Conflict),
                message,
                ..
            } if message.contains("stale_bookmark")
        )
    }

    /// The Brain cell explicitly reported the run is missing (purged under retention or unknown).
    ///
    /// Requires structured `ErrorCode::NotFound` so proxy/undeployed-route 404s never drop
    /// markers. Expired step tokens (`RunTokenExpired`, HTTP 401 from the gateway) and transient
    /// outages (`CellUnavailable`, `RateLimited`, `Transport`) return `false` because the cell
    /// may still hold the run.
    pub fn is_run_missing(&self) -> bool {
        matches!(
            self,
            BrainClientError::Api {
                code: Some(ErrorCode::NotFound | ErrorCode::UnknownInstance),
                ..
            }
        )
    }
}

impl From<rusqlite::Error> for BrainClientError {
    fn from(e: rusqlite::Error) -> Self {
        BrainClientError::Local(e.to_string())
    }
}

impl From<std::io::Error> for BrainClientError {
    fn from(e: std::io::Error) -> Self {
        BrainClientError::Local(e.to_string())
    }
}

pub type BrainResult<T> = Result<T, BrainClientError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_required_codes_match_protocol_and_426() {
        assert_eq!(
            ErrorCode::ClientUpdateRequired.stable(),
            CLIENT_UPDATE_REQUIRED
        );
        assert_eq!(
            ErrorCode::ProtocolUpdateRequired.stable(),
            PROTOCOL_UPDATE_REQUIRED
        );

        let cell_422 = BrainClientError::Api {
            status: 422,
            code: Some(ErrorCode::ClientUpdateRequired),
            message: "raw server detail".into(),
            retry_after_ms: None,
        };
        assert!(cell_422.is_update_required());
        assert_eq!(cell_422.stable_code(), CLIENT_UPDATE_REQUIRED);

        let gw_426_typed = BrainClientError::Api {
            status: 426,
            code: Some(ErrorCode::ProtocolUpdateRequired),
            message: "raw server detail".into(),
            retry_after_ms: None,
        };
        assert!(gw_426_typed.is_update_required());
        assert_eq!(gw_426_typed.stable_code(), PROTOCOL_UPDATE_REQUIRED);

        let gw_426_untyped = BrainClientError::Api {
            status: 426,
            code: None,
            message: "Upgrade Required".into(),
            retry_after_ms: None,
        };
        assert!(gw_426_untyped.is_update_required());
        assert_eq!(gw_426_untyped.stable_code(), PROTOCOL_UPDATE_REQUIRED);
    }

    fn api(status: u16, code: Option<ErrorCode>) -> BrainClientError {
        BrainClientError::Api {
            status,
            code,
            message: String::new(),
            retry_after_ms: None,
        }
    }

    /// Only a structured refusal of the cell's that asking again would repeat is its answer
    /// for good; a cancel, a stop, this computer's own failures and an unreadable answer are
    /// not, and neither is a refusal the cell may lift or this computer can put right.
    #[test]
    fn only_the_cells_own_lasting_refusal_is_its_answer_for_good() {
        for answer in [
            api(400, Some(ErrorCode::BadRequest)),
            api(403, Some(ErrorCode::Forbidden)),
            api(422, None),
        ] {
            assert!(answer.cells_answer_for_good(), "{}", answer.stable_code());
        }
        for not in [
            BrainClientError::Cancelled,
            BrainClientError::Stopping,
            BrainClientError::Local(String::new()),
            BrainClientError::Invalid(String::new()),
            BrainClientError::InvalidUrl(String::new()),
            BrainClientError::Protocol(String::new()),
            BrainClientError::Transport(String::new()),
            BrainClientError::NotSignedIn,
            api(401, Some(ErrorCode::Unauthorized)),
            api(429, None),
            api(503, Some(ErrorCode::Unavailable)),
        ] {
            assert!(!not.cells_answer_for_good(), "{}", not.stable_code());
        }
    }

    /// What failed on this computer: its store, its input, its Brain URL; nothing else.
    #[test]
    fn a_failure_here_is_this_computers_state_input_or_url() {
        for here in [
            BrainClientError::Local(String::new()),
            BrainClientError::Invalid(String::new()),
            BrainClientError::InvalidUrl(String::new()),
        ] {
            assert!(here.failed_here(), "{}", here.stable_code());
        }
        for not in [
            BrainClientError::Cancelled,
            BrainClientError::Protocol(String::new()),
            BrainClientError::Transport(String::new()),
            api(403, Some(ErrorCode::Forbidden)),
        ] {
            assert!(!not.failed_here(), "{}", not.stable_code());
        }
    }
}
