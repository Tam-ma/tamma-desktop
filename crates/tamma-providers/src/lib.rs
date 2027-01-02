//! `tamma-providers` — multi-account provider subscriptions, drivers, quota tracking and
//! automatic failover (Epic D3).
//!
//! * [`ids`] / [`registry`] — immutable account slugs decoupled from driver kinds, tombstones,
//!   CAS generations (D3-1).
//! * [`profiles`] / [`launch_env`] — private `TAMMA_HOME/providers/<id>/` profiles, the
//!   instance-scoped credential vault, and empty-environment launch contexts that never fall
//!   back to ambient credentials (D3-1).
//! * [`lease`] — single-owner attempt fencing and immutable binary version leases (D3-1, D3-4).
//! * [`driver`] / [`drivers`] — the `ProviderDriver` contract, normalized error taxonomy,
//!   streaming turn events, approvals, steering and cancellation, official-harness adapters
//!   (including the dual-transport Claude Code adapter) and the deterministic scripted shim
//!   (D3-2, Wave 13A).
//! * [`mcp_config`] — isolated per-session MCP config files (e.g. injecting `tamma mcp`).
//! * [`usage`] / [`credits`] — 3-tier usage windows, freshness, probe scheduling and idempotent
//!   reset-credit redemption (D3-3).
//! * [`chains`] — ordered chains, compatible model tiers, switching policies and explainable
//!   eligibility (D3-4).
//! * [`handoff`] — canonical lineage, native thread coverage and `ContextHandoff` (D3-5).
//! * [`cost`] — fixed-point ledger buckets, budgets and hard spend admission (D3-6).
//! * [`probers`] — quiet Tier-1 quota probe parsers (OpenRouter, Ollama, Codex, ACP, header
//!   rollups) shared by the drivers (Wave 13D).
//! * [`setup`] — guided setup reports, quiet sign-in status and official interactive login
//!   sessions (Wave 13D).
//! * [`turns`] — the per-daemon `ActiveTurnRegistry`: non-blocking streaming turns, buffered
//!   cursor-paged events, steering, cancellation and interactive approvals (Wave 13D).
//! * [`pricing`] / [`turn_usage`] / [`session_usage`] — the shipped API price table, per-turn
//!   usage and equivalent-cost records (`COST.TURN.RECORDED`) and their totals, and usage read
//!   from a tool's own session log when its protocol reports none.
//! * [`roles`] — the kinds of work (roles) and their ranked accounts, and how independent a
//!   reviewer is from the author.
//! * [`hub`] — the coordinator tying it together and emitting `PROVIDER.*` DCB events.
#![cfg_attr(test, allow(clippy::disallowed_types))]
#![deny(unsafe_code)]

mod account_folder;
pub mod account_history;
mod acp_catalog;
pub mod antigravity_usage;
pub mod approvals;
pub mod canonical_model;
pub mod chains;
pub mod cli_install;
pub mod clock;
mod codex_overlay;
mod continuation;
pub mod cost;
pub mod credits;
pub mod detect;
pub mod direct_install;
pub mod driver;
pub mod drivers;
mod env_access;
pub mod env_secrets;
pub mod error;
pub mod events;
pub mod handoff;
pub mod health;
pub mod hub;
pub mod ids;
pub mod launch_env;
pub mod lease;
pub mod limits;
pub mod local_service;
pub mod mcp_client;
pub mod mcp_config;
pub mod mcp_visibility;
pub mod model_kinds;
pub mod orchestrator_judge;
pub mod orchestrator_route;
pub mod outside_effects;
pub mod own_scope;
mod persist;
pub mod plan_sources;
pub mod pre_start;
pub mod pricing;
pub mod probers;
pub mod process_tree;
pub mod profiles;
pub mod project_checks;
pub mod project_claude;
mod record_command;
mod record_text;
pub mod registry;
pub mod roles;
pub mod run_ports;
pub mod sandbox;
pub mod session_usage;
pub mod setup;
pub mod shell_git_guard;
mod shell_reach;
pub mod shell_tally;
pub mod sign_ins;
pub mod suggestions;
pub mod tool_actions;
pub mod tool_allowlist;
pub mod turn_usage;
pub mod turns;
pub mod usage;
#[cfg(windows)]
pub mod volume_space;
pub mod widget_snapshot;
#[cfg(windows)]
mod win_elevation;

pub use error::HubError;
pub use events::{EventSink, ProviderEvent};
pub use hub::{AmbientEnv, HubConfig, ProviderHub};
pub use ids::{Billing, DriverKind, ProviderInstanceId};
