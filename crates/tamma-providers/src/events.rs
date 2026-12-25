//! Provider DCB event vocabulary.
//!
//! Every `PROVIDER.*` event concerns exactly one account: its payload carries
//! `provider_instance_id` and that account's `status`, so `tamma-store` folds it into the
//! `provider_instances` read model. The four Desktop-projected types — `PROVIDER.QUOTA.UPDATED`,
//! `PROVIDER.QUOTA.EXHAUSTED`, `PROVIDER.FAILOVER.SWITCHED` and `PROVIDER.QUOTA.RECOVERED` — use exactly the payload shapes
//! the Desktop Providers & Quotas projection reads (`accountId`, `provider`, `account`, `plan`,
//! `status`, `live`/`passive` meters `{pct, resetsAt, observedAt}`, `planCap {used, cap, unit}`,
//! `models`, `to`, `from`, `reason`, `switchedFrom`, `task`). Every other type is causal audit
//! evidence. Workflow-, budget-, turn-, handoff- and credit-level audit events use aggregates
//! without an account read model (`PROVIDER_FAILOVER.*`, `PROVIDER_RUN.*`, `CONTEXT_HANDOFF.*`,
//! `QUOTA.CREDIT.*`, `BUDGET.*`, `COST.*`). Payloads never contain secrets, credential-derived values
//! or machine paths.

use serde::Serialize;
use serde_json::Value;

pub const ACCOUNT_REGISTERED: &str = "PROVIDER.ACCOUNT.REGISTERED";
pub const ACCOUNT_UPDATED: &str = "PROVIDER.ACCOUNT.UPDATED";
pub const ACCOUNT_REMOVED: &str = "PROVIDER.ACCOUNT.REMOVED";
pub const ACCOUNT_SIGNED_OUT: &str = "PROVIDER.ACCOUNT.SIGNED_OUT";
pub const ACCOUNT_LOGIN_COMPLETED: &str = "PROVIDER.ACCOUNT.LOGIN_COMPLETED";
pub const ACCOUNT_MODELS_REFRESHED: &str = "PROVIDER.ACCOUNT.MODELS_REFRESHED";
/// An account's harness started or stopped hiding Tamma's own MCP tools from the model
/// (`accountId`, `hidden`, `reason`).
pub const ACCOUNT_TOOLS_HIDDEN: &str = "PROVIDER.ACCOUNT.TOOLS_HIDDEN";
/// The person's or the project's settings for an account's tool have hooks, which do not run in
/// Tamma (`accountId`). Once per account.
pub const ACCOUNT_HOOKS_OFF: &str = "PROVIDER.ACCOUNT.HOOKS_OFF";
/// Files the project's instructions lead to were left out of an account's turn (`accountId`,
/// `files`: as the project names them, `more`: how many are not listed). Once per set of files.
pub const ACCOUNT_FILES_LEFT_OUT: &str = "PROVIDER.ACCOUNT.FILES_LEFT_OUT";
pub const CREDENTIAL_REPLACED: &str = "PROVIDER.CREDENTIAL.REPLACED";
pub const QUOTA_UPDATED: &str = "PROVIDER.QUOTA.UPDATED";
pub const QUOTA_EXHAUSTED: &str = "PROVIDER.QUOTA.EXHAUSTED";
pub const QUOTA_RECOVERED: &str = "PROVIDER.QUOTA.RECOVERED";
/// An account ran out (`notice: out`) or came back (`notice: back`); once per account and
/// window.
pub const LIMIT_NOTICE: &str = "PROVIDER.LIMIT.NOTICE";
/// A re-check found that a limit reset (`detection`: `scheduled` or `early`).
pub const LIMIT_RESET_DETECTED: &str = "PROVIDER.LIMIT.RESET_DETECTED";
pub const FAILOVER_SWITCHED: &str = "PROVIDER.FAILOVER.SWITCHED";
pub const FAILOVER_TRIGGERED: &str = "PROVIDER.FAILOVER.TRIGGERED";
pub const SWITCHBACK_COMPLETED: &str = "PROVIDER.SWITCHBACK.COMPLETED";
pub const ROUTE_SWITCHED: &str = "PROVIDER_FAILOVER.ROUTE.SWITCHED";
pub const ROUTING_SELECTED: &str = "PROVIDER_FAILOVER.SELECT.SUCCEEDED";
pub const ROUTING_SUSPENDED: &str = "PROVIDER_FAILOVER.CHAIN.EXHAUSTED";
/// Work moved on to the next ranked account because its account ran out of usage
/// (`mode`: `automatic`, or `accepted` when the person took Tamma's offer). Account ids,
/// window and reset time only: never an account label or email.
pub const QUOTA_FELL_BACK: &str = "PROVIDER_FAILOVER.QUOTA.FELL_BACK";
/// A higher-ranked account/model in a role chain was skipped because its driver cannot enforce
/// the turn's required tool allowlist or turn budget (`restrictions_unenforced`), so work ran
/// on a fallback account instead. Metadata only: account ids, models, role, chain id/revision.
pub const RESTRICTIONS_SKIPPED: &str = "PROVIDER_FAILOVER.RESTRICTIONS.SKIPPED";
/// Tamma's chat ran out of usage: it offered the next ranked account instead of switching.
/// Account ids, window and reset time only.
pub const QUOTA_SWITCH_OFFERED: &str = "PROVIDER_FAILOVER.QUOTA.SWITCH_OFFERED";
pub const CHAIN_UPDATED: &str = "PROVIDER_FAILOVER.CHAIN.UPDATED";
/// Upgrading ranked the kinds of work added since the person's choices were saved, from
/// those choices (metadata only: which roles, how many chains, the revision).
pub const ROLES_SET_UP: &str = "PROVIDER_FAILOVER.ROLES_SETUP.COMPLETED";
/// A signed-in account was appended as the last fallback of saved role rankings it had never
/// been offered (metadata: account id, work roles, chains revision).
pub const ROLES_ACCOUNT_APPENDED: &str = "PROVIDER_FAILOVER.ROLES.ACCOUNT_APPENDED";
pub const HANDOFF_PREPARED: &str = "CONTEXT_HANDOFF.PREPARE.SUCCEEDED";
/// A turn completed. `model` and `requestedModel` are the requested model; `resolvedModel` is
/// what Tamma asked the tool for (`resolvedModelSource` says how it was known); `actualModel` is
/// present only when the tool reported the model it ran; `modelSource` is the source of the
/// usage record's model. None of these is filled from another ([`crate::model_kinds`]).
pub const TURN_COMPLETED: &str = "PROVIDER_RUN.FINISH.SUCCEEDED";
pub const TURN_FAILED: &str = "PROVIDER_RUN.FINISH.FAILED";
pub const CREDIT_REDEEMED: &str = "QUOTA.CREDIT.SUCCEEDED";
pub const CREDIT_UNCERTAIN: &str = "QUOTA.CREDIT.UNCERTAIN";
pub const BUDGET_UPDATED: &str = "BUDGET.POLICY.UPDATED";
pub const BUDGET_DENIED: &str = "BUDGET.RESERVE.DENIED";
pub const BUDGET_ALERTED: &str = "BUDGET.ALERT.TRIGGERED";
pub const COST_RECORDED: &str = "COST.USAGE.RECORDED";
/// One per completed turn: usage and API-equivalent cost ([`crate::turn_usage::TurnUsageRecord`]).
pub const TURN_USAGE_RECORDED: &str = "COST.TURN.RECORDED";
/// Run history: which account did a role's turn, with its `requestedModel`, `resolvedModel` and
/// `actualModel` (reported only) (metadata only). Not a `PROVIDER.*` type: those merge-patch
/// into the account read model.
pub const ROLE_RESOLVED: &str = "PROVIDER_RUN.ROLE.RESOLVED";
/// A tool call's approval card was put to a person (`requestId`, `turnId`, the call's
/// `toolCallId`, the gate's `actionId` and `level`, and how long it may wait). The answer is
/// the `DECISION.AUDIT.MADE` with the same `requestId`, so the wait is the time between them.
pub const APPROVAL_REQUESTED: &str = tamma_core::act_events::APPROVAL_REQUESTED;
/// Streamed turn events (`provider.turn.start`). A non-projected aggregate on purpose: a
/// `PROVIDER.*` type would merge-patch text deltas into the account read model.
pub const TURN_STREAMED: &str = "PROVIDER_RUN.TURN.STREAMED";

