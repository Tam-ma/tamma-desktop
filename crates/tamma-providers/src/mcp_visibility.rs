//! Whether the model saw Tamma's own tools (#677): a harness whose own plugin or config hides
//! or strips the `tamma` MCP server's tools runs the turn without them, and says nothing. Tamma
//! never changes the harness's global config; it notices and tells the person instead.
//!
//! Two signals, read off a completed attempt:
//!
//! - What the harness reported loaded ([`crate::driver::SessionInventory`], Claude Code's
//!   `system/init`): `tamma` missing from its MCP servers, reported `disabled`, or connected
//!   with none of its tools among the tools offered to the model.
//! - Tamma's own MCP server: each attempt's `tamma` server gets a one-off
//!   [`HANDSHAKE_ENV`] nonce, and `tamma mcp` reports it to the daemon when the harness asks
//!   for its tool list ([`crate::hub::ProviderHub::note_mcp_handshake`]). A harness that gives
//!   no inventory (OpenCode) and never asked for the list ran the turn without Tamma's tools.
//!
//! A call to one of Tamma's tools proves they were there. Anything unclear is
//! [`Verdict::Unknown`] and changes nothing: no false alarm on a turn without the `tamma`
//! server, a restricted tool set, a server still connecting, or a harness Tamma cannot see into.

use serde::{Deserialize, Serialize};

use crate::driver::SessionInventory;
use crate::ids::DriverKind;

/// The name of Tamma's own MCP server in a turn's servers.
pub const TAMMA_SERVER: &str = "tamma";

/// The environment variable carrying an attempt's handshake nonce to `tamma mcp`.
pub const HANDSHAKE_ENV: &str = "TAMMA_MCP_HANDSHAKE";

/// A missing handshake alone is told only after this many completed turns in a row on the
/// account (one slow or failed report never raises it).
pub const NEVER_LISTED_TURNS: u8 = 2;

/// Whether `name` (a tool the model called) is one of Tamma's own: `mcp__tamma__…` (Claude,
/// Codex), `tamma-mcp-<thread>_…` (OpenCode's per-thread entry) or a bare `tamma_…`.
pub fn is_tamma_tool(name: &str) -> bool {
    name.starts_with("mcp__tamma__")
        || name.starts_with("tamma-mcp-")
        || name.starts_with("tamma_")
        || name.starts_with("tamma.")
        || name.starts_with("tamma/")
}

/// What the attempt's events showed about Tamma's tools (kept by the turn's tap).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TammaToolsSeen {
    /// The model called one of Tamma's tools.
    pub called: bool,
    /// The harness's last report of what it loaded, if it gave one.
    pub inventory: Option<SessionInventory>,
}

/// Why the model did not see Tamma's tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HiddenReason {
    /// The harness did not load the `tamma` server at all.
    NotLoaded,
    /// The harness reports the `tamma` server disabled.
    Disabled,
    /// `tamma` connected, yet none of its tools reached the model.
    ToolsStripped,
    /// The harness never asked `tamma` for its tools.
    NeverListed,
}

impl HiddenReason {
    pub fn as_str(self) -> &'static str {
        match self {
            HiddenReason::NotLoaded => "not_loaded",
            HiddenReason::Disabled => "disabled",
            HiddenReason::ToolsStripped => "tools_stripped",
            HiddenReason::NeverListed => "never_listed",
        }
    }

    /// Shown at once ([`HiddenReason::NeverListed`] waits for [`NEVER_LISTED_TURNS`]).
    pub fn certain(self) -> bool {
        self != HiddenReason::NeverListed
    }
}

/// What one completed attempt says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The model had Tamma's tools.
    Visible,
    Hidden(HiddenReason),
    /// Nothing to go on: leaves the account as it was.
    Unknown,
}

