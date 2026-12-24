//! Claude reports session-wide numbers: on a resumed session, `total_cost_usd` and every
//! `modelUsage` entry (its tokens and its `costUSD`) span the session's earlier turns too. The
//! hub keeps what each session had reported after its last settled turn (a [`ClaudeBaseline`])
//! and turns the next turn's numbers into that turn's share. Only a baseline that is really
//! lost (evicted, cleared on a credential change, or overtaken by lower counters) leaves a
//! turn's share unknown; then none of its numbers is recorded or priced as the turn's.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::cost::Micros;
use crate::driver::{ModelTokenUsage, TokenUsage, TurnOutcome, UsageReported};
use crate::turn_usage::SessionTotals;

/// Sessions kept per account: a storage floor, not a policy. Eviction takes the session whose
/// last turn was dispatched or settled longest ago; an evicted session's next turn is recorded
/// with [`SessionTotals::BaselineUnknown`], never charged the session's total.
pub(crate) const MAX_SESSIONS_PER_ACCOUNT: usize = 4096;

/// How long a session's baseline is kept after its last turn: a storage floor, not a policy.
/// Claude Code deletes a session's local transcript after `cleanupPeriodDays` (30 by default),
/// after which the session can no longer be resumed; this keeps `state.json` from holding
/// baselines no turn will use.
pub(crate) const MAX_SESSION_AGE_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// What one Claude session had reported in total after its last settled turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ClaudeBaseline {
    pub(crate) cost_micros: Micros,
    /// Per-model tokens (`modelUsage`); `None` when unknown (a turn with no per-model split, or
    /// a baseline saved before tokens were kept).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) models: Option<BTreeMap<String, TokenUsage>>,
    /// When the session's last turn was dispatched or settled, in the account's order.
    pub(crate) seq: u64,
    /// When that was (ms). `0` in state saved before it was kept: stamped on load.
    #[serde(default)]
    pub(crate) at_ms: i64,
    /// A turn was dispatched on the session after these totals and has not settled with a
    /// total (interrupted, or failed with nothing reported): the next total includes its spend.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) unsettled: bool,
}

impl ClaudeBaseline {
    /// A baseline with only a cost total, as state saved before tokens were kept holds.
    pub(crate) fn cost_only(cost_micros: Micros) -> Self {
        ClaudeBaseline {
            cost_micros,
            models: None,
            seq: 0,
            at_ms: 0,
            unsettled: false,
        }
    }

    /// The session totals the result reported (see [`TurnOutcome::session_report`]): a
    /// `total_cost_usd`, with each model's tokens when it gave them.
    fn reported(outcome: &TurnOutcome) -> Option<Self> {
        let report = outcome.session_report.as_ref()?;
        Some(ClaudeBaseline {
            models: baseline_models(per_model(&report.models)),
            ..ClaudeBaseline::cost_only(report.cost_micros?)
        })
    }

    /// Raises the baseline to at least what the turn recorded as its own, per model and for
    /// cost: a resume charged the rise over a lower baseline would pay for that twice (a message
    /// streamed after the last result, say). A turn that recorded a cost but no total seeds the
    /// baseline with it.
    fn at_least(baseline: Option<Self>, cost: Option<Micros>, models: ModelTotals) -> Option<Self> {
        let recorded = baseline_models(models);
        let cost_micros = match (baseline.as_ref().map(|b| b.cost_micros), cost) {
            (Some(a), Some(b)) => a.max(b),
            (a, b) => a.or(b)?,
        };
        let models = match (baseline.and_then(|b| b.models), recorded) {
            (Some(mut models), Some(recorded)) => {
                for (model, usage) in recorded {
                    let kept = models.entry(model).or_default();
                    *kept = max(*kept, usage);
                }
                Some(models)
            }
            (a, b) => a.or(b),
        };
        Some(ClaudeBaseline {
            models,
            ..ClaudeBaseline::cost_only(cost_micros)
        })
    }

    /// Raises the cost to at least `cost`, what the turn's record priced it at.
    pub(crate) fn cost_at_least(&mut self, cost: Micros) {
        self.cost_micros = self.cost_micros.max(cost);
    }
}

fn baseline_models(models: ModelTotals) -> Option<BTreeMap<String, TokenUsage>> {
    (!models.is_empty()).then(|| {
        models
            .into_iter()
            .map(|(model, (usage, _))| (model, usage))
            .collect()
    })
}

