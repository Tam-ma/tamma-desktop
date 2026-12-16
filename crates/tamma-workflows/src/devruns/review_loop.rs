//! A self-review → fix loop that goes on while it makes progress, and the risk rule for a loop
//! that is stuck. A port of the cell's `DesktopReviewProgress` and `DesktopFindingRisk`
//! (Tamma PR #743), so a local run and a full-setup run stop, and settle, alike. Pure.
//!
//! ```text
//! a round makes progress when all hold:
//!   the blocking findings it was given are gone from the next review (by finding id)
//!   the tests are green, with a count at least the one before (when both rounds report one)
//!   the change is not the same as before (when both rounds report a hash)
//! no progress: a finding from any earlier round comes back | the tests fail or shrink
//!   | the fix changed nothing | the review gave no finding ids (nothing can be tracked)
//! first no-progress round       → try different: the next fix is told why, and to change approach
//! no progress again right after → stuck: the Orchestrator decides, else the person
//! more than the cap's rounds    → round_cap_reached: a runaway guard, not the normal stop
//! ```

use serde::{Deserialize, Serialize};

use super::receipt::ReviewIssue;

/// The runaway guard's default: review rounds per stage. Not the normal stop.
pub const DEFAULT_MAX_ROUNDS: u32 = 10;
pub const MAX_MAX_ROUNDS: u32 = 50;

pub const FINDING_REPEATED: &str = "finding_repeated";
pub const TESTS_REGRESSED: &str = "tests_regressed";
pub const NO_CHANGE: &str = "no_change";
pub const NO_IDS: &str = "no_ids";

/// The configured cap, kept to 1..=50 (0 means the default).
pub fn clamp_max_rounds(max: u32) -> u32 {
    if max == 0 {
        DEFAULT_MAX_ROUNDS
    } else {
        max.clamp(1, MAX_MAX_ROUNDS)
    }
}

/// The loop's memory between rounds: ids, counts and hashes only.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewLoop {
    /// Review rounds that sent the work back since the loop started (or the last direction).
    #[serde(default)]
    pub rounds: u32,
    /// Rounds in a row with no progress. 1: the next fix takes a different approach; 2: stuck.
    #[serde(default)]
    pub strikes: u32,
    /// The blocking finding ids the last round sent back for fixing.
    #[serde(default)]
    pub open_ids: Vec<String>,
    /// Every blocking finding id any round has raised: the re-check list.
    #[serde(default)]
    pub seen_ids: Vec<String>,
    /// The test count at the last round, when it was measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tests_total: Option<u32>,
    /// The change's hash at the last round, when it was measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_sha256: Option<String>,
    /// Why the last round made no progress, or `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reason: Option<String>,
    /// Whether the last round compared the test count (both rounds had one), and the change.
    #[serde(default)]
    pub tests_count_checked: bool,
    #[serde(default)]
    pub change_checked: bool,
    /// The finding ids that came back unfixed in the last round.
    #[serde(default)]
    pub repeated: Vec<String>,
}

/// What one review round means for the loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Progress (or the first round): fix and review again. No round limit applies.
    Progress,
    /// No progress for the first time: the next fix is told why and to take another approach.
    TryDifferent,
    /// The different approach made no progress either: stuck.
    Stuck,
    /// The runaway guard: more rounds than the cap, though rounds still progress.
    CapReached,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Progress => "progress",
            Verdict::TryDifferent => "try_different",
            Verdict::Stuck => "stuck",
            Verdict::CapReached => "round_cap_reached",
        }
    }
}