/// Everything [`judge`] needs about one completed attempt.
#[derive(Debug, Clone)]
pub struct Attempt<'a> {
    /// The `tamma` server was among the attempt's MCP servers.
    pub tamma_configured: bool,
    /// The turn named its own tool allowlist: the tools offered may leave Tamma's out on
    /// purpose.
    pub restricted: bool,
    pub driver: &'a DriverKind,
    pub seen: &'a TammaToolsSeen,
    /// How many tools `tamma mcp` listed for the attempt (`None`: it was never asked).
    pub listed: Option<usize>,
    /// The attempt's `tamma` server was handed a handshake nonce
    /// ([`crate::hub::ProviderHub`] arms one only where a missing handshake means something).
    pub handshake_armed: bool,
}

/// Harnesses that always hand the `tamma` server to the harness when configured, report no
/// inventory, and ask a configured server for its tools before the model runs: for them a
/// missing handshake means the tools never reached the model. OpenCode only on its `run`
/// transport: a long-lived `opencode serve` (`serve_bridge`) does not start `tamma mcp`
/// again for each turn.
pub fn lists_every_configured_server(driver: &DriverKind, config: &serde_json::Value) -> bool {
    matches!(driver, DriverKind::OpenCode)
        && matches!(
            config.get("transport").and_then(serde_json::Value::as_str),
            None | Some("run")
        )
}

/// What a completed attempt says about Tamma's tools.
pub fn judge(a: &Attempt<'_>) -> Verdict {
    if !a.tamma_configured || a.restricted {
        return Verdict::Unknown;
    }
    if a.seen.called {
        return Verdict::Visible;
    }
    if let Some(inv) = &a.seen.inventory {
        return match inv
            .mcp_servers
            .iter()
            .find(|(name, _)| name == TAMMA_SERVER)
        {
            // The harness lists servers but not Tamma's.
            None if !inv.mcp_servers.is_empty() => Verdict::Hidden(HiddenReason::NotLoaded),
            // A report without any server says nothing about Tamma's.
            None => Verdict::Unknown,
            Some((_, status)) => match status.to_ascii_lowercase().as_str() {
                "disabled" => Verdict::Hidden(HiddenReason::Disabled),
                "connected" => match inv.tools_of(TAMMA_SERVER) {
                    Some(0) if a.listed.is_none_or(|n| n > 0) => {
                        Verdict::Hidden(HiddenReason::ToolsStripped)
                    }
                    Some(0) => Verdict::Unknown,
                    Some(_) => Verdict::Visible,
                    None => Verdict::Unknown,
                },
                // Still connecting, failed (Tamma's own problem, not the harness config), or
                // needs auth: not a hidden-tools case.
                _ => Verdict::Unknown,
            },
        };
    }
    if !a.handshake_armed || !matches!(a.driver, DriverKind::OpenCode) {
        return Verdict::Unknown;
    }
    match a.listed {
        Some(n) if n > 0 => Verdict::Visible,
        Some(_) => Verdict::Unknown,
        None => Verdict::Hidden(HiddenReason::NeverListed),
    }
}

/// An account's hidden-tools state, kept with its usage.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolsHidden {
    /// Set once the account's turns run without Tamma's tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<HiddenReason>,
    /// When it was first seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<i64>,
    /// Completed turns in a row that never listed Tamma's tools.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub never_listed: u8,
}

fn is_zero(n: &u8) -> bool {
    *n == 0
}

impl ToolsHidden {
    pub fn is_hidden(&self) -> bool {
        self.reason.is_some()
    }

    pub fn is_empty(&self) -> bool {
        self.reason.is_none() && self.never_listed == 0
    }