/// Whether the turn started a session, resumed one and got another back, or continued it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Session {
    New,
    Changed,
    Continued,
}

/// Turns the session numbers `outcome` reports into the turn's, in place, and gives what to
/// keep as the session's baseline for its next turn (`None`: nothing reliable to keep).
pub(crate) fn settle(
    session: Session,
    prior: Option<&ClaudeBaseline>,
    outcome: &mut TurnOutcome,
) -> (SessionTotals, Option<ClaudeBaseline>) {
    let reported = ClaudeBaseline::reported(outcome);
    match session {
        Session::New => {
            own_session(outcome);
            let baseline = recorded_floor(reported, outcome);
            (SessionTotals::TurnOwn, baseline)
        }
        // Another session may carry history: its numbers seed that session's baseline, and
        // the turn is an estimate from its tokens.
        Session::Changed => {
            own_session(outcome);
            let baseline = recorded_floor(reported, outcome);
            session_changed(outcome);
            (SessionTotals::SessionChanged, baseline)
        }
        Session::Continued => {
            let totals = take_share(prior, outcome);
            let baseline = match (totals, prior) {
                (SessionTotals::Delta { .. }, Some(prior)) => {
                    reported.map(|baseline| baseline.carrying(prior, outcome))
                }
                // A lost or disagreeing baseline is reseeded from what the session reports.
                _ => reported,
            };
            (totals, baseline)
        }
    }
}

fn recorded_floor(reported: Option<ClaudeBaseline>, outcome: &TurnOutcome) -> Option<ClaudeBaseline> {
    ClaudeBaseline::at_least(
        reported,
        outcome.reported_cost_micros,
        per_model(&outcome.model_usage),
    )
}

impl ClaudeBaseline {
    /// A model the result does not report has not gone away: its counters are `prior`'s, plus
    /// what it streamed this turn (`shared`, the turn's share as [`take_share`] left it).
    fn carrying(mut self, prior: &ClaudeBaseline, shared: &TurnOutcome) -> Self {
        let Some(models) = self.models.as_mut() else {
            return self;
        };
        let before = prior.models.clone().unwrap_or_default();
        let streamed = per_model(&shared.model_usage);
        let absent: BTreeSet<&String> = before
            .keys()
            .chain(streamed.keys())
            .filter(|model| !models.contains_key(*model))
            .collect();
        for model in absent {
            let earlier = before.get(model).copied().unwrap_or_default();
            let own = streamed.get(model).map(|(usage, _)| *usage).unwrap_or_default();
            models.insert(model.clone(), plus(earlier, own));
        }
        self
    }
}

/// Each model's summed tokens and which kinds were reported.
type ModelTotals = BTreeMap<String, (TokenUsage, Option<UsageReported>)>;

/// Each model's tokens, summed over its entries: a model can have several (a costed entry and
/// an uncovered remainder, say).
fn per_model(entries: &[ModelTokenUsage]) -> ModelTotals {
    let mut models = ModelTotals::new();
    for entry in entries {
        let (usage, reported) = models.entry(entry.model.clone()).or_default();
        *usage = plus(*usage, entry.usage);
        *reported = match (*reported, entry.reported) {
            (Some(a), Some(b)) => Some(a.union(b)),
            (a, b) => a.or(b),
        };
    }
    models
}

/// The session's running totals as the last result reported them
/// ([`TurnOutcome::session_report`]). An outcome with no report has none: its numbers are the
/// turn's, never the session's.
fn session_numbers(outcome: &TurnOutcome) -> (Option<Micros>, ModelTotals) {
    match &outcome.session_report {
        Some(report) => (report.cost_micros, per_model(&report.models)),
        None => (None, ModelTotals::new()),
    }
}

/// A new session's numbers are the turn's own. With several results in the turn, the last
/// result's running totals are the turn's per-model numbers, not the sum of every result's.
/// A single result's numbers stay as the driver reconciled them with the streamed messages.
fn own_session(outcome: &mut TurnOutcome) {
    let Some(report) = outcome
        .session_report
        .as_ref()
        .filter(|r| r.results > 1 && !r.models.is_empty())
    else {
        return;
    };
    outcome.model_usage = report.models.clone();
    outcome.usage = outcome
        .model_usage
        .iter()
        .fold(TokenUsage::default(), |sum, entry| plus(sum, entry.usage));
}