/// Judges one review round that sent the work back. `blocking_ids` `None`: the review gave no
/// usable finding ids. `tests_total` and `change_sha256` are this round's own measures; each is
/// compared only when this round and the last both have one, otherwise the check is skipped.
pub fn judge(
    prev: Option<&ReviewLoop>,
    blocking_ids: Option<&[String]>,
    tests_green: bool,
    tests_total: Option<u32>,
    change_sha256: Option<&str>,
    max_rounds: u32,
) -> (Verdict, ReviewLoop) {
    let prev = prev.cloned().unwrap_or_default();
    let ids: Option<Vec<String>> = blocking_ids.map(|ids| {
        let mut out: Vec<String> = Vec::new();
        for id in ids {
            if !out.contains(id) {
                out.push(id.clone());
            }
        }
        out
    });
    // A repeat is any id an earlier round raised, not only the last one: A → B → A → B is stuck.
    let repeated: Vec<String> = ids
        .as_ref()
        .map(|ids| {
            ids.iter()
                .filter(|id| prev.seen_ids.contains(id))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let started = prev.rounds > 0 || !prev.open_ids.is_empty();
    let compare = ids.is_some() && tests_green && started;
    let count_checked = compare && tests_total.is_some() && prev.tests_total.is_some();
    let change_checked = compare && change_sha256.is_some() && prev.change_sha256.is_some();
    let reason = if ids.is_none() {
        Some(NO_IDS)
    } else if !tests_green {
        Some(TESTS_REGRESSED)
    } else if started {
        if !repeated.is_empty() {
            Some(FINDING_REPEATED)
        } else if matches!((tests_total, prev.tests_total), (Some(now), Some(before)) if now < before)
        {
            Some(TESTS_REGRESSED)
        } else if matches!((change_sha256, prev.change_sha256.as_deref()), (Some(now), Some(before)) if now.eq_ignore_ascii_case(before))
        {
            Some(NO_CHANGE)
        } else {
            None
        }
    } else {
        None
    };
    let strikes = if reason.is_some() {
        prev.strikes + 1
    } else {
        0
    };
    let mut seen = prev.seen_ids.clone();
    for id in ids.iter().flatten() {
        if !seen.contains(id) {
            seen.push(id.clone());
        }
    }
    let next = ReviewLoop {
        rounds: prev.rounds + 1,
        strikes,
        open_ids: ids.clone().unwrap_or(prev.open_ids.clone()),
        seen_ids: seen,
        // This round's own values: a round that has none is not compared with an older one.
        tests_total,
        change_sha256: change_sha256.map(str::to_owned),
        last_reason: reason.map(str::to_owned),
        tests_count_checked: count_checked,
        change_checked,
        repeated,
    };
    let mut verdict = match strikes {
        0 => Verdict::Progress,
        1 => Verdict::TryDifferent,
        _ => Verdict::Stuck,
    };
    if verdict != Verdict::Stuck && next.rounds > clamp_max_rounds(max_rounds) {
        verdict = Verdict::CapReached;
    }
    (verdict, next)
}

/// After a direction (the Orchestrator's or the person's): fresh strikes and a fresh round
/// count. The seen ids stay, so the same finding coming back still counts.
pub fn after_direction(l: &ReviewLoop) -> ReviewLoop {
    ReviewLoop {
        rounds: 0,
        strikes: 0,
        last_reason: None,
        repeated: Vec::new(),
        ..l.clone()
    }
}

/// Plain words for a no-progress reason, for the next brief.
pub fn explain(l: &ReviewLoop) -> String {
    match l.last_reason.as_deref() {
        Some(FINDING_REPEATED) => format!(
            "these findings came back unfixed: {}",
            l.repeated.join(", ")
        ),
        Some(TESTS_REGRESSED) => "the tests failed or fewer tests passed than before".into(),
        Some(NO_CHANGE) => "the fix changed nothing".into(),
        Some(NO_IDS) => "the review gave no finding ids, so progress could not be tracked".into(),
        _ => "the review still rejected it".into(),
    }
}

/// The fix brief's instruction after a round without progress.
pub fn different_approach_note(l: &ReviewLoop) -> String {
    format!(
        "The previous fix was rejected: {}. Do not repeat that approach. Step back, find why it did not work, and take a different approach.",
        explain(l)
    )
}

// ── The risk rule for a stuck loop ──────────────────────────────────────────────────────

pub const REVISE: &str = "revise";
pub const KNOWN_ISSUE: &str = "known_issue";
pub const TECH_DEBT: &str = "tech_debt";
pub const WHEN_BACKLOG: &str = "backlog";
pub const WHEN_FIX_NEXT: &str = "fix_next";

pub const IMPACTS: &[&str] = &[
    "data_loss",
    "wrong_results",
    "broken_feature",
    "degraded",
    "cosmetic",
    "internal",
];
pub const PROBABILITIES: &[&str] = &["common", "specific_inputs", "rare", "theoretical"];
pub const SEVERITIES: &[&str] = &["critical", "major", "minor", "trivial"];
const HIGH_IMPACT: &[&str] = &["data_loss", "wrong_results", "broken_feature"];
const LOW_IMPACT: &[&str] = &["cosmetic", "internal"];
const LIKELY: &[&str] = &["common", "specific_inputs"];
pub const MAX_REASON_CHARS: usize = 200;

/// One open finding's risk: closed values and a short reason per axis.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assessment {
    pub impact: String,
    pub probability: String,
    pub severity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workaround: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detectable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reversible: Option<bool>,
    /// An accepted limitation by design.
    #[serde(default)]
    pub by_design: bool,
    #[serde(default)]
    pub impact_reason: String,
    #[serde(default)]
    pub probability_reason: String,
    #[serde(default)]
    pub severity_reason: String,
}

impl Assessment {
    /// A rating from a reply's `assessment` object, or `None` when an axis is not a closed value.
    pub fn read(v: &serde_json::Value) -> Option<Assessment> {
        let closed = |k: &str, allowed: &[&str]| {
            v[k].as_str()
                .map(|x| x.trim().to_ascii_lowercase().replace([' ', '-'], "_"))
                .filter(|x| allowed.contains(&x.as_str()))
        };
        Some(Assessment {
            impact: closed("impact", IMPACTS)?,
            probability: closed("probability", PROBABILITIES)?,
            severity: closed("severity", SEVERITIES)?,
            workaround: v["workaround"].as_bool(),
            detectable: v["detectable"].as_bool(),
            reversible: v["reversible"].as_bool(),
            by_design: v["by_design"].as_bool().unwrap_or(false),
            impact_reason: short(v["impact_reason"].as_str()),
            probability_reason: short(v["probability_reason"].as_str()),
            severity_reason: short(v["severity_reason"].as_str()),
        })
    }
}

/// A reviewer's reason as kept and shown: one line, secrets and local paths redacted
/// ([`super::driver::redacted`]), at most [`MAX_REASON_CHARS`].
fn short(s: Option<&str>) -> String {
    let s = super::driver::redacted(&s.unwrap_or_default().replace(['\r', '\n'], " "));
    s.trim().chars().take(MAX_REASON_CHARS).collect()
}

/// The actions whose level the dial weighs before the Orchestrator settles a stuck review on
/// its own (the cell's `DesktopReviewSettle.ActionFor`, Tamma PR #743).
pub const ACTION_SETTLE_REVISE: &str = "review.settle.revise";
pub const ACTION_SETTLE_ACCEPT_MINOR: &str = "review.settle.accept_minor";
pub const ACTION_SETTLE_ACCEPT_MAJOR: &str = "review.settle.accept_major";
pub const ACTION_SETTLE_ACCEPT_PROTECTED: &str = "review.settle.accept_protected";
/// Categories a finding may be accepted in at the major level (the cell's `WaivableCategories`).
const WAIVABLE_CATEGORIES: &[&str] = &[
    "performance",
    "maintainability",
    "style",
    "test",
    "documentation",
];

/// The settle action for the Orchestrator's choice: a direction (or re-plan) is `revise` (30);
/// done with the findings is `accept_protected` (90) when an open finding is outside the
/// waivable categories or nothing was listed, `accept_major` (60) when one is still open, and
/// `accept_minor` (45) otherwise.
pub fn settle_action(direction: bool, open: &[ReviewIssue]) -> &'static str {
    if direction {
        return ACTION_SETTLE_REVISE;
    }
    let is_open = |i: &ReviewIssue| {
        !super::receipt::CLOSED_SEVERITIES
            .contains(&i.severity.trim().to_ascii_lowercase().as_str())
    };
    let waivable = |i: &ReviewIssue| {
        WAIVABLE_CATEGORIES.contains(&i.category.trim().to_ascii_lowercase().as_str())
    };
    if open.is_empty() || open.iter().any(|i| is_open(i) && !waivable(i)) {
        ACTION_SETTLE_ACCEPT_PROTECTED
    } else if open.iter().any(is_open) {
        ACTION_SETTLE_ACCEPT_MAJOR
    } else {
        ACTION_SETTLE_ACCEPT_MINOR
    }
}