/// Tag keys.
pub const TAG_INSTANCE: &str = "providerInstanceId";
pub const TAG_WORKFLOW: &str = "workflowId";
pub const TAG_PROJECT: &str = "projectId";

/// One event to append to the DCB store.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProviderEvent {
    pub event_type: &'static str,
    pub payload: Value,
    pub tags: Vec<(&'static str, String)>,
}

impl ProviderEvent {
    /// A held or saved secret value in `payload` (an agent's shell command, an approval's tool
    /// input) is hidden and single-use secret handles removed, so the record is kept rather
    /// than refused by the store's secret guard.
    pub fn new(event_type: &'static str, mut payload: Value) -> Self {
        tamma_secrets::guard::scrub_json(&mut payload);
        tamma_secrets::guard::hide_secret_refs_json(&mut payload);
        ProviderEvent {
            event_type,
            payload,
            tags: Vec::new(),
        }
    }

    pub fn tag(mut self, key: &'static str, value: impl Into<String>) -> Self {
        let v = value.into();
        if !v.is_empty() {
            self.tags.push((key, v));
        }
        self
    }
}

impl ProviderEvent {
    /// `PROVIDER.*` events fold into the store's `provider_instances` read model and must name
    /// their account; fill `provider_instance_id` from the instance tag when absent.
    pub fn normalized(mut self) -> Self {
        if self.event_type.starts_with("PROVIDER.") {
            let tag = self
                .tags
                .iter()
                .find(|(k, _)| *k == TAG_INSTANCE)
                .map(|(_, v)| v.clone());
            if let (Some(obj), Some(id)) = (self.payload.as_object_mut(), tag) {
                obj.entry("provider_instance_id")
                    .or_insert(Value::String(id));
            }
        }
        self
    }
}

/// Destination for emitted events (the daemon appends them to the store).
pub type EventSink = std::sync::Arc<dyn Fn(ProviderEvent) + Send + Sync>;

/// A sink that drops events.
pub fn null_sink() -> EventSink {
    std::sync::Arc::new(|_| {})
}
