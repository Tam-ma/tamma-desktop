//! Driver implementations: official harness adapters and the deterministic scripted shim.

pub mod acp;
pub mod claude;
pub mod codex;
pub mod harness;
pub mod scripted;

pub use acp::AcpDriver;
pub use claude::{ClaudeDriver, ClaudeTransport, SessionLimits, BRIDGE_PROTOCOL_VERSION};
pub use codex::{
    CodexDriver, CodexTransport, ProcessLauncher, RpcChannel, RpcLaunch, RpcLauncher, RpcLimits,
    RpcProcess,
};
pub use harness::{HarnessDriver, HarnessSpec, OfficialDriverFactory};
pub use scripted::{Counters, RedeemMode, ScriptedAccount, ScriptedDriver, ScriptedFactory};
