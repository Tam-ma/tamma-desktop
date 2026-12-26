//! Why a thread failed or stopped, as a closed code a paired phone can read (`last_error_code`).
//!
//! `last_error` is prose for this computer: it can quote a provider's message, a git error or a
//! path. A phone gets only one of the codes below and shows its own words for it. Every code has
//! the `CompanionIssue.diagnosticCode` form (`[A-Z][A-Z0-9_]*(\.[A-Z0-9_]+)*`, at most 80
//! characters), and nothing else is ever written to or read back from the column.

use serde_json::Value;

use crate::error::{codes, ThreadsError};

/// The closed set of thread failure codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FailureCode {
    /// No provider is set up or signed in for this work.
    ProviderNotConfigured,
    /// Accounts exist but nobody ranked any for this kind of work.
    RolesNeedRanking,
    /// Every ranked account is unavailable.
    ChainExhausted,
    /// The account must sign in again.
    SignedOut,
    /// The account ran out of usage (or hit its spend cap).
    QuotaExhausted,
    /// The prompt does not fit any model's context window.
    ContextTooSmall,
    /// Only a weaker model could run the turn: the person is asked first.
    WeakerModelOnly,
    /// Switching to another account needs the person's OK.
    SwitchApprovalRequired,
    /// The provider could not take the turn right now (outage, rate limit, model missing).
    ProviderUnavailable,
    /// The role's turn budget is used up.
    TurnBudgetExhausted,
    /// The reviewer rejected the work without asking for changes.
    ReviewRejected,
    /// A tool call may have changed the workspace: inspect it before more work.
    ReconcileRequired,
    /// The thread's worktree could not be checked out.
    WorkspaceUnavailable,
    /// The disk ran out of space (`disk.full`): free space (the rebuildable-cache cleanup) and
    /// resume. The work never moves to another disk by itself.
    DiskFull,
    /// The rules changed and the thread may no longer resume on its own.
    ResumeBlocked,
    /// Automation waits for the automation tutorial.
    TutorialPending,
    /// The turn stopped for a reason not named above; it can resume.
    Suspended,
    /// The thread failed for a reason not named above.
    Failed,
}

