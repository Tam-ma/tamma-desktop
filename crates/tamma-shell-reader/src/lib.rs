//! `tamma-shell-reader`: the desktop's own reading of an agent's shell call, for the Tamma SaaS
//! (contract `tamma-shell-reader/1`, schema in `contract/tamma-shell-reader-1.schema.json`).
//!
//! It answers three questions about one `Bash` call, with the same code the desktop runs:
//!
//! - `read`: the action map's classification ([`tamma_decide::matrix`]), part by part, and the
//!   kind of ask the Orchestrator's router makes of it ([`tamma_decide::orchestrator::route`]).
//! - `judge_prompt`: the #587 judge's prompt for a call the rules could not read, or why the
//!   model is not shown it ([`tamma_decide::orchestrator::judge::prompt`]).
//! - `judge_reply`: the engine's reading of the model's reply
//!   ([`tamma_decide::orchestrator::judge::map_reply`]).
//!
//! The SaaS runs the reader beside its API, never on the runner, so the reader never looks at
//! this computer: [`prepare`] takes the classifier offline ([`tamma_decide::matrix::host_disk`])
//! before the first request. Paths resolve as written against the request's `context`, and a
//! rule that needs a fact only the runner's disk could give takes its fail-closed branch.
//!
//! Answers carry names and codes only: action ids, levels, program names, closed reason codes.
//! Never a path, host, file content or environment value.
#![forbid(unsafe_code)]

mod policy;
mod protocol;

pub use protocol::{answer, oversize_answer, ready_line, MAX_ID_CHARS, MAX_LINE_BYTES};
pub use protocol::{MAX_PROMPT_BYTES, MAX_REPLY_BYTES, PROTOCOL};

/// Takes the classifier offline for the rest of the process and loads the action map and the
/// command map, so the first request pays no start-up cost.
pub fn prepare() {
    tamma_decide::matrix::host_disk::go_offline();
    let _ = tamma_decide::matrix::shipped_matrix();
    let _ = tamma_decide::matrix::CommandMap::builtin_ref();
}