/// Turns a continued session's numbers into this turn's share of them, given the session's
/// baseline. The cost share needs a reported `total_cost_usd` at least the baseline's; the
/// token share needs a per-model baseline that no counter has gone below. A turn with no
/// baseline, a lower total or lower counters is [`SessionTotals::BaselineUnknown`]; one with
/// no total is [`SessionTotals::TotalNotReported`], its spend left for the session's next
/// total (see [`forget`]). A share that the results' own figures contradict is
/// [`SessionTotals::CountersDisagree`] (see [`own_figures_disagree`]). A cost share without a
/// per-model baseline keeps the cost and drops only the tokens.
pub(crate) fn take_share(
    prior: Option<&ClaudeBaseline>,
    outcome: &mut TurnOutcome,
) -> SessionTotals {
    let Some(prior) = prior else {
        forget(outcome);
        return SessionTotals::BaselineUnknown;
    };
    let (total, now) = session_numbers(outcome);
    let Some(total) = total else {
        forget(outcome);
        return SessionTotals::TotalNotReported;
    };
    let Some(cost) = total.checked_sub(prior.cost_micros).filter(|d| *d >= 0) else {
        forget(outcome);
        return SessionTotals::BaselineUnknown;
    };
    if !now.is_empty()
        && prior
            .models
            .as_ref()
            .is_some_and(|before| counters_restarted(before, &now))
    {
        forget(outcome);
        return SessionTotals::BaselineUnknown;
    }
    if own_figures_disagree(outcome, prior, cost, &now) {
        forget(outcome);
        return SessionTotals::CountersDisagree;
    }
    if !now.is_empty() {
        match &prior.models {
            None => forget_tokens(outcome),
            Some(before) => {
                // One entry per model, its share. A model's `costUSD` is its session total:
                // the turn's cost goes on the turn. A model with no share this turn is dropped.
                // A model the result does not report only streamed: its tokens are the turn's.
                let streamed: Vec<ModelTokenUsage> = per_model(&outcome.model_usage)
                    .into_iter()
                    .filter(|(model, _)| !now.contains_key(model))
                    .map(|(model, (usage, reported))| ModelTokenUsage {
                        model,
                        usage,
                        reported,
                        reported_cost_micros: None,
                    })
                    .collect();
                outcome.model_usage = now
                    .into_iter()
                    .map(|(model, (usage, reported))| {
                        let earlier = before.get(&model).copied().unwrap_or_default();
                        ModelTokenUsage {
                            usage: minus(usage, earlier),
                            model,
                            reported,
                            reported_cost_micros: None,
                        }
                    })
                    .chain(streamed)
                    .filter(|entry| entry.usage.total() > 0)
                    .collect();
                outcome.model_usage.sort_by(|a, b| a.model.cmp(&b.model));
                outcome.usage = outcome
                    .model_usage
                    .iter()
                    .fold(TokenUsage::default(), |sum, entry| plus(sum, entry.usage));
            }
        }
    }
    outcome.reported_cost_micros = Some(cost);
    SessionTotals::Delta {
        includes_unsettled: prior.unsettled,
    }
}

/// Whether the figures each result gave for itself (`model_usage_since_last_result`) disagree
/// with the share worked out from the session totals: the session's counters started over and
/// outgrew the baseline, say, so the rise over it is not the turn's. Checked only when every
/// result of the turn gave them and no result is missing between them; tokens must match per
/// model, and the cost within its rounding to micro-dollars.
fn own_figures_disagree(
    outcome: &TurnOutcome,
    prior: &ClaudeBaseline,
    cost: Micros,
    now: &ModelTotals,
) -> bool {
    let Some(report) = outcome.session_report.as_ref() else {
        return false;
    };
    let (Some(since_last), Some((first, last))) = (&report.since_last, report.result_indices)
    else {
        return false;
    };
    if last.checked_sub(first).and_then(|d| d.checked_add(1)) != Some(u64::from(report.results)) {
        return false;
    }
    let own = per_model(since_last);
    let own_cost: Option<Micros> = since_last
        .iter()
        .filter(|entry| entry.usage.total() > 0 || entry.reported_cost_micros.is_some())
        .map(|entry| entry.reported_cost_micros)
        .sum();
    // Each figure was rounded to a micro-dollar on its own.
    let rounding = Micros::try_from(since_last.len().saturating_add(2)).unwrap_or(Micros::MAX);
    if own_cost.is_some_and(|own_cost| own_cost.abs_diff(cost) > rounding.unsigned_abs()) {
        return true;
    }
    let Some(before) = prior.models.as_ref() else {
        return false;
    };
    let share = |model: &str| {
        let now = now.get(model).map(|(usage, _)| *usage).unwrap_or_default();
        minus(now, before.get(model).copied().unwrap_or_default())
    };
    let own_usage = |model: &str| own.get(model).map(|(usage, _)| *usage).unwrap_or_default();
    now.keys().chain(own.keys()).any(|model| {
        let (share, own) = (share(model), own_usage(model));
        (
            share.input_tokens,
            share.output_tokens,
            share.cached_input_tokens,
            share.cache_write_input_tokens,
        ) != (
            own.input_tokens,
            own.output_tokens,
            own.cached_input_tokens,
            own.cache_write_input_tokens,
        )
    })
}

