//! Driver implementations: official harness adapters and the deterministic scripted shim.

pub mod claude;
pub mod harness;
pub mod scripted;

pub use claude::{ClaudeDriver, ClaudeTransport, SessionLimits, BRIDGE_PROTOCOL_VERSION};
pub use harness::{HarnessDriver, HarnessSpec, OfficialDriverFactory};
pub use scripted::{Counters, RedeemMode, ScriptedAccount, ScriptedDriver, ScriptedFactory};