/// An unmet acceptance criterion or a regression: the Orchestrator may not defer it as a known
/// issue or tech debt (the shepherd's conservative ruling, stricter than Tamma PR #743 until the
/// owner rules; the person still may).
pub fn orchestrator_may_not_defer(category: &str) -> bool {
    let c = category.to_ascii_lowercase();
    c.contains("accept") || c.contains("regress")
}

/// A security finding (security, appsec, vulnerability, …): only a person can accept it.
pub fn is_security(category: &str) -> bool {
    let c = category.to_ascii_lowercase();
    c.contains("secur") || c.contains("vuln") || c.contains("appsec")
}

/// A reviewer's severity on the rating's scale. Fails closed: a missing or unknown one is major.
pub fn reviewer_severity(severity: &str) -> &'static str {
    match severity.trim().to_ascii_lowercase().as_str() {
        "critical" | "blocker" => "critical",
        "major" | "high" => "major",
        "minor" | "medium" => "minor",
        "low" | "trivial" | "nit" | "suggestion" | "style" | "info" => "trivial",
        _ => "major",
    }
}

fn severity_rank(s: &str) -> u8 {
    match s {
        "critical" => 0,
        "major" => 1,
        "minor" => 2,
        _ => 3,
    }
}

/// The open findings' ratings with the reviewer's view as a floor: per finding the higher of
/// the rating's and the reviewer's severity counts, and a security finding is critical. `None`
/// when any open finding is unrated: nobody but a person can accept unrated findings.
pub fn assess(open: &[ReviewIssue]) -> Option<Vec<(String, Assessment)>> {
    open.iter()
        .map(|i| {
            let a = i.assessment.clone()?;
            let security = is_security(&i.category);
            let reviewer = if security {
                "critical"
            } else {
                reviewer_severity(&i.severity)
            };
            if severity_rank(reviewer) >= severity_rank(&a.severity) {
                return Some((i.id.clone(), a));
            }
            let why = if security {
                "a security finding".to_owned()
            } else {
                format!("the reviewer rated it {reviewer}")
            };
            let reason = short(Some(&format!(
                "raised from {}: {why}. {}",
                a.severity, a.severity_reason
            )));
            Some((
                i.id.clone(),
                Assessment {
                    severity: reviewer.into(),
                    severity_reason: reason,
                    ..a
                },
            ))
        })
        .collect()
}

