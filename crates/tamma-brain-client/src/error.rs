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

/// Stable code when a cell refused an automatic answer (`400 approval_requires_user`): the wait
/// stays open there, and only the person may answer it.
pub const APPROVAL_REQUIRES_USER: &str = "BRAIN.APPROVAL_REQUIRES_USER";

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
            e if e.is_approval_requires_user() => APPROVAL_REQUIRES_USER.to_owned(),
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
        }
    }

    /// Whether a cell refused an answer because only the person may give it: `400` with the
    /// cell's code `approval_requires_user` (or `accept_requires_user`, the issue cycle's final
    /// acceptance) as the message, as `bad request: approval_requires_user`. The cell keeps the
    /// wait open.
    pub fn is_approval_requires_user(&self) -> bool {
        let BrainClientError::Api {
            status: 400,
            code: None | Some(ErrorCode::BadRequest),
            message,
            ..
        } = self
        else {
            return false;
        };
        let code = message.trim();
        let code = code.rsplit(": ").next().unwrap_or(code);
        matches!(code, "approval_requires_user" | "accept_requires_user")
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

    /// The bytes a cell sends (Lite, and Full through the gateway): the top-level code is the
    /// generic `bad_request`; the refusal is named at the end of the message.
    #[test]
    fn a_cells_refusal_body_on_the_wire_is_approval_requires_user() {
        for body in [
            br#"{"code":"bad_request","message":"bad request: approval_requires_user"}"#.as_slice(),
            br#"{"code":"bad_request","message":"bad request: accept_requires_user"}"#.as_slice(),
        ] {
            let e = crate::client::api_error(400, body);
            assert!(e.is_approval_requires_user());
            assert_eq!(e.stable_code(), APPROVAL_REQUIRES_USER);
        }
        let other = crate::client::api_error(
            400,
            br#"{"code":"bad_request","message":"bad request: invalid_choice"}"#,
        );
        assert!(!other.is_approval_requires_user());
        assert_ne!(other.stable_code(), APPROVAL_REQUIRES_USER);
    }

    #[test]
    fn only_a_400_naming_a_person_answer_is_approval_requires_user() {
        let api = |status: u16, code: Option<ErrorCode>, message: &str| BrainClientError::Api {
            status,
            code,
            message: message.into(),
            retry_after_ms: None,
        };
        for refused in [
            api(
                400,
                Some(ErrorCode::BadRequest),
                "bad request: approval_requires_user",
            ),
            api(400, None, "approval_requires_user"),
            api(
                400,
                Some(ErrorCode::BadRequest),
                "bad request: accept_requires_user",
            ),
        ] {
            assert!(refused.is_approval_requires_user());
            assert_eq!(refused.stable_code(), APPROVAL_REQUIRES_USER);
        }
        for other in [
            api(400, Some(ErrorCode::BadRequest), "bad request: respond"),
            api(
                409,
                Some(ErrorCode::Conflict),
                "bad request: approval_requires_user",
            ),
            api(
                400,
                Some(ErrorCode::InvalidReasonCode),
                "approval_requires_user",
            ),
            BrainClientError::Invalid("approval_requires_user".into()),
        ] {
            assert!(!other.is_approval_requires_user());
            assert_ne!(other.stable_code(), APPROVAL_REQUIRES_USER);
        }
    }
}