    /// Applies one attempt's verdict. Returns whether the shown state changed (hidden or
    /// cleared).
    pub fn apply(&mut self, verdict: Verdict, now_ms: i64) -> bool {
        let was = self.is_hidden();
        match verdict {
            Verdict::Unknown => return false,
            Verdict::Visible => *self = ToolsHidden::default(),
            Verdict::Hidden(reason) => {
                let reason = if reason.certain() {
                    self.never_listed = 0;
                    Some(reason)
                } else {
                    self.never_listed = self.never_listed.saturating_add(1);
                    (self.never_listed >= NEVER_LISTED_TURNS).then_some(reason)
                };
                if let Some(reason) = reason {
                    if self.reason.is_none() {
                        self.since_ms = Some(now_ms);
                    }
                    self.reason = Some(reason);
                }
            }
        }
        was != self.is_hidden()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inv(servers: &[(&str, &str)], tamma_tools: Option<usize>) -> SessionInventory {
        SessionInventory {
            mcp_servers: servers
                .iter()
                .map(|(n, s)| ((*n).to_owned(), (*s).to_owned()))
                .collect(),
            mcp_tools: tamma_tools
                .map(|n| vec![(TAMMA_SERVER.to_owned(), n)])
                .unwrap_or_default(),
            tools: if tamma_tools.is_some() { 12 } else { 0 },
            ..SessionInventory::default()
        }
    }

    fn attempt(seen: &TammaToolsSeen, driver: &DriverKind, listed: Option<usize>) -> Verdict {
        judge(&Attempt {
            tamma_configured: true,
            restricted: false,
            driver,
            seen,
            listed,
            handshake_armed: true,
        })
    }

    fn with(inventory: SessionInventory) -> TammaToolsSeen {
        TammaToolsSeen {
            called: false,
            inventory: Some(inventory),
        }
    }

    #[test]
    fn tamma_tool_names_are_recognised() {
        for name in [
            "mcp__tamma__tamma_workflow_status",
            "tamma-mcp-wf-1_tamma_ask_orchestrator",
            "tamma_ask_orchestrator",
        ] {
            assert!(is_tamma_tool(name), "{name}");
        }
        for name in ["Bash", "mcp__github__issue", "read", "tammany"] {
            assert!(!is_tamma_tool(name), "{name}");
        }
    }

    #[test]
    fn no_tamma_server_restricted_tools_or_unknown_harness_say_nothing() {
        let seen = TammaToolsSeen::default();
        let base = Attempt {
            tamma_configured: false,
            restricted: false,
            driver: &DriverKind::OpenCode,
            seen: &seen,
            listed: None,
            handshake_armed: true,
        };
        assert_eq!(judge(&base), Verdict::Unknown);
        // No nonce was armed (OpenCode's `serve_bridge`): a missing handshake says nothing.
        assert_eq!(
            judge(&Attempt {
                tamma_configured: true,
                handshake_armed: false,
                ..base.clone()
            }),
            Verdict::Unknown
        );
        assert_eq!(
            judge(&Attempt {
                tamma_configured: true,
                restricted: true,
                ..base.clone()
            }),
            Verdict::Unknown
        );
        // A harness Tamma cannot see into: no inventory, no promise to list.
        for driver in [
            DriverKind::Codex,
            DriverKind::Gemini,
            DriverKind::Pi,
            DriverKind::Cursor,
            DriverKind::OpenAiApi,
        ] {
            assert_eq!(
                attempt(&seen, &driver, None),
                Verdict::Unknown,
                "{driver:?}"
            );
        }
    }

    #[test]
    fn the_inventory_says_when_tamma_is_missing_disabled_or_stripped() {
        let d = &DriverKind::ClaudeAgent;
        assert_eq!(
            attempt(&with(inv(&[("github", "connected")], Some(0))), d, None),
            Verdict::Hidden(HiddenReason::NotLoaded)
        );
        assert_eq!(
            attempt(&with(inv(&[("tamma", "disabled")], None)), d, None),
            Verdict::Hidden(HiddenReason::Disabled)
        );
        // Connected and listed, yet stripped before the model.
        assert_eq!(
            attempt(&with(inv(&[("tamma", "connected")], Some(0))), d, Some(14)),
            Verdict::Hidden(HiddenReason::ToolsStripped)
        );
        assert_eq!(
            attempt(&with(inv(&[("tamma", "connected")], Some(14))), d, Some(14)),
            Verdict::Visible
        );
    }

    #[test]
    fn unclear_inventories_change_nothing() {
        let d = &DriverKind::ClaudeAgent;
        for status in ["pending", "failed", "needs-auth", "unknown"] {
            assert_eq!(
                attempt(&with(inv(&[("tamma", status)], Some(0))), d, None),
                Verdict::Unknown,
                "{status}"
            );
        }
        // No tool names reported, or no servers at all.
        assert_eq!(
            attempt(&with(inv(&[("tamma", "connected")], None)), d, None),
            Verdict::Unknown
        );
        assert_eq!(attempt(&with(inv(&[], None)), d, None), Verdict::Unknown);
        // Tamma listed no tools of its own: nothing was there to hide.
        assert_eq!(
            attempt(&with(inv(&[("tamma", "connected")], Some(0))), d, Some(0)),
            Verdict::Unknown
        );
    }

    #[test]
    fn a_call_to_a_tamma_tool_proves_they_were_there() {
        let mut seen = with(inv(&[("github", "connected")], Some(0)));
        seen.called = true;
        assert_eq!(
            attempt(&seen, &DriverKind::ClaudeAgent, None),
            Verdict::Visible
        );
    }

    #[test]
    fn opencode_is_judged_by_the_handshake() {
        let seen = TammaToolsSeen::default();
        assert_eq!(
            attempt(&seen, &DriverKind::OpenCode, Some(14)),
            Verdict::Visible
        );
        assert_eq!(
            attempt(&seen, &DriverKind::OpenCode, None),
            Verdict::Hidden(HiddenReason::NeverListed)
        );
        assert_eq!(
            attempt(&seen, &DriverKind::OpenCode, Some(0)),
            Verdict::Unknown
        );
    }

    #[test]
    fn only_opencode_run_lists_every_configured_server() {
        use serde_json::json;
        assert!(lists_every_configured_server(
            &DriverKind::OpenCode,
            &json!({})
        ));
        assert!(lists_every_configured_server(
            &DriverKind::OpenCode,
            &json!({"transport": "run"})
        ));
        assert!(!lists_every_configured_server(
            &DriverKind::OpenCode,
            &json!({"transport": "serve_bridge"})
        ));
        assert!(!lists_every_configured_server(
            &DriverKind::ClaudeAgent,
            &json!({})
        ));
    }

    #[test]
    fn a_missing_handshake_is_shown_only_after_two_turns_and_cleared_by_one() {
        let mut s = ToolsHidden::default();
        let never = Verdict::Hidden(HiddenReason::NeverListed);
        assert!(!s.apply(never, 1));
        assert!(!s.is_hidden());
        assert!(s.apply(never, 2));
        assert_eq!(s.reason, Some(HiddenReason::NeverListed));
        assert_eq!(s.since_ms, Some(2));
        assert!(!s.apply(never, 3), "no change while still hidden");
        assert!(!s.apply(Verdict::Unknown, 4));
        assert!(s.is_hidden());
        assert!(s.apply(Verdict::Visible, 5));
        assert!(s.is_empty());
        // One miss then a good turn: the count starts over.
        s.apply(never, 6);
        s.apply(Verdict::Visible, 7);
        assert!(!s.apply(never, 8));
    }

    #[test]
    fn a_certain_reason_is_shown_at_once() {
        let mut s = ToolsHidden::default();
        assert!(s.apply(Verdict::Hidden(HiddenReason::ToolsStripped), 10));
        assert_eq!(s.since_ms, Some(10));
        assert!(!s.apply(Verdict::Hidden(HiddenReason::Disabled), 11));
        assert_eq!(s.reason, Some(HiddenReason::Disabled));
        assert_eq!(s.since_ms, Some(10));
        assert_eq!(
            serde_json::to_value(&s).unwrap(),
            serde_json::json!({"reason": "disabled", "since_ms": 10})
        );
    }
}