impl FailureCode {
    pub const ALL: [FailureCode; 18] = [
        FailureCode::ProviderNotConfigured,
        FailureCode::RolesNeedRanking,
        FailureCode::ChainExhausted,
        FailureCode::SignedOut,
        FailureCode::QuotaExhausted,
        FailureCode::ContextTooSmall,
        FailureCode::WeakerModelOnly,
        FailureCode::SwitchApprovalRequired,
        FailureCode::ProviderUnavailable,
        FailureCode::TurnBudgetExhausted,
        FailureCode::ReviewRejected,
        FailureCode::ReconcileRequired,
        FailureCode::WorkspaceUnavailable,
        FailureCode::DiskFull,
        FailureCode::ResumeBlocked,
        FailureCode::TutorialPending,
        FailureCode::Suspended,
        FailureCode::Failed,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            FailureCode::ProviderNotConfigured => "PROVIDER.NOT_CONFIGURED",
            FailureCode::RolesNeedRanking => "ROLES.NEEDS_RANKING",
            FailureCode::ChainExhausted => "PROVIDER_FAILOVER.CHAIN.EXHAUSTED",
            FailureCode::SignedOut => "PROVIDER.ACCOUNT.SIGNED_OUT",
            FailureCode::QuotaExhausted => "PROVIDER.QUOTA.EXHAUSTED",
            FailureCode::ContextTooSmall => "PROVIDER.CONTEXT_TOO_SMALL",
            FailureCode::WeakerModelOnly => "PROVIDER.WEAKER_MODEL_ONLY",
            FailureCode::SwitchApprovalRequired => "PROVIDER.SWITCH_APPROVAL_REQUIRED",
            FailureCode::ProviderUnavailable => "PROVIDER.UNAVAILABLE",
            FailureCode::TurnBudgetExhausted => "THREAD.TURN_BUDGET_EXHAUSTED",
            FailureCode::ReviewRejected => "THREAD.REVIEW_REJECTED",
            FailureCode::ReconcileRequired => "THREAD.RECONCILE_REQUIRED",
            FailureCode::WorkspaceUnavailable => codes::WORKSPACE,
            FailureCode::DiskFull => "DISK.FULL",
            FailureCode::ResumeBlocked => "THREAD.RESUME_BLOCKED",
            FailureCode::TutorialPending => "THREAD.TUTORIAL_PENDING",
            FailureCode::Suspended => "THREAD.SUSPENDED",
            FailureCode::Failed => "THREAD.FAILED",
        }
    }

    /// The code stored as `value`, or `None` for anything outside the closed set (a database
    /// edited by hand or written by a newer build never leaks text through this column).
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.as_str() == value)
    }

    /// A turn the provider port refused outright (no hub, no ranking, no ready account...).
    pub fn of_turn_error(e: &ThreadsError) -> Self {
        let reason = e.data.as_ref().and_then(|d| d["reason"].as_str());
        match (e.stable_code(), reason) {
            (Some(codes::PROVIDERS), _) | (_, Some("provider_turn.no_ready_provider")) => {
                FailureCode::ProviderNotConfigured
            }
            (Some("ROLES.NEEDS_RANKING"), _) => FailureCode::RolesNeedRanking,
            (Some(codes::WORKSPACE | tamma_git::error::REPOSITORY_PROGRAMS_CODE), _) => {
                FailureCode::WorkspaceUnavailable
            }
            _ if e.message.starts_with("no provider chain matches") => {
                FailureCode::ProviderNotConfigured
            }
            _ => FailureCode::Failed,
        }
    }

    /// A turn that ended without completing, from the provider port's
    /// [`crate::providers::TurnResult`] reason: a specific suspension reason first, then the
    /// failed turn's error kind, then what ruled every candidate out.
    pub fn of_suspension(reason: &Value) -> Self {
        // A full disk wins over everything else: no account or model change gets past it.
        if reason["error_kind"].as_str() == Some("disk_full") {
            return FailureCode::DiskFull;
        }
        let specific = match reason["reason"].as_str() {
            Some("switch_offered") => Some(FailureCode::QuotaExhausted),
            Some("context_too_small") => Some(FailureCode::ContextTooSmall),
            Some("weaker_model_only") => Some(FailureCode::WeakerModelOnly),
            Some("approval_required") => Some(FailureCode::SwitchApprovalRequired),
            _ => None,
        };
        let by_kind = || match reason["error_kind"].as_str() {
            Some("quota_exhausted" | "budget_exceeded") => Some(FailureCode::QuotaExhausted),
            Some("auth_expired") => Some(FailureCode::SignedOut),
            Some("context_overflow") => Some(FailureCode::ContextTooSmall),
            Some(
                "rate_limited" | "unavailable" | "model_unavailable" | "cannot_run" | "unsupported",
            ) => Some(FailureCode::ProviderUnavailable),
            _ => None,
        };
        // Every ruled-out candidate shares one kind of exclusion.
        let excluded = || {
            let all = |tags: &[&str]| {
                reason["exclusions"].as_array().is_some_and(|c| {
                    !c.is_empty()
                        && c.iter().all(|x| {
                            x.as_array().is_some_and(|x| {
                                x.iter()
                                    .any(|t| t.as_str().is_some_and(|t| tags.contains(&t)))
                            })
                        })
                })
            };
            if all(&["quota_exhausted", "over_threshold", "budget_denied"]) {
                Some(FailureCode::QuotaExhausted)
            } else if all(&["auth_required", "sign_out_pending"]) {
                Some(FailureCode::SignedOut)
            } else {
                None
            }
        };
        specific
            .or_else(by_kind)
            .or_else(excluded)
            .unwrap_or(match reason["reason"].as_str() {
                Some("all_candidates_unavailable") => FailureCode::ChainExhausted,
                Some("pinned_never_switch") => FailureCode::ProviderUnavailable,
                _ => FailureCode::Suspended,
            })
    }

    /// Why an idle thread may not resume on its own (see `resume_allowed`).
    pub fn of_resume_block(why: &str) -> Self {
        if why == crate::service::TUTORIAL_WAIT {
            FailureCode::TutorialPending
        } else {
            FailureCode::ResumeBlocked
        }
    }
}