/// A session that answered under a new id (a fork or a reset) may carry its history: its total
/// is never charged as exact. Its tokens stay, to be priced per model as an estimate.
pub(crate) fn session_changed(outcome: &mut TurnOutcome) {
    outcome.reported_cost_micros = None;
    outcome.reported_cost_is_incremental = false;
    for entry in &mut outcome.model_usage {
        entry.reported_cost_micros = None;
    }
}

/// Drops numbers that span earlier turns of the session: nothing of them is the turn's own.
pub(crate) fn forget(outcome: &mut TurnOutcome) {
    outcome.reported_cost_micros = None;
    outcome.reported_cost_is_incremental = false;
    forget_tokens(outcome);
}

fn forget_tokens(outcome: &mut TurnOutcome) {
    outcome.usage = TokenUsage::default();
    outcome.usage_reported = None;
    outcome.model_usage.clear();
}

/// Whether a model's summed counters are below the baseline's (the session's counters started
/// over). A model the turn does not report is no sign of that: it may only have streamed.
fn counters_restarted(before: &BTreeMap<String, TokenUsage>, now: &ModelTotals) -> bool {
    now.iter().any(|(model, (now, _))| {
        let earlier = before.get(model).copied().unwrap_or_default();
        now.input_tokens < earlier.input_tokens
            || now.output_tokens < earlier.output_tokens
            || now.cached_input_tokens < earlier.cached_input_tokens
            || now.cache_write_input_tokens < earlier.cache_write_input_tokens
            || now.reasoning_tokens < earlier.reasoning_tokens
    })
}

/// Drops sessions untouched for [`MAX_SESSION_AGE_MS`], then evicts the sessions touched
/// longest ago, down to the cap.
pub(crate) fn cap(sessions: &mut BTreeMap<String, ClaudeBaseline>, now_ms: i64) {
    sessions.retain(|_, baseline| now_ms.saturating_sub(baseline.at_ms) <= MAX_SESSION_AGE_MS);
    let mut by_age: Vec<(u64, String)> = sessions
        .iter()
        .map(|(session, baseline)| (baseline.seq, session.clone()))
        .collect();
    by_age.sort();
    let excess = sessions.len().saturating_sub(MAX_SESSIONS_PER_ACCOUNT);
    for (_, session) in by_age.into_iter().take(excess) {
        sessions.remove(&session);
    }
}

fn minus(a: TokenUsage, b: TokenUsage) -> TokenUsage {
    TokenUsage {
        input_tokens: a.input_tokens.saturating_sub(b.input_tokens),
        output_tokens: a.output_tokens.saturating_sub(b.output_tokens),
        cached_input_tokens: a.cached_input_tokens.saturating_sub(b.cached_input_tokens),
        reasoning_tokens: a.reasoning_tokens.saturating_sub(b.reasoning_tokens),
        cache_write_input_tokens: a
            .cache_write_input_tokens
            .saturating_sub(b.cache_write_input_tokens),
    }
}

fn max(a: TokenUsage, b: TokenUsage) -> TokenUsage {
    TokenUsage {
        input_tokens: a.input_tokens.max(b.input_tokens),
        output_tokens: a.output_tokens.max(b.output_tokens),
        cached_input_tokens: a.cached_input_tokens.max(b.cached_input_tokens),
        reasoning_tokens: a.reasoning_tokens.max(b.reasoning_tokens),
        cache_write_input_tokens: a.cache_write_input_tokens.max(b.cache_write_input_tokens),
    }
}