/// The reviewer's own view makes this open finding critical: rated critical, or security.
pub fn is_critical_by_reviewer(i: &ReviewIssue) -> bool {
    reviewer_severity(&i.severity) == "critical" || is_security(&i.category)
}

pub fn is_critical(a: &Assessment) -> bool {
    a.severity == "critical"
        || (HIGH_IMPACT.contains(&a.impact.as_str()) && LIKELY.contains(&a.probability.as_str()))
}

/// The option one finding calls for.
pub fn recommend_for(a: &Assessment) -> &'static str {
    if is_critical(a) {
        return REVISE;
    }
    if a.by_design {
        return KNOWN_ISSUE;
    }
    let unlikely = !LIKELY.contains(&a.probability.as_str());
    if LOW_IMPACT.contains(&a.impact.as_str()) && unlikely {
        KNOWN_ISSUE
    } else {
        TECH_DEBT
    }
}

/// The worst finding decides: continue over tech debt over known issue. Unrated: continue.
pub fn recommend(assessed: Option<&[(String, Assessment)]>) -> &'static str {
    let Some(list) = assessed else {
        return REVISE;
    };
    let each: Vec<&str> = list.iter().map(|(_, a)| recommend_for(a)).collect();
    if each.contains(&REVISE) {
        REVISE
    } else if each.contains(&TECH_DEBT) {
        TECH_DEBT
    } else {
        KNOWN_ISSUE
    }
}

/// A priority hint for the backlog: p0 (critical) … p3 (low and unlikely).
pub fn priority_for(a: &Assessment) -> &'static str {
    if is_critical(a) {
        return "p0";
    }
    let likely = LIKELY.contains(&a.probability.as_str());
    if HIGH_IMPACT.contains(&a.impact.as_str())
        || (a.impact == "degraded" && likely)
        || a.severity == "major"
    {
        "p1"
    } else if a.impact == "degraded" || likely {
        "p2"
    } else {
        "p3"
    }
}

