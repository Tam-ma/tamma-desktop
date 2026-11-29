//! Driver implementations: official harness adapters, direct HTTP API adapters and the
//! deterministic scripted shim.
//!
//! * [`claude`] — Claude Code dual transport (`stream-json` / Agent SDK bridge).
//! * [`http_api`] — direct streaming HTTP adapters for the Anthropic, OpenAI, OpenRouter, Ollama
//!   and LM Studio APIs (Wave 13C).
//! * [`extra_harnesses`] — OpenCode, Pi, Cursor CLI and Gemini CLI peer adapters (Wave 13C).
//! * [`harness`] — quiet health probes, legacy single-shot parsers and [`OfficialDriverFactory`].
//! * [`scripted`] — deterministic shim for tests and simulations.

pub mod claude;
pub mod extra_harnesses;
pub mod harness;
pub mod http_api;
pub mod scripted;

pub use claude::{ClaudeDriver, ClaudeTransport, SessionLimits, BRIDGE_PROTOCOL_VERSION};
pub use extra_harnesses::{
    ExtraHarness, ExtraHarnessDriver, PeerConnector, PeerControl, PeerIo, PeerLaunch,
    ProcessConnector,
};
pub use harness::{HarnessDriver, HarnessSpec, OfficialDriverFactory};
pub use http_api::{HttpApi, HttpApiDriver, HttpLimits, OpenAiMode};
pub use scripted::{Counters, RedeemMode, ScriptedAccount, ScriptedDriver, ScriptedFactory};
