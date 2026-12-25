//! Claude reports session-wide numbers: on a resumed session, `total_cost_usd` and every
//! `modelUsage` entry (its tokens and its `costUSD`) span the session's earlier turns too. The
//! hub keeps what each session had reported after its last settled turn (a [`ClaudeBaseline`])
//! and turns the next turn's numbers into that turn's share. Only a baseline that is really
//! lost (evicted, cleared on a credential change, or overtaken by lower counters) leaves a
//! turn's share unknown; then none of its numbers is recorded or priced as the turn's.

use std::collections::BTreeMap;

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

    /// The session totals `outcome` reports, to keep as the session's baseline. A new session's
    /// numbers are its totals whichever way the cost was reported; a resumed session keeps only
    /// a reported `total_cost_usd`, since summed per-message costs do not say what came before.
    pub(crate) fn reported(outcome: &TurnOutcome, new_session: bool) -> Option<Self> {
        let (total, models) = session_numbers(outcome);
        let cost_micros = total.or_else(|| outcome.reported_cost_micros.filter(|_| new_session))?;
        let models = (!models.is_empty()).then(|| {
            models
                .into_iter()
                .map(|(model, (usage, _))| (model, usage))
                .collect()
        });
        Some(ClaudeBaseline {
            models,
            ..ClaudeBaseline::cost_only(cost_micros)
        })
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

/// The session's running totals as `outcome` reports them: the last result's raw totals when the
/// driver kept them ([`TurnOutcome::session_report`]), else the outcome's own numbers. A turn
/// with several results sums them in `model_usage`, so that is never a session total then.
fn session_numbers(outcome: &TurnOutcome) -> (Option<Micros>, ModelTotals) {
    match &outcome.session_report {
        Some(report) => (report.cost_micros, per_model(&report.models)),
        None => (
            outcome
                .reported_cost_micros
                .filter(|_| !outcome.reported_cost_is_incremental),
            per_model(&outcome.model_usage),
        ),
    }
}

/// A new session's numbers are the turn's own. With several results in the turn, the last
/// result's running totals are the turn's per-model numbers, not the sum of every result's.
/// A single result's numbers stay as the driver reconciled them with the streamed messages.
pub(crate) fn own_session(outcome: &mut TurnOutcome) {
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
/// total (see [`forget`]). A cost share without a per-model baseline keeps the cost and drops
/// only the tokens.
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
    if !now.is_empty() {
        match &prior.models {
            None => forget_tokens(outcome),
            Some(before) if counters_restarted(before, &now) => {
                forget(outcome);
                return SessionTotals::BaselineUnknown;
            }
            Some(before) => {
                // One entry per model, its share. A model's `costUSD` is its session total:
                // the turn's cost goes on the turn. A model with no share this turn is dropped.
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
                    .filter(|entry| entry.usage.total() > 0)
                    .collect();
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
    use super::*;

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

    fn entry(model: &str, output: u64, cost: Option<Micros>) -> ModelTokenUsage {
        ModelTokenUsage {
            model: model.to_owned(),
            usage: tokens(output),
            reported: None,
            reported_cost_micros: cost,
        }
    }

    fn resumed_result(total: Micros, models: &BTreeMap<String, TokenUsage>) -> TurnOutcome {
        TurnOutcome {
            reported_cost_micros: Some(total),
            model_usage: models
                .iter()
                .map(|(model, usage)| ModelTokenUsage {
                    usage: *usage,
                    ..entry(model, 0, Some(total))
                })
                .collect(),
            ..TurnOutcome::default()
        }
    }

    #[test]
    fn a_cost_only_baseline_keeps_the_cost_share_and_drops_the_tokens() {
        let prior = ClaudeBaseline::cost_only(500_000);
        let mut outcome = resumed_result(800_000, &haiku(9_000));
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
        for (total, output) in [(800_000, 9_000), (950_000, 999)] {
            let mut outcome = resumed_result(total, &haiku(output));
            assert_eq!(
                take_share(Some(&prior), &mut outcome),
                SessionTotals::BaselineUnknown,
                "total {total}, output {output}"
            );
            assert_eq!(outcome.reported_cost_micros, None);
            assert!(outcome.model_usage.is_empty());
        }
        let mut outcome = resumed_result(950_000, &haiku(9_000));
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
        let mut outcome = resumed_result(950_000, &haiku(9_000));
        outcome.reported_cost_is_incremental = true;
        assert_eq!(
            take_share(Some(&prior), &mut outcome),
            SessionTotals::TotalNotReported
        );
        assert_eq!(outcome.reported_cost_micros, None);
        assert!(outcome.model_usage.is_empty());
        let mut outcome = resumed_result(950_000, &haiku(9_000));
        assert_eq!(
            take_share(None, &mut outcome),
            SessionTotals::BaselineUnknown
        );
    }

    /// A model can have a costed entry and an uncovered remainder: its counters are their sum,
    /// in the baseline and in the share.
    #[test]
    fn a_models_entries_are_summed_in_the_baseline_and_the_share() {
        let haiku_entries = |costed, remainder, total| TurnOutcome {
            reported_cost_micros: Some(total),
            model_usage: vec![
                entry("claude-haiku-4-5", costed, Some(total)),
                entry("claude-haiku-4-5", remainder, None),
            ],
            ..TurnOutcome::default()
        };
        let prior = ClaudeBaseline::reported(&haiku_entries(1_000, 200, 300_000), true).unwrap();
        assert_eq!(prior.models, Some(haiku(1_200)));
        let mut outcome = haiku_entries(3_000, 500, 700_000);
        assert_eq!(
            take_share(Some(&prior), &mut outcome),
            SessionTotals::Delta {
                includes_unsettled: false
            }
        );
        assert_eq!(
            outcome.model_usage,
            vec![entry("claude-haiku-4-5", 2_300, None)]
        );
        assert_eq!(outcome.usage.output_tokens, 2_300);
        assert_eq!(outcome.reported_cost_micros, Some(400_000));
        // A remainder smaller than before is no restart while the model's sum still grew.
        let mut outcome = haiku_entries(3_600, 100, 800_000);
        assert!(matches!(
            take_share(Some(&prior), &mut outcome),
            SessionTotals::Delta { .. }
        ));
        assert_eq!(outcome.usage.output_tokens, 2_500);
    }

    /// A model that only streamed (no `modelUsage` line) shares its tokens; a later turn that
    /// does not report it is no counter restart.
    #[test]
    fn a_model_that_only_streamed_is_shared_and_its_absence_is_no_restart() {
        let prior = ClaudeBaseline {
            models: Some(haiku(1_000)),
            ..ClaudeBaseline::cost_only(300_000)
        };
        let mut outcome = TurnOutcome {
            reported_cost_micros: Some(500_000),
            model_usage: vec![
                entry("claude-haiku-4-5", 1_500, Some(500_000)),
                entry("claude-sonnet-4-5", 400, None),
            ],
            ..TurnOutcome::default()
        };
        let baseline = ClaudeBaseline::reported(&outcome, false).unwrap();
        take_share(Some(&prior), &mut outcome);
        assert_eq!(
            outcome.model_usage,
            vec![
                entry("claude-haiku-4-5", 500, None),
                entry("claude-sonnet-4-5", 400, None)
            ]
        );
        let mut next = resumed_result(600_000, &haiku(1_800));
        assert!(matches!(
            take_share(Some(&baseline), &mut next),
            SessionTotals::Delta { .. }
        ));
        assert_eq!(next.usage.output_tokens, 300);
    }
}
