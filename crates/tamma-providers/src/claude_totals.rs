//! Claude reports session-wide numbers: on a resumed session, `total_cost_usd` and every
//! `modelUsage` entry (its tokens and its `costUSD`) span the session's earlier turns too. The
//! hub keeps what each session had reported after its last settled turn (a [`ClaudeBaseline`])
//! and turns the next turn's numbers into that turn's share. Only a baseline that is really
//! lost (evicted, cleared on a credential change, or overtaken by lower counters) leaves a
//! turn's share unknown; then none of its numbers is recorded or priced as the turn's.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::cost::Micros;
use crate::driver::{TokenUsage, TurnOutcome};
use crate::turn_usage::SessionTotals;

/// Sessions kept per account: a storage floor, not a policy. Eviction takes the session whose
/// last turn was dispatched or settled longest ago; an evicted session's next turn is recorded
/// with [`SessionTotals::BaselineUnknown`], never charged the session's total.
pub(crate) const MAX_SESSIONS_PER_ACCOUNT: usize = 4096;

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
            unsettled: false,
        }
    }

    /// The session totals `outcome` reports, to keep as the session's baseline. A new session's
    /// numbers are its totals whichever way the cost was reported; a resumed session keeps only
    /// a reported `total_cost_usd`, since summed per-message costs do not say what came before.
    pub(crate) fn reported(outcome: &TurnOutcome, new_session: bool) -> Option<Self> {
        let cost_micros = outcome
            .reported_cost_micros
            .filter(|_| new_session || !outcome.reported_cost_is_incremental)?;
        let models = (!outcome.model_usage.is_empty()).then(|| {
            outcome
                .model_usage
                .iter()
                .map(|entry| (entry.model.clone(), entry.usage))
                .collect()
        });
        Some(ClaudeBaseline {
            models,
            ..ClaudeBaseline::cost_only(cost_micros)
        })
    }
}

/// Turns a continued session's numbers into this turn's share of them, given the session's
/// baseline. The cost share needs a reported `total_cost_usd` at least the baseline's; the
/// token share needs a per-model baseline that no counter has gone below. Without a cost share
/// the turn is [`SessionTotals::BaselineUnknown`] (see [`forget`]); a cost share without a
/// per-model baseline keeps the cost and drops only the tokens.
pub(crate) fn take_share(
    prior: Option<&ClaudeBaseline>,
    outcome: &mut TurnOutcome,
) -> SessionTotals {
    let total = outcome
        .reported_cost_micros
        .filter(|_| !outcome.reported_cost_is_incremental);
    let share = prior.zip(total).and_then(|(prior, total)| {
        let cost = total.checked_sub(prior.cost_micros).filter(|d| *d >= 0)?;
        Some((prior, cost))
    });
    let Some((prior, cost)) = share else {
        forget(outcome);
        return SessionTotals::BaselineUnknown;
    };
    if !outcome.model_usage.is_empty() {
        match &prior.models {
            None => forget_tokens(outcome),
            Some(before) if counters_restarted(before, outcome) => {
                forget(outcome);
                return SessionTotals::BaselineUnknown;
            }
            Some(before) => {
                for entry in &mut outcome.model_usage {
                    let earlier = before.get(&entry.model).copied().unwrap_or_default();
                    entry.usage = minus(entry.usage, earlier);
                    // A model's `costUSD` is its session total; the turn's cost goes on the turn.
                    entry.reported_cost_micros = None;
                }
                // A model the turn did not use has no share.
                outcome.model_usage.retain(|entry| entry.usage.total() > 0);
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

/// Whether any per-model counter is below the baseline's (the session's counters started
/// over), a model in the baseline missing included.
fn counters_restarted(before: &BTreeMap<String, TokenUsage>, outcome: &TurnOutcome) -> bool {
    before.iter().any(|(model, earlier)| {
        let now = outcome
            .model_usage
            .iter()
            .find(|entry| &entry.model == model)
            .map(|entry| entry.usage)
            .unwrap_or_default();
        now.input_tokens < earlier.input_tokens
            || now.output_tokens < earlier.output_tokens
            || now.cached_input_tokens < earlier.cached_input_tokens
            || now.cache_write_input_tokens < earlier.cache_write_input_tokens
            || now.reasoning_tokens < earlier.reasoning_tokens
    })
}

/// Evicts the sessions touched longest ago, down to the cap.
pub(crate) fn cap(sessions: &mut BTreeMap<String, ClaudeBaseline>) {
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

    fn aged(seq: u64) -> ClaudeBaseline {
        ClaudeBaseline {
            seq,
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
        cap(&mut sessions);
        assert_eq!(sessions.len(), MAX_SESSIONS_PER_ACCOUNT);
        assert!(sessions.contains_key("aa-live"));
        assert!(!sessions.contains_key("zz-old"));
        assert!(!sessions.contains_key("s-0000"));
    }

    fn haiku(output: u64) -> BTreeMap<String, TokenUsage> {
        let mut models = BTreeMap::new();
        models.insert(
            "claude-haiku-4-5".to_owned(),
            TokenUsage {
                output_tokens: output,
                ..TokenUsage::default()
            },
        );
        models
    }

    fn resumed_result(total: Micros, models: &BTreeMap<String, TokenUsage>) -> TurnOutcome {
        TurnOutcome {
            reported_cost_micros: Some(total),
            model_usage: models
                .iter()
                .map(|(model, usage)| crate::driver::ModelTokenUsage {
                    model: model.clone(),
                    usage: *usage,
                    reported: None,
                    reported_cost_micros: Some(total),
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
}