impl std::fmt::Display for FailureCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tamma_core::ErrorCode;

    fn diagnostic(code: &str) -> bool {
        let mut parts = code.split('.');
        let first = parts.next().unwrap_or_default();
        let part = |p: &str, head: bool| {
            !p.is_empty()
                && p.chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                && (!head || p.starts_with(|c: char| c.is_ascii_uppercase()))
        };
        code.len() <= 80 && part(first, true) && parts.all(|p| part(p, false))
    }

    #[test]
    fn every_code_is_a_distinct_diagnostic_code_that_round_trips() {
        let mut seen = std::collections::BTreeSet::new();
        for c in FailureCode::ALL {
            assert!(diagnostic(c.as_str()), "{c} is not a diagnostic code");
            assert!(seen.insert(c.as_str()), "{c} is listed twice");
            assert_eq!(FailureCode::parse(c.as_str()), Some(c));
        }
    }

    #[test]
    fn the_ios_app_has_its_own_words_for_every_code() {
        let swift = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../apps/ios/Sources/TammaCore/Model/CompanionIssue.swift"
        ))
        .unwrap();
        for c in FailureCode::ALL {
            // THREAD.FAILED is the generic text iOS falls back to.
            if c != FailureCode::Failed {
                assert!(
                    swift.contains(&format!("\"{c}\"")),
                    "CompanionIssue.swift has no text for {c}"
                );
            }
        }
    }

    #[test]
    fn a_full_disk_is_its_own_code_whatever_else_the_turn_says() {
        for reason in [
            json!({"error_kind": "disk_full"}),
            json!({"reason": "switch_offered", "error_kind": "disk_full"}),
            json!({"reason": "all_candidates_unavailable", "error_kind": "disk_full",
                   "exclusions": [["quota_exhausted"]]}),
        ] {
            assert_eq!(
                FailureCode::of_suspension(&reason),
                FailureCode::DiskFull,
                "{reason}"
            );
        }
        assert_eq!(FailureCode::DiskFull.as_str(), "DISK.FULL");
    }

    #[test]
    fn anything_outside_the_set_parses_to_nothing() {
        for v in [
            "",
            "THREAD.failed",
            "worktree checkout failed: /example/home/repo",
            "suspended: switch_offered",
            "THREAD.FAILED ",
        ] {
            assert_eq!(FailureCode::parse(v), None, "{v:?}");
        }
    }

    #[test]
    fn turn_errors_are_classified_by_code_never_by_text() {
        let no_hub = ThreadsError::coded(ErrorCode::Internal, codes::PROVIDERS, "no hub");
        assert_eq!(
            FailureCode::of_turn_error(&no_hub),
            FailureCode::ProviderNotConfigured
        );
        let not_ready = ThreadsError::not_found("No AI provider is ready yet.")
            .with_data(json!({"reason": "provider_turn.no_ready_provider"}));
        assert_eq!(
            FailureCode::of_turn_error(&not_ready),
            FailureCode::ProviderNotConfigured
        );
        let ranking = ThreadsError::conflict("ROLES.NEEDS_RANKING", "rank them");
        assert_eq!(
            FailureCode::of_turn_error(&ranking),
            FailureCode::RolesNeedRanking
        );
        let chain = ThreadsError::invalid(
            "no provider chain matches this project/role/task; configure one",
        );
        assert_eq!(
            FailureCode::of_turn_error(&chain),
            FailureCode::ProviderNotConfigured
        );
        let workspace = ThreadsError::conflict(codes::WORKSPACE, "checkout at /example/home/repo");
        assert_eq!(
            FailureCode::of_turn_error(&workspace),
            FailureCode::WorkspaceUnavailable
        );
        let other = ThreadsError::internal("disk full at /example/home/.tamma");
        assert_eq!(FailureCode::of_turn_error(&other), FailureCode::Failed);
    }

    #[test]
    fn suspensions_are_classified_by_reason_then_error_kind() {
        let cases = [
            (
                json!({"reason": "switch_offered"}),
                FailureCode::QuotaExhausted,
            ),
            (
                json!({"reason": "pinned_never_switch"}),
                FailureCode::ProviderUnavailable,
            ),
            (
                json!({"reason": "pinned_never_switch", "error_kind": "quota_exhausted"}),
                FailureCode::QuotaExhausted,
            ),
            (
                json!({"reason": "all_candidates_unavailable", "error_kind": "auth_expired"}),
                FailureCode::SignedOut,
            ),
            (
                json!({"reason": "all_candidates_unavailable",
                       "exclusions": [["quota_exhausted"], ["over_threshold", "circuit_open"]]}),
                FailureCode::QuotaExhausted,
            ),
            (
                json!({"reason": "all_candidates_unavailable",
                       "exclusions": [["auth_required"], ["sign_out_pending"]]}),
                FailureCode::SignedOut,
            ),
            (
                json!({"reason": "all_candidates_unavailable",
                       "exclusions": [["quota_exhausted"], ["auth_required"]]}),
                FailureCode::ChainExhausted,
            ),
            (
                json!({"reason": "all_candidates_unavailable", "exclusions": []}),
                FailureCode::ChainExhausted,
            ),
            (
                json!({"reason": "context_too_small", "error_kind": "quota_exhausted"}),
                FailureCode::ContextTooSmall,
            ),
            (
                json!({"reason": "all_candidates_unavailable"}),
                FailureCode::ChainExhausted,
            ),
            (
                json!({"reason": "context_too_small"}),
                FailureCode::ContextTooSmall,
            ),
            (
                json!({"reason": "weaker_model_only"}),
                FailureCode::WeakerModelOnly,
            ),
            (
                json!({"reason": "approval_required"}),
                FailureCode::SwitchApprovalRequired,
            ),
            (
                json!({"reason": null, "error_kind": "quota_exhausted"}),
                FailureCode::QuotaExhausted,
            ),
            (
                json!({"error_kind": "budget_exceeded"}),
                FailureCode::QuotaExhausted,
            ),
            (
                json!({"error_kind": "auth_expired"}),
                FailureCode::SignedOut,
            ),
            (
                json!({"error_kind": "context_overflow"}),
                FailureCode::ContextTooSmall,
            ),
            (
                json!({"error_kind": "rate_limited"}),
                FailureCode::ProviderUnavailable,
            ),
            (
                json!({"error_kind": "unavailable"}),
                FailureCode::ProviderUnavailable,
            ),
            (
                json!({"error_kind": "model_unavailable"}),
                FailureCode::ProviderUnavailable,
            ),
            (json!({"error_kind": "unknown"}), FailureCode::Suspended),
            (json!({"reason": "a future reason"}), FailureCode::Suspended),
            (json!({"status": "suspended"}), FailureCode::Suspended),
        ];
        for (reason, want) in cases {
            assert_eq!(FailureCode::of_suspension(&reason), want, "{reason}");
        }
    }

    #[test]
    fn resume_blocks_name_the_tutorial_apart() {
        assert_eq!(
            FailureCode::of_resume_block(crate::service::TUTORIAL_WAIT),
            FailureCode::TutorialPending
        );
        assert_eq!(
            FailureCode::of_resume_block("the rules no longer allow this work"),
            FailureCode::ResumeBlocked
        );
    }
}
