//! Foundation for the `blocks.v1` (version 4.0) workflow contract — Piece 1, PR 1 (guarantees 1–5).
//!
//! `SUPPORTED_BLOCKS_V1_PIECE` remains `0` until all four PRs of piece 1 are merged; no
//! `blocks.v1` flow can start while it is `0`.

pub mod approvals;
pub mod choice_with_words;
pub mod driver;
pub mod observer;
pub mod one_move;
pub mod open_points;
pub mod open_wish;
pub mod orchestrator_boundary;
pub mod placeholders;
pub mod pre_start;
pub mod project_areas;
pub mod refusals;
pub mod restart_recovery;
pub mod runner;
pub mod safety;
pub mod service_ipc;
pub mod step_progress;
pub mod taken_back;
pub mod validator;
pub mod who_checks;

/// Wire form name for the block-based workflow format.
pub const FORM_NAME: &str = "blocks.v1";

/// Supported contract version for `blocks.v1`.
pub const FORM_VERSION: &str = "4.0";

/// Highest piece of `blocks.v1` supported by this build.
/// Stays `0` until PR 4 of piece 1 is merged so no `blocks.v1` flow starts prematurely.
pub const SUPPORTED_BLOCKS_V1_PIECE: u32 = 0;

/// Plain message returned when a flow uses an unknown form version or a piece not yet built.
pub const UNSUPPORTED_MESSAGE: &str = "This version of Tamma can't do that yet.";