fn plus(a: TokenUsage, b: TokenUsage) -> TokenUsage {
    TokenUsage {
        input_tokens: a.input_tokens.saturating_add(b.input_tokens),
        output_tokens: a.output_tokens.saturating_add(b.output_tokens),
        cached_input_tokens: a.cached_input_tokens.saturating_add(b.cached_input_tokens),
        reasoning_tokens: a.reasoning_tokens.saturating_add(b.reasoning_tokens),
        cache_write_input_tokens: a
            .cache_write_input_tokens
            .saturating_add(b.cache_write_input_tokens),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;
    use crate::drivers::harness::claude_result_from_value;

    const NOW: i64 = 100 * 24 * 60 * 60 * 1000;

    fn aged(seq: u64) -> ClaudeBaseline {
        ClaudeBaseline {
            seq,
            at_ms: NOW,
            ..ClaudeBaseline::cost_only(1)
        }
    }

    #[test]
    fn the_cap_evicts_the_session_touched_longest_ago_not_the_first_by_name() {
        let mut sessions: BTreeMap<String, ClaudeBaseline> = (0..MAX_SESSIONS_PER_ACCOUNT)
            .map(|n| (format!("s-{n:04}"), aged(n as u64 + 2)))
            .collect();
        // The live session sorts first and is not the oldest: "zz-old" is.
        sessions.insert("aa-live".into(), aged(MAX_SESSIONS_PER_ACCOUNT as u64 + 2));
        sessions.insert("zz-old".into(), aged(1));
        cap(&mut sessions, NOW);
        assert_eq!(sessions.len(), MAX_SESSIONS_PER_ACCOUNT);
        assert!(sessions.contains_key("aa-live"));
        assert!(!sessions.contains_key("zz-old"));
        assert!(!sessions.contains_key("s-0000"));
    }

    #[test]
    fn sessions_untouched_past_the_age_limit_are_dropped() {
        let at = |at_ms| ClaudeBaseline { at_ms, ..aged(1) };
        let mut sessions: BTreeMap<String, ClaudeBaseline> = [
            ("stale".to_owned(), at(NOW - MAX_SESSION_AGE_MS - 1)),
            ("edge".to_owned(), at(NOW - MAX_SESSION_AGE_MS)),
            ("live".to_owned(), at(NOW)),
        ]
        .into_iter()
        .collect();
        cap(&mut sessions, NOW);
        assert_eq!(
            sessions.keys().map(String::as_str).collect::<Vec<_>>(),
            ["edge", "live"]
        );
    }

    fn tokens(output: u64) -> TokenUsage {
        TokenUsage {
            output_tokens: output,
            ..TokenUsage::default()
        }
    }

    fn haiku(output: u64) -> BTreeMap<String, TokenUsage> {
        let mut models = BTreeMap::new();
        models.insert("claude-haiku-4-5".to_owned(), tokens(output));
        models
    }

    /// A Claude `result` frame: `total` is its `total_cost_usd` (left out when `None`), each
    /// model line its output tokens and `costUSD`.
    fn frame(total: Option<f64>, models: &[(&str, u64, Option<f64>)]) -> Value {
        let lines: serde_json::Map<String, Value> = models
            .iter()
            .map(|(model, output, cost)| {
                let mut line = json!({"inputTokens": 0, "outputTokens": output});
                if let Some(cost) = cost {
                    line["costUSD"] = json!(cost);
                }
                ((*model).to_owned(), line)
            })
            .collect();
        let mut frame = json!({
            "type": "result", "subtype": "success", "is_error": false, "result": "done",
            "session_id": "s-1", "usage": {"input_tokens": 0, "output_tokens": 0},
            "modelUsage": lines
        });
        if let Some(total) = total {
            frame["total_cost_usd"] = json!(total);
        }
        frame
    }

    fn result(total: Option<f64>, models: &[(&str, u64, Option<f64>)]) -> TurnOutcome {
        claude_result_from_value(&frame(total, models)).unwrap()
    }

    fn haiku_result(total: f64, output: u64) -> TurnOutcome {
        result(Some(total), &[("claude-haiku-4-5", output, Some(total))])
    }

    fn share(entries: &[(&str, u64)]) -> Vec<ModelTokenUsage> {
        entries
            .iter()
            .map(|(model, output)| ModelTokenUsage {
                model: (*model).to_owned(),
                usage: tokens(*output),
                reported: None,
                reported_cost_micros: None,
            })
            .collect()
    }

    fn shared(outcome: &TurnOutcome) -> Vec<(String, u64)> {
        outcome
            .model_usage
            .iter()
            .map(|e| (e.model.clone(), e.usage.output_tokens))
            .collect()
    }

    fn continued(prior: &ClaudeBaseline, outcome: &mut TurnOutcome) -> ClaudeBaseline {
        let (totals, baseline) = settle(Session::Continued, Some(prior), outcome);
        assert!(
            matches!(totals, SessionTotals::Delta { .. }),
            "{totals:?}"
        );
        baseline.expect("a continued session keeps its totals")
    }

    #[test]
    fn a_cost_only_baseline_keeps_the_cost_share_and_drops_the_tokens() {
        let prior = ClaudeBaseline::cost_only(500_000);
        let mut outcome = haiku_result(0.8, 9_000);
        assert_eq!(
            take_share(Some(&prior), &mut outcome),
            SessionTotals::Delta {
                includes_unsettled: false
            }
        );
        assert_eq!(outcome.reported_cost_micros, Some(300_000));
        assert!(outcome.model_usage.is_empty());
        assert_eq!(outcome.usage_reported, None);
    }

    #[test]
    fn a_lower_total_or_counter_gives_no_share() {
        let prior = ClaudeBaseline {
            models: Some(haiku(1_000)),
            ..ClaudeBaseline::cost_only(900_000)
        };
        for (total, output) in [(0.8, 9_000), (0.95, 999)] {
            let mut outcome = haiku_result(total, output);
            assert_eq!(
                take_share(Some(&prior), &mut outcome),
                SessionTotals::BaselineUnknown,
                "total {total}, output {output}"
            );
            assert_eq!(outcome.reported_cost_micros, None);
            assert!(outcome.model_usage.is_empty());
        }
        let mut outcome = haiku_result(0.95, 9_000);
        let unsettled = ClaudeBaseline {
            unsettled: true,
            ..prior
        };
        assert_eq!(
            take_share(Some(&unsettled), &mut outcome),
            SessionTotals::Delta {
                includes_unsettled: true
            }
        );
        assert_eq!(outcome.reported_cost_micros, Some(50_000));
        assert_eq!(outcome.usage.output_tokens, 8_000);
        assert_eq!(outcome.model_usage[0].reported_cost_micros, None);
    }

    #[test]
    fn a_turn_with_no_total_and_a_baseline_is_not_a_lost_baseline() {
        let prior = ClaudeBaseline {
            models: Some(haiku(1_000)),
            ..ClaudeBaseline::cost_only(900_000)
        };
        let mut outcome = result(None, &[("claude-haiku-4-5", 9_000, Some(0.95))]);
        assert_eq!(
            take_share(Some(&prior), &mut outcome),
            SessionTotals::TotalNotReported
        );
        assert_eq!(outcome.reported_cost_micros, None);
        assert!(outcome.model_usage.is_empty());
        let mut outcome = haiku_result(0.95, 9_000);
        assert_eq!(
            take_share(None, &mut outcome),
            SessionTotals::BaselineUnknown
        );
    }

    /// Numbers that did not come from a result are the turn's, never the session's totals.
    #[test]
    fn an_outcome_with_no_result_reports_no_session_totals() {
        let mut outcome = haiku_result(0.95, 9_000);
        outcome.session_report = None;
        let prior = ClaudeBaseline::cost_only(900_000);
        assert_eq!(
            settle(Session::Continued, Some(&prior), &mut outcome),
            (SessionTotals::TotalNotReported, None)
        );
    }

    /// A model can have a costed entry and an uncovered remainder: its counters are their sum,
    /// in the baseline and in the share.
    #[test]
    fn a_models_entries_are_summed_in_the_baseline_and_the_share() {
        // `[1m]` names the same model: Claude reports its long-context calls on their own line.
        let haiku_lines = |costed, remainder, total| {
            result(
                Some(total),
                &[
                    ("claude-haiku-4-5", costed, Some(total)),
                    ("claude-haiku-4-5[1m]", remainder, None),
                ],
            )
        };
        let mut first = haiku_lines(1_000, 200, 0.3);
        assert_eq!(first.model_usage.len(), 2, "{:?}", first.model_usage);
        let (_, prior) = settle(Session::New, None, &mut first);
        let prior = prior.unwrap();
        assert_eq!(prior.models, Some(haiku(1_200)));
        let mut outcome = haiku_lines(3_000, 500, 0.7);
        continued(&prior, &mut outcome);
        assert_eq!(outcome.model_usage, share(&[("claude-haiku-4-5", 2_300)]));
        assert_eq!(outcome.usage.output_tokens, 2_300);
        assert_eq!(outcome.reported_cost_micros, Some(400_000));
        // A remainder smaller than before is no restart while the model's sum still grew.
        let mut outcome = haiku_lines(3_600, 100, 0.8);
        continued(&prior, &mut outcome);
        assert_eq!(outcome.usage.output_tokens, 2_500);
    }

    /// A model that only streamed (no `modelUsage` line) shares what it streamed. A model a
    /// result leaves out has not gone away: when it is back, it shares only its rise.
    #[test]
    fn a_model_absent_from_a_result_keeps_its_counters_for_when_it_is_back() {
        let prior = ClaudeBaseline {
            models: Some(haiku(1_000)),
            ..ClaudeBaseline::cost_only(300_000)
        };
        let mut outcome = crate::drivers::claude::tests::outcome_of_frames(vec![
            json!({
                "type": "assistant", "session_id": "s-1", "requestId": "req-1",
                "parent_tool_use_id": "toolu-1",
                "message": {
                    "id": "msg-1", "model": "claude-sonnet-4-5",
                    "usage": {"input_tokens": 0, "output_tokens": 400},
                    "content": [{"type": "text", "text": "helper"}]
                }
            }),
            frame(Some(0.5), &[("claude-haiku-4-5", 1_500, Some(0.5))]),
        ])
        .unwrap();
        let baseline = continued(&prior, &mut outcome);
        assert_eq!(
            shared(&outcome),
            [
                ("claude-haiku-4-5".to_owned(), 500),
                ("claude-sonnet-4-5".to_owned(), 400)
            ]
        );
        assert_eq!(outcome.reported_cost_micros, Some(200_000));
        let mut next = haiku_result(0.6, 1_800);
        let baseline = continued(&baseline, &mut next);
        assert_eq!(shared(&next), [("claude-haiku-4-5".to_owned(), 300)]);
        let mut back = result(
            Some(0.7),
            &[
                ("claude-haiku-4-5", 1_800, Some(0.6)),
                ("claude-sonnet-4-5", 700, Some(0.1)),
            ],
        );
        continued(&baseline, &mut back);
        assert_eq!(shared(&back), [("claude-sonnet-4-5".to_owned(), 300)]);
        assert_eq!(back.reported_cost_micros, Some(100_000));
    }

    /// A message streamed after the turn's last result is in what the turn recorded, and in
    /// the session's next totals: the baseline holds it, so the resume does not share it again.
    #[test]
    fn a_new_sessions_baseline_holds_what_streamed_after_its_last_result() {
        let mut outcome = crate::drivers::claude::tests::outcome_of_frames(vec![
            frame(Some(0.1), &[("claude-haiku-4-5", 1_000, Some(0.1))]),
            json!({
                "type": "assistant", "session_id": "s-1", "requestId": "req-9",
                "message": {
                    "id": "msg-9", "model": "claude-haiku-4-5",
                    "usage": {"input_tokens": 0, "output_tokens": 200},
                    "content": [{"type": "text", "text": "more"}]
                }
            }),
        ])
        .unwrap();
        let (totals, baseline) = settle(Session::New, None, &mut outcome);
        assert_eq!(totals, SessionTotals::TurnOwn);
        assert_eq!(outcome.usage.output_tokens, 1_200);
        let baseline = baseline.unwrap();
        assert_eq!(baseline.models, Some(haiku(1_200)));
        let mut resumed = haiku_result(0.15, 1_500);
        continued(&baseline, &mut resumed);
        assert_eq!(shared(&resumed), [("claude-haiku-4-5".to_owned(), 300)]);
    }

    /// The two results recorded from one real Claude process: the second's
    /// `model_usage_since_last_result` is its own spend, `modelUsage` the running totals.
    fn recorded() -> Vec<Value> {
        include_str!("../tests/fixtures/claude-two-results.jsonl")
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// The recorded second result, as a resumed process's first: its own figures are the
    /// recorded ones, and its running totals have `haiku_4_5` as Claude's
    /// (input, output, cache read, cache write, cost) for `claude-haiku-4-5`.
    fn resumed_frame(haiku_4_5: (u64, u64, u64, u64, f64), total: f64) -> Value {
        let mut next = recorded()[1].clone();
        next["result_index"] = json!(0);
        next["total_cost_usd"] = json!(total);
        let (input, output, read, write, cost) = haiku_4_5;
        let line = &mut next["modelUsage"]["claude-haiku-4-5"];
        line["inputTokens"] = json!(input);
        line["outputTokens"] = json!(output);
        line["cacheReadInputTokens"] = json!(read);
        line["cacheCreationInputTokens"] = json!(write);
        line["costUSD"] = json!(cost);
        next
    }

    #[test]
    fn a_resume_whose_own_figures_match_its_share_is_charged_the_share() {
        let mut first = claude_result_from_value(&recorded()[0]).unwrap();
        let (_, baseline) = settle(Session::New, None, &mut first);
        let baseline = baseline.unwrap();
        // The recorded totals: the first result's plus the second's own figures.
        let mut resumed = claude_result_from_value(&resumed_frame(
            (20, 193, 7_302, 7_502, 0.016_719_2),
            0.016_850_5,
        ))
        .unwrap();
        continued(&baseline, &mut resumed);
        assert_eq!(resumed.reported_cost_micros, Some(1_340));
        let own = resumed.model_usage[0].usage;
        assert_eq!(
            (
                own.input_tokens,
                own.output_tokens,
                own.cached_input_tokens,
                own.cache_write_input_tokens
            ),
            (10, 40, 7_302, 200)
        );
    }

    /// The session's counters started over and outgrew the baseline: the rise over it is not
    /// what the result says it spent, so nothing is counted, and the totals reseed the baseline.
    #[test]
    fn a_resume_whose_own_figures_contradict_its_share_is_unknown_and_reseeds() {
        let mut first = claude_result_from_value(&recorded()[0]).unwrap();
        let (_, baseline) = settle(Session::New, None, &mut first);
        let baseline = baseline.unwrap();
        let mut resumed = claude_result_from_value(&resumed_frame(
            (20, 400, 7_302, 7_502, 0.030_000_0),
            0.030_131_3,
        ))
        .unwrap();
        let (totals, reseeded) = settle(Session::Continued, Some(&baseline), &mut resumed);
        assert_eq!(totals, SessionTotals::CountersDisagree);
        assert_eq!(resumed.reported_cost_micros, None);
        assert!(resumed.model_usage.is_empty());
        assert_eq!(resumed.usage, TokenUsage::default());
        let reseeded = reseeded.unwrap();
        assert_eq!(reseeded.cost_micros, 30_131);
        assert_eq!(
            reseeded.models.unwrap()["claude-haiku-4-5"].output_tokens,
            400
        );
        // The cost alone can contradict the share too.
        let mut resumed = claude_result_from_value(&resumed_frame(
            (20, 193, 7_302, 7_502, 0.016_719_2),
            0.020_000_0,
        ))
        .unwrap();
        assert_eq!(
            take_share(Some(&baseline), &mut resumed),
            SessionTotals::CountersDisagree
        );
    }

    /// With a result missing between the turn's first and last, their own figures do not
    /// cover the turn: nothing is checked against them.
    #[test]
    fn own_figures_with_a_result_missing_are_not_checked() {
        let mut first = claude_result_from_value(&recorded()[0]).unwrap();
        let (_, baseline) = settle(Session::New, None, &mut first);
        let mut resumed = claude_result_from_value(&resumed_frame(
            (20, 400, 7_302, 7_502, 0.030_000_0),
            0.030_131_3,
        ))
        .unwrap();
        if let Some(report) = resumed.session_report.as_mut() {
            report.result_indices = Some((0, 2));
            report.results = 2;
        }
        continued(&baseline.unwrap(), &mut resumed);
        assert_eq!(resumed.usage.output_tokens, 247);
    }
}