/// The worst priority among the findings (p0 is worst).
pub fn priority(assessed: Option<&[(String, Assessment)]>) -> Option<&'static str> {
    assessed?.iter().map(|(_, a)| priority_for(a)).min()
}

/// When a deferred fix should happen: next for a p0 or p1 finding, else the backlog.
pub fn recommend_when(assessed: Option<&[(String, Assessment)]>) -> &'static str {
    match priority(assessed) {
        Some("p0" | "p1") => WHEN_FIX_NEXT,
        _ => WHEN_BACKLOG,
    }
}

/// One line per finding, for a card or an issue body.
pub fn describe(id: &str, a: &Assessment) -> String {
    let mut s = format!(
        "{id}: impact {} ({}); probability {} ({}); severity {} ({})",
        a.impact,
        a.impact_reason,
        a.probability,
        a.probability_reason,
        a.severity,
        a.severity_reason
    );
    match a.workaround {
        Some(true) => s.push_str("; has a workaround"),
        Some(false) => s.push_str("; no workaround"),
        None => {}
    }
    if a.by_design {
        s.push_str("; by design");
    }
    s
}

pub fn option_label(option: &str) -> &'static str {
    match option {
        REVISE => "continue with a direction",
        TECH_DEBT => "defer as tech debt",
        KNOWN_ISSUE => "record as a known issue",
        _ => "no recommendation",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    fn round(
        prev: Option<&ReviewLoop>,
        v: &[&str],
        green: bool,
        tests: Option<u32>,
        change: Option<&str>,
    ) -> (Verdict, ReviewLoop) {
        judge(
            prev,
            Some(&ids(v)),
            green,
            tests,
            change,
            DEFAULT_MAX_ROUNDS,
        )
    }

    #[test]
    fn rounds_that_clear_their_findings_go_on_without_a_limit_below_the_cap() {
        let (v, l) = round(None, &["sum"], true, Some(40), Some("a"));
        assert_eq!(v, Verdict::Progress);
        let (v, l) = round(Some(&l), &["avg"], true, Some(42), Some("b"));
        assert_eq!(v, Verdict::Progress);
        assert!(l.tests_count_checked && l.change_checked);
        let (v, _) = round(Some(&l), &["nan"], true, Some(44), Some("c"));
        assert_eq!(v, Verdict::Progress);
    }

    #[test]
    fn each_no_progress_reason_then_stuck() {
        let (_, l) = round(None, &["sum"], true, Some(40), Some("a"));
        for (v, green, tests, change, reason) in [
            (vec!["sum"], true, Some(41), Some("b"), FINDING_REPEATED),
            (vec!["x"], false, Some(41), Some("b"), TESTS_REGRESSED),
            (vec!["x"], true, Some(39), Some("b"), TESTS_REGRESSED),
            (vec!["x"], true, Some(41), Some("a"), NO_CHANGE),
        ] {
            let (verdict, next) = round(Some(&l), &v, green, tests, change);
            assert_eq!(verdict, Verdict::TryDifferent, "{reason}");
            assert_eq!(next.last_reason.as_deref(), Some(reason));
            let (verdict, _) = round(Some(&next), &["sum"], true, Some(41), Some("c"));
            assert_eq!(verdict, Verdict::Stuck, "{reason}");
        }
        let (verdict, next) = judge(Some(&l), None, true, None, None, 10);
        assert_eq!(
            (verdict, next.last_reason.as_deref()),
            (Verdict::TryDifferent, Some(NO_IDS))
        );
        assert_eq!(
            judge(Some(&next), None, true, None, None, 10).0,
            Verdict::Stuck
        );
    }

    #[test]
    fn a_repeat_then_a_successful_alternative_goes_on() {
        let (_, l) = round(None, &["sum"], true, Some(40), Some("a"));
        let (v, l) = round(Some(&l), &["sum"], true, Some(41), Some("b"));
        assert_eq!(v, Verdict::TryDifferent);
        let (v, l) = round(Some(&l), &["avg"], true, Some(42), Some("c"));
        assert_eq!((v, l.strikes), (Verdict::Progress, 0));
    }

    #[test]
    fn alternating_findings_are_stuck_not_left_to_the_cap() {
        let (_, l) = round(None, &["a"], true, None, None);
        let (_, l) = round(Some(&l), &["b"], true, None, None);
        let (v, l) = round(Some(&l), &["a"], true, None, None);
        assert_eq!(v, Verdict::TryDifferent);
        assert_eq!(round(Some(&l), &["b"], true, None, None).0, Verdict::Stuck);
    }

    #[test]
    fn a_round_without_a_measure_skips_that_check() {
        let (_, l) = round(None, &["a"], true, Some(40), Some("x"));
        let (v, l) = round(Some(&l), &["b"], true, None, None);
        assert_eq!(v, Verdict::Progress);
        assert!(!l.tests_count_checked && !l.change_checked);
        // Not compared with the older round's values either.
        let (v, l) = round(Some(&l), &["c"], true, Some(1), Some("x"));
        assert_eq!(v, Verdict::Progress);
        assert!(!l.tests_count_checked && !l.change_checked);
    }

    #[test]
    fn the_cap_is_a_runaway_guard() {
        let mut l: Option<ReviewLoop> = None;
        for n in 0..3u32 {
            let id = format!("f{n}");
            let (v, next) = judge(
                l.as_ref(),
                Some(&[id]),
                true,
                Some(40 + n),
                Some(&format!("c{n}")),
                2,
            );
            assert_eq!(
                v,
                if n < 2 {
                    Verdict::Progress
                } else {
                    Verdict::CapReached
                },
                "round {n}"
            );
            l = Some(next);
        }
        assert_eq!(clamp_max_rounds(0), 10);
        assert_eq!(clamp_max_rounds(500), 50);
    }

    #[test]
    fn a_direction_starts_the_count_again_but_remembers_the_findings() {
        let (_, l) = round(None, &["sum"], true, None, None);
        let (_, l) = round(Some(&l), &["sum"], true, None, None);
        let fresh = after_direction(&l);
        assert_eq!((fresh.rounds, fresh.strikes), (0, 0));
        assert_eq!(
            round(Some(&fresh), &["sum"], true, None, None).0,
            Verdict::TryDifferent
        );
    }

    fn rated(impact: &str, probability: &str, severity: &str) -> Assessment {
        Assessment {
            impact: impact.into(),
            probability: probability.into(),
            severity: severity.into(),
            workaround: None,
            detectable: None,
            reversible: None,
            by_design: false,
            impact_reason: String::new(),
            probability_reason: String::new(),
            severity_reason: String::new(),
        }
    }

    fn issue(id: &str, severity: &str, category: &str, a: Option<Assessment>) -> ReviewIssue {
        ReviewIssue {
            id: id.into(),
            severity: severity.into(),
            category: category.into(),
            assessment: a,
        }
    }

    #[test]
    fn the_recommendation_and_priority_follow_impact_and_probability() {
        let one = |a: Assessment| vec![("f".to_owned(), a)];
        let critical = one(rated("wrong_results", "common", "major"));
        assert_eq!(recommend(Some(&critical)), REVISE);
        assert_eq!(priority(Some(&critical)), Some("p0"));
        let debt = one(rated("broken_feature", "rare", "minor"));
        assert_eq!(recommend(Some(&debt)), TECH_DEBT);
        assert_eq!(
            (priority(Some(&debt)), recommend_when(Some(&debt))),
            (Some("p1"), WHEN_FIX_NEXT)
        );
        let likely_low = one(rated("cosmetic", "common", "minor"));
        assert_eq!(
            (recommend(Some(&likely_low)), priority(Some(&likely_low))),
            (TECH_DEBT, Some("p2"))
        );
        let low = one(rated("cosmetic", "rare", "trivial"));
        assert_eq!(
            (recommend(Some(&low)), priority(Some(&low))),
            (KNOWN_ISSUE, Some("p3"))
        );
        assert_eq!(recommend_when(Some(&low)), WHEN_BACKLOG);
        let by_design = one(Assessment {
            by_design: true,
            ..rated("degraded", "common", "minor")
        });
        assert_eq!(recommend(Some(&by_design)), KNOWN_ISSUE);
        assert_eq!(recommend(None), REVISE);
    }

    #[test]
    fn the_reviewer_sets_a_floor_and_security_is_critical() {
        let open = vec![
            issue(
                "sql",
                "minor",
                "appsec",
                Some(rated("cosmetic", "theoretical", "trivial")),
            ),
            issue(
                "sum",
                "critical",
                "acceptance",
                Some(rated("degraded", "rare", "minor")),
            ),
            issue(
                "odd",
                "whatever",
                "edge_case",
                Some(rated("internal", "rare", "trivial")),
            ),
            issue(
                "ok",
                "nit",
                "style",
                Some(rated("internal", "rare", "minor")),
            ),
        ];
        let a = assess(&open).unwrap();
        assert_eq!(a[0].1.severity, "critical");
        assert!(a[0]
            .1
            .severity_reason
            .starts_with("raised from trivial: a security finding"));
        assert_eq!(a[1].1.severity, "critical");
        assert_eq!(
            a[2].1.severity, "major",
            "an unknown reviewer severity is major"
        );
        assert_eq!(a[3].1.severity, "minor", "a floor never lowers a rating");
        assert_eq!(recommend(Some(&a)), REVISE);
        assert!(is_critical_by_reviewer(&open[0]) && is_critical_by_reviewer(&open[1]));
        // An unrated open finding: no assessment at all.
        assert!(assess(&[issue("x", "major", "plan", None)]).is_none());
    }

    #[test]
    fn a_rating_reads_closed_values_and_short_reasons() {
        let v = serde_json::json!({"impact": "Wrong Results", "probability": "rare", "severity": "major",
            "workaround": true, "impact_reason": "x".repeat(500), "by_design": false});
        let a = Assessment::read(&v).unwrap();
        assert_eq!(a.impact, "wrong_results");
        assert_eq!(a.impact_reason.chars().count(), MAX_REASON_CHARS);
        assert!(describe("sum", &a).contains("has a workaround"));
        assert!(Assessment::read(
            &serde_json::json!({"impact": "huge", "probability": "rare", "severity": "major"})
        )
        .is_none());
    }

    fn open(severity: &str, category: &str) -> ReviewIssue {
        ReviewIssue {
            id: "f".into(),
            severity: severity.into(),
            category: category.into(),
            assessment: None,
        }
    }

    /// The cell's `ActionFor`: a direction is `revise`; accepting is weighed by what stays open.
    #[test]
    fn the_settle_action_follows_what_stays_open() {
        assert_eq!(
            settle_action(true, &[open("major", "acceptance")]),
            ACTION_SETTLE_REVISE
        );
        assert_eq!(settle_action(false, &[]), ACTION_SETTLE_ACCEPT_PROTECTED);
        assert_eq!(
            settle_action(false, &[open("major", "plan")]),
            ACTION_SETTLE_ACCEPT_PROTECTED
        );
        assert_eq!(
            settle_action(false, &[open("major", "Performance")]),
            ACTION_SETTLE_ACCEPT_MAJOR
        );
        assert_eq!(
            settle_action(false, &[open("minor", "plan"), open("nit", "style")]),
            ACTION_SETTLE_ACCEPT_MINOR
        );
    }

    #[test]
    fn acceptance_and_regression_findings_are_not_the_orchestrators_to_defer() {
        for c in [
            "acceptance",
            "Acceptance_Criteria",
            "regression",
            "regressed",
        ] {
            assert!(orchestrator_may_not_defer(c), "{c}");
        }
        for c in ["plan", "performance", "security"] {
            assert!(!orchestrator_may_not_defer(c), "{c}");
        }
    }

    #[test]
    fn a_vulnerability_is_a_security_finding() {
        for c in [
            "security",
            "AppSec",
            "vuln",
            "vulnerability",
            "Vulnerabilities",
        ] {
            assert!(is_security(c), "{c}");
        }
        for c in ["plan", "acceptance", "performance"] {
            assert!(!is_security(c), "{c}");
        }
    }

    #[test]
    fn the_round_cap_is_kept_to_one_through_fifty() {
        assert_eq!(clamp_max_rounds(0), DEFAULT_MAX_ROUNDS);
        assert_eq!(clamp_max_rounds(1), 1);
        assert_eq!(clamp_max_rounds(50), 50);
        assert_eq!(clamp_max_rounds(51), 50);
        assert_eq!(clamp_max_rounds(u32::MAX), 50);
    }
}
