//! Driver implementations: official harness adapters, direct HTTP API adapters and the
//! deterministic scripted shim.
//!
//! * [`claude`] — Claude Code dual transport (`stream-json` / Agent SDK bridge).
//! * [`codex`] — persistent Codex `app-server` JSON-RPC (with `exec --json` fallback) and the
//!   shared JSON-RPC stdio transport (Wave 13B).
//! * [`acp`] — Agent Client Protocol stdio client for Antigravity and `acpRegistry:*` (Wave 13B).
//! * [`antigravity_errors`] — Antigravity limit errors and the session-log error step.
//! * [`antigravity_layout`] — where the installed `agy` keeps state and sign-in, by version.
//! * [`antigravity_login`] — a separate account's sign-in on `agy` 1.5.22+, with a pasted code.
//! * [`antigravity_skills`] — the allowlist shared from the person's own `~/.gemini`.
//! * [`agy_updates`] — the installed `agy` version, the newest one listed, and `agy update`.
//! * [`http_api`] — direct streaming HTTP adapters for the Anthropic, OpenAI, OpenRouter, Ollama
//!   and LM Studio APIs (Wave 13C).
//! * [`extra_harnesses`] — OpenCode, Pi, Cursor CLI and Gemini CLI peer adapters (Wave 13C).
//! * [`harness`] — quiet health probes, legacy single-shot parsers and [`OfficialDriverFactory`].
//! * [`scripted`] — deterministic shim for tests and simulations.

pub mod acp;
pub mod agy_updates;
pub mod antigravity_errors;
pub mod antigravity_layout;
pub mod antigravity_limits;
pub mod antigravity_login;
pub mod antigravity_skills;
pub mod claude;
mod claude_files;
pub mod codex;
mod codex_git;
mod codex_reads;
pub(crate) mod codex_refuse;
pub mod extra_harnesses;
pub mod harness;
pub mod http_api;
pub mod scripted;

pub use acp::AcpDriver;
pub use claude::{ClaudeDriver, ClaudeTransport, SessionLimits, BRIDGE_PROTOCOL_VERSION};
pub use codex::{
    CodexDriver, CodexTransport, ProcessLauncher, RpcChannel, RpcLaunch, RpcLauncher, RpcLimits,
    RpcProcess,
};
pub use extra_harnesses::{
    ExtraHarness, ExtraHarnessDriver, PeerConnector, PeerControl, PeerIo, PeerLaunch,
    ProcessConnector,
};
pub use harness::{HarnessDriver, HarnessSpec, OfficialDriverFactory};
pub use http_api::{HttpApi, HttpApiDriver, HttpLimits, OpenAiMode};
pub use scripted::{
    Counters, InteractiveTurn, RedeemMode, ScriptedAccount, ScriptedDriver, ScriptedFactory,
    SeenSandbox,
};
