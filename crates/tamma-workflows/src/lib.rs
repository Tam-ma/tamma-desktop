//! `tamma-workflows` — Epic D4: typed work documents, the universal document lifecycle, the
//! ADL workflow catalog, the resident orchestrator, autonomy governance and the at-most-once
//! schedule ledger.
//!
//! | Story | Module |
//! |---|---|
//! | D4-1 document registry, validators, lineage, persistence | [`documents`], [`docs`], [`canonical`] |
//! | D4-2 lifecycle engine and durable bookmarks | [`lifecycle`], [`tasks`] |
//! | D4-3 ADL catalog, worktree TDD, governed effects | [`engine`] |
//! | D4-4 resident orchestrator and governed toolset | [`orc`] |
//! | D4-5 autonomy dial, Action Catalog, Task View | [`governance`], [`policy`], [`tasks`] |
//! | D4-6 schedule ledger | [`schedule`] |
//! | Automation tutorial (nothing runs by itself until it is finished) | [`tutorial`] |
//!
//! [`Workflows`] is the single service object the daemon owns. Every domain write commits with
//! its DCB events in one SQLite transaction (the outbox in [`events`]); the daemon drains the
//! outbox into `tamma-store`.
#![cfg_attr(test, allow(clippy::disallowed_types))]

pub mod approval_memory;
pub mod asked;
pub mod blocks_v1;
pub mod brain_tools;
pub mod canonical;
mod check_pin;
pub mod cloud_inputs;
pub mod cloud_tests;
pub mod completion;
pub mod db;
pub mod decision;
pub mod deferred_issue;
pub mod deps;
pub mod design_budget;
pub(crate) mod design_snapshot;
pub mod design_tools;
pub mod devruns;
pub mod docs;
pub mod documents;
pub(crate) mod done_gates;
pub mod engine;
pub mod error;
pub mod escalation;
pub mod events;
pub mod evidence;
pub(crate) mod exact_proof;
pub(crate) mod expected_literal;
pub mod fast_path;
pub mod flow_catalog;
pub mod flow_store;
pub mod flow_tooling;
pub mod from_labels;
pub mod git_commit_push;
pub mod governance;
pub mod governance_labels;
pub mod handoff;
pub(crate) mod held_record;
pub mod hook_commands;
pub mod inputs;
pub mod install_hosts;
pub mod intake;
pub mod issue_sources;
pub mod issues;
pub mod lifecycle;
pub mod local_catalog;
pub mod machine;
pub mod net_hosts;
pub mod open_points;
pub mod orc;
pub mod orch_tools;
pub mod person_refusals;
pub mod policy;
pub mod ports;
pub mod processes;
pub mod prompt_wait;
pub mod proofs;
pub mod provider_health;
pub mod read_only_watch;
pub(crate) mod remote_cancel;
pub mod repo_confirm;
pub mod repo_files;
pub mod repo_hygiene;
pub mod requirements;
mod review_history;
pub mod review_progress;
pub mod role_prompts;
pub mod schedule;
pub mod service;
pub mod shared_flows;
pub mod skills;
pub mod spec_docs;
pub mod stage_prompts;
pub mod status_answer;
pub mod status_fix_stale;
pub mod step_result;
pub mod tasks;
pub mod test_command;
pub mod tool_checks;
pub mod tools;
pub mod triage_markers;
pub mod tutorial;
pub(crate) mod ux_design;
mod ux_markup;
pub mod visual_verify;
pub mod watch;
pub mod worktree_flow;

pub use error::{Result, WorkflowError};
pub use events::{null_sink, store_sink, EventSink, WorkflowEvent};
pub use evidence::EndedRuns;
/// Whether a principal is Tamma itself, a schedule or an agent rather than the person.
pub use requirements::driver::is_agent_principal;
pub use service::{
    DelayedKicker, Faults, Kicker, Limits, Ports, Workflows, WorkflowsConfig, WorktreeWorkflowLink,
    FAULT_POINTS,
};
