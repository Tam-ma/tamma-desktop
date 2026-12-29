//! Central pre-start gate evaluated inside [`crate::ProviderHub::run_turn_inner`] before every
//! AI attempt (initial start, retry, failover, resume, Orchestrator, chat, queue, and workflow
//! turns).
//!
//! Designed so both today's flows and future contract rules plug into one choke point that no
//! caller can bypass.

use std::fmt::Debug;

use serde_json::{json, Value};

/// Live context passed to [`PreStartGate::check`] immediately before an AI attempt starts.
#[derive(Debug)]
pub struct PreStartRequest<'a> {
    pub workflow_id: &'a str,
    pub project_id: Option<&'a str>,
    pub role: Option<&'a str>,
    pub stage_id: Option<&'a str>,
    pub instance_id: &'a str,
    pub driver: &'a str,
    /// True only for metered cash-billing accounts (`Billing::Api`); subscription and local
    /// accounts have no cash spend limit.
    pub is_metered_api: bool,
    pub attempt_index: usize,
    pub write_turn: bool,
    pub work_level: Option<u8>,
    pub lowered_dial: Option<u8>,
    pub spend_over_limit: bool,
}

/// Outcome of the central pre-start gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreStartVerdict {
    Allow,
    Deny { code: &'static str, message: String },
}

impl PreStartVerdict {
    pub fn deny(code: &'static str, message: impl Into<String>) -> Self {
        Self::Deny {
            code,
            message: message.into(),
        }
    }

    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allow)
    }

    pub fn denial_payload(code: &str, message: &str) -> Value {
        json!({
            "reason": code,
            "not_allowed": true,
            "message": message,
        })
    }
}

/// Host-supplied live permission, level, and promised-yes check invoked before every AI attempt.
pub trait PreStartGate: Send + Sync + Debug {
    fn check(&self, req: &PreStartRequest<'_>) -> PreStartVerdict;
}

/// Default gate when no host policy is attached (e.g. unit tests): enforces spend-over-limit on
/// non-subscription accounts and otherwise allows.
#[derive(Debug, Default)]
pub struct DefaultPreStartGate;

impl PreStartGate for DefaultPreStartGate {
    fn check(&self, req: &PreStartRequest<'_>) -> PreStartVerdict {
        if req.is_metered_api && req.spend_over_limit {
            return PreStartVerdict::deny(
                "spend_over_limit",
                "Project monthly spending limit reached; approval is required before starting another paid AI turn.",
            );
        }
        if req
            .lowered_dial
            .zip(req.work_level)
            .is_some_and(|(dial, min)| dial < min)
        {
            return PreStartVerdict::deny(
                "level_lowered",
                "Autonomy level was lowered below this writing turn's required level; refusing to start until the level is raised.",
            );
        }
        PreStartVerdict::Allow
    }
}
