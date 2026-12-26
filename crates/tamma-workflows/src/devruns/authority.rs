//! What the Orchestrator may answer at a wait of Tamma AI's in a coding or debugging run.
//!
//! A choice is the person's unless the action it names itself has a level the dial covers,
//! whatever kind of question it belongs to. Read when the answer is given and once more right
//! before it is sent, so a dial lowered in between counts. Whatever cannot be read (no action
//! on the choice, an action without a level, a setting that does not load) is the person's.

use rusqlite::Connection;

use super::store::Facts;
use super::{coding, debug, review_loop};
use crate::error::{Result, WorkflowError};
use crate::governance::Decision;
use crate::lifecycle::settle;
use crate::requirements::ReqWait;

/// The action, its level and the dial an automatic answer was given under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Authority {
    pub action_key: String,
    pub level: u8,
    pub dial: u8,
}

fn persons() -> WorkflowError {
    WorkflowError::invalid(
        "Only the person can decide this: their settings keep it for them. Give them the question with workflow.ask_person.",
    )
}

/// The level and dial that let the Orchestrator pick `choice` at `wait`; `Err` when it is the
/// person's. An action on the question alone lets it pick nothing.
pub(super) fn orchestrator_may_answer(
    conn: &Connection,
    wait: &ReqWait,
    choice: &str,
    facts: &Facts,
) -> Result<Authority> {
    if choice == coding::CHOICE_ABORT
        || facts.persons_wait.as_deref() == Some(wait.wait_id.as_str())
    {
        return Err(persons());
    }
    let key = wait
        .options
        .iter()
        .find(|o| o.id == choice)
        .and_then(|o| o.action_key.as_deref())
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .ok_or_else(persons)?;
    let r = crate::policy::decide(conn, key).map_err(|e| {
        tracing::warn!(
            code = e.stable_code(),
            "the choice's level could not be read"
        );
        persons()
    })?;
    let settles = settle_accept(&r.action_key);
    // An accept is told by its action or by the choice itself, whatever action it names.
    let accepts = settles.is_some()
        || choice == coding::CHOICE_ACCEPT
        || choice.starts_with(coding::CHOICE_KNOWN_ISSUE)
        || choice.starts_with(coding::CHOICE_TECH_DEBT);
    if r.always_escalate
        || r.decision != Decision::Automated
        // Plumbing runs at every dial: it has no level a choice could be measured by.
        || tamma_decide::matrix::shipped_matrix().resolve_plumbing(key).is_some()
        // Accepting protected findings is the person's.
        || matches!(settles, Some(settle::Risk::Protected))
        // So is accepting any while this computer's last review left a critical one open.
        || (accepts && facts.review_critical != Some(false))
    {
        return Err(persons());
    }
    Ok(Authority {
        action_key: r.action_key,
        level: r.min_autonomy,
        dial: r.dial,
    })
}

/// The findings an accept of a stopped review leaves open, when `action` is such an accept.
fn settle_accept(action: &str) -> Option<settle::Risk> {
    match action {
        settle::ACCEPT_PROTECTED | settle::DIFF_ACCEPT_PROTECTED => Some(settle::Risk::Protected),
        settle::ACCEPT_MAJOR | settle::DIFF_ACCEPT_MAJOR => Some(settle::Risk::Major),
        settle::ACCEPT_MINOR | settle::DIFF_ACCEPT_MINOR => Some(settle::Risk::Minor),
        _ => None,
    }
}

/// Whether the review of the change (or of the cause) at `stage` leaves a critical or security
/// finding open; outer `None` for any other step. Without a readable verdict it is not known
/// (`Some(None)`), whatever an earlier review said. A review that asks for changes without
/// naming a finding counts as one that does.
pub(super) fn review_critical(
    stage: &str,
    receipt: &super::receipt::StepReceipt,
) -> Option<Option<bool>> {
    if ![coding::SELF_REVIEW, debug::ROOT_CAUSE_REVIEW, debug::REVIEW].contains(&stage) {
        return None;
    }
    let Some(approved) = receipt.review_approved else {
        return Some(None);
    };
    let issues = receipt.review_issues.as_deref().unwrap_or_default();
    Some(Some(
        (issues.is_empty() && !approved)
            || issues.iter().any(|i| {
                review_loop::is_critical_by_reviewer(i)
                    || i.assessment.as_ref().is_some_and(review_loop::is_critical)
            }),
    ))
}

#[cfg(test)]
mod tests {
    use super::super::receipt::{read_review_issues, StepReceipt};
    use super::*;
    use serde_json::json;

    fn review_at(
        stage: &str,
        approved: Option<bool>,
        issues: Option<serde_json::Value>,
    ) -> Option<Option<bool>> {
        let mut r = StepReceipt::succeeded();
        r.review_approved = approved;
        r.review_issues = issues.map(|v| read_review_issues(&v).expect("a readable list"));
        review_critical(stage, &r)
    }

    fn review(approved: Option<bool>, issues: Option<serde_json::Value>) -> Option<bool> {
        review_at(coding::SELF_REVIEW, approved, issues).expect("a review step")
    }

    /// Only a review of the change or the cause says what is left open: the look at changed red
    /// tests does not, and a review without a verdict forgets the earlier one.
    #[test]
    fn only_a_review_of_the_change_or_the_cause_counts() {
        for stage in [coding::SELF_REVIEW, debug::ROOT_CAUSE_REVIEW, debug::REVIEW] {
            assert_eq!(review_at(stage, Some(true), None), Some(Some(false)));
            assert_eq!(review_at(stage, None, None), Some(None), "{stage}");
        }
        for stage in [coding::RED_REVIEW, coding::GREEN, coding::VERIFY] {
            assert_eq!(review_at(stage, Some(true), None), None, "{stage}");
        }
    }

    #[test]
    fn a_review_is_critical_by_its_findings_or_when_they_are_not_known() {
        let finding = |severity: &str, category: &str| {
            Some(json!([{"id": "a", "severity": severity, "category": category}]))
        };
        assert_eq!(review(None, None), None, "not a review");
        assert_eq!(review(Some(true), None), Some(false));
        assert_eq!(review(Some(false), None), Some(true));
        assert_eq!(review(Some(false), Some(json!([]))), Some(true));
        assert_eq!(review(Some(false), finding("major", "style")), Some(false));
        assert_eq!(
            review(Some(false), finding("critical", "style")),
            Some(true)
        );
        assert_eq!(review(Some(true), finding("minor", "security")), Some(true));
    }
}
