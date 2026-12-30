//! `tamma-brain-client` — the Desktop side of **Tamma AI** (paid mode).
//!
//! Two operating modes:
//! * **Free (`Tamma AI: OFF`, default)** — Basic Local Orchestrator only. Nothing in this crate
//!   opens a network connection; `brain.run.start` fails locally with
//!   `ENTITLEMENT.TAMMA_AI_REQUIRED`.
//! * **Paid (`Tamma AI: ON`)** — [`driver::RemoteRunDriver`] drives server-side playbooks one
//!   compiled step at a time against `tamma-brain`, executing governed `ExactCall`s locally
//!   and recursing into child sub-workflows.
//!
//! Modules:
//! * [`protocol`] — exact v1 wire DTOs.
//! * [`device`] — Ed25519 device identity, DPoP proofs and the stored seat sign-in.
//! * [`seat_vault`] — the OS keychain store for the seat sign-in and the device private key
//!   (never a file).
//! * [`auth_flow`] — one-click browser sign-in (RFC 8628 device flow) and silent seat refresh.
//! * [`engine`] — which engine (full Brain or Lite) a seat's runs use, and its paths.
//! * [`client`] — pooled HTTP/2 client with TLS enforcement and typed errors.
//! * [`store`] — `brain.sqlite` holding opaque run metadata only.
//! * [`scrub`]: credentials and home folders removed from a typed request before it is sent.
//! * [`driver`] — the volatile-directive run loop and the `ExactCallExecutor` port.
//! * [`service`] — the daemon-facing facade.
//! * [`github`] / [`github_app`] — the Tamma Desktop GitHub App: install, repo bindings and
//!   the ids-only event long-poll.
#![cfg_attr(test, allow(clippy::disallowed_types))]

pub mod auth_flow;
pub mod blocks_v1;
pub mod client;
pub mod device;
pub mod devruns;
pub mod driver;
pub mod engine;
pub mod error;
pub mod fill;
pub mod github;
pub mod github_app;
#[cfg(any(test, feature = "mock"))]
pub mod mock;
#[cfg(any(test, feature = "mock"))]
pub mod mock_auth;
#[cfg(any(test, feature = "mock"))]
pub mod mock_issuer;
pub mod oidc;
pub mod protocol;
pub mod requirements;
pub mod scrub;
pub mod seat_refresh;
pub mod seat_vault;
#[cfg(any(test, feature = "mock"))]
pub mod server_steps;
pub mod service;
pub mod step_output;
pub mod store;
pub mod triage;

pub use auth_flow::{
    validate_auth_url, validate_verification_uri, DeviceAuthClient, LoginStatus, LoginView,
    SeatAuth, AUTH_URL_ENV, DEFAULT_AUTH_URL,
};
pub use client::{validate_brain_url, CatalogFetch, HttpSettings, RemoteWorkflowBrain};
pub use device::{DeviceIdentity, SeatSession, SessionStore};
pub use driver::{
    build_receipt, derive_action_outcome, parse_for_each_targets, ApprovedWaitBinding, Artifact,
    CallOutcome, CallStatus, ChildRun, ChildStepResult, ExactCallExecutor, ForEachTarget,
    ForEachTargetSource, HumanAnswer, HumanWaits, PendingHuman, RemoteRunDriver, RetryPolicy,
    RunOutcome, SavedRow, SeatReviewOutcome, StepContext, WaitPlanEvidence, STOPPING,
};
pub use engine::{token_engine, Engine, Route};
pub use error::{
    BrainClientError, BrainResult, BORROWED_SEAT, ENTITLEMENT_REQUIRED, KEYCHAIN_UNAVAILABLE,
};
pub use fill::{FillError, LocalStageOutput};
pub use github_app::{GithubApp, GithubAppConfig, GithubHost, LocalRepo};
pub use oidc::{IssuerVault, MemoryVault, NoVault};
pub use protocol::{
    ReportValue, WorkflowCatalogEntry, WorkflowCatalogResponse, WorkflowCatalogTier,
};
pub use seat_vault::{MemorySeatVault, NoSeatVault, SeatVault};
pub use service::{
    borrowed_seat_value, BrainConfig, BrainService, ConfigureParams, EnrollTestSeatParams,
    LoginIdParams, LoginStartParams, RegisterParams, RevokeParams, RunEventsParams, RunIdParams,
    RunListParams, RunPendingParams, RunRespondParams, RunStartParams, SetSessionParams,
    BORROWED_SEAT_ENV, BRAIN_URL_ENV, MODE_FREE, MODE_PAID,
};
pub use store::{BrainSettings, BrainStore, CachedCatalog, RunRecord, DEFAULT_BRAIN_URL};
pub use triage::{
    build_desktop_triage_receipt, is_desktop_triage_stage, sanitize_desktop_triage_issue,
    sanitize_desktop_triage_receipt, sanitize_desktop_triage_receipt_json, CellRunPresence,
    TriageReceipt, DESKTOP_TRIAGE_WORKFLOW_ID,
};

#[cfg(test)]
#[path = "../tests/unit/test_locks.rs"]
mod test_locks;
#[cfg(test)]
use test_locks::interrupt_lock_owner;
