//! Claude reports session-wide numbers: on a resumed session, `total_cost_usd` and every
//! `modelUsage` entry (its tokens and its `costUSD`) span the session's earlier turns too. The
//! hub keeps what each session had reported after its last settled turn (a [`ClaudeBaseline`])
//! and turns the next turn's numbers into that turn's share. When the baseline is unknown, the
//! turn's numbers are not its own, so none of them is recorded or priced as the turn's.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::cost::Micros;
use crate::driver::{TokenUsage, TurnOutcome};
use crate::turn_usage::SessionTotals;

/// Sessions kept per account. Eviction takes the session whose last turn settled longest ago;
/// the next turn of an evicted session is recorded with [`SessionTotals::BaselineUnknown`],
/// never charged the session's total.
pub(crate) const MAX_SESSIONS_PER_ACCOUNT: usize = 256;

/// What one Claude session had reported in total after its last settled turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "SavedBaseline")]
pub(crate) struct ClaudeBaseline {
    pub(crate) cost_micros: Micros,
    /// Per-model tokens (`modelUsage`); `None` when that turn reported no per-model split.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) models: Option<BTreeMap<String, TokenUsage>>,
    /// When the session's last turn settled, in the account's order of settled turns.
    pub(crate) seq: u64,
}

/// State saved before per-model baselines kept only the cost total.
#[derive(Deserialize)]
#[serde(untagged)]
enum SavedBaseline {
    CostOnly(Micros),
    Full {
        cost_micros: Micros,
        #[serde(default)]
        models: Option<BTreeMap<String, TokenUsage>>,
        seq: u64,
    },
}

impl From<SavedBaseline> for ClaudeBaseline {
    fn from(saved: SavedBaseline) -> Self {
        match saved {
            // No per-model tokens: the session's next turn with `modelUsage` is unknown.
            SavedBaseline::CostOnly(cost_micros) => ClaudeBaseline {
                cost_micros,
                models: None,
                seq: 0,
            },
            SavedBaseline::Full {
                cost_micros,
                models,
                seq,
            } => ClaudeBaseline {
                cost_micros,
                models,
                seq,
            },
        }
    }
}

impl ClaudeBaseline {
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
            cost_micros,
            models,
            seq: 0,
        })
    }
}

/// Turns a continued session's numbers into this turn's share of them, given the session's
/// baseline. The share needs a reported `total_cost_usd` at least the baseline's, and a
/// per-model baseline whenever the turn reports per-model tokens; otherwise the turn is
/// [`SessionTotals::BaselineUnknown`] and its numbers are dropped (see [`forget`]).
pub(crate) fn take_share(
    prior: Option<&ClaudeBaseline>,
    outcome: &mut TurnOutcome,
) -> SessionTotals {
    let total = outcome
        .reported_cost_micros
        .filter(|_| !outcome.reported_cost_is_incremental);
    let per_model = !outcome.model_usage.is_empty();
    let share = prior.zip(total).and_then(|(prior, total)| {
        let cost = total.checked_sub(prior.cost_micros).filter(|d| *d >= 0)?;
        match (&prior.models, per_model) {
            // Without a per-model split the turn's tokens are its own top-level `usage`.
            (_, false) => Some((cost, None)),
            (Some(models), true) => Some((cost, Some(models))),
            (None, true) => None,
        }
    });
    let Some((cost, models)) = share else {
        forget(outcome);
        return SessionTotals::BaselineUnknown;
    };
    outcome.reported_cost_micros = Some(cost);
    if let Some(before) = models {
        let mut sum = TokenUsage::default();
        for entry in &mut outcome.model_usage {
            entry.usage = minus(
                entry.usage,
                before.get(&entry.model).copied().unwrap_or_default(),
            );
            // A model's `costUSD` is its session total; the turn's cost goes on the turn.
            entry.reported_cost_micros = None;
            sum = plus(sum, entry.usage);
        }
        outcome.usage = sum;
    }
    SessionTotals::Delta
}

/// Drops numbers that span earlier turns of the session: nothing of them is the turn's own.
pub(crate) fn forget(outcome: &mut TurnOutcome) {
    outcome.reported_cost_micros = None;
    outcome.reported_cost_is_incremental = false;
    outcome.usage = TokenUsage::default();
    outcome.usage_reported = None;
    outcome.model_usage.clear();
}

/// Evicts the sessions whose last turn settled longest ago, down to the cap.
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
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn baseline(seq: u64) -> ClaudeBaseline {
        ClaudeBaseline {
            cost_micros: 1,
            models: None,
            seq,
        }
    }

    #[test]
    fn the_cap_evicts_the_session_settled_longest_ago_not_the_first_by_name() {
        let mut sessions: BTreeMap<String, ClaudeBaseline> = (0..MAX_SESSIONS_PER_ACCOUNT)
            .map(|n| (format!("s-{n:03}"), baseline(n as u64 + 2)))
            .collect();
        // The live session sorts first and is not the oldest: "zz-old" is.
        sessions.insert(
            "aa-live".into(),
            baseline(MAX_SESSIONS_PER_ACCOUNT as u64 + 2),
        );
        sessions.insert("zz-old".into(), baseline(1));
        cap(&mut sessions);
        assert_eq!(sessions.len(), MAX_SESSIONS_PER_ACCOUNT);
        assert!(sessions.contains_key("aa-live"));
        assert!(!sessions.contains_key("zz-old"));
        assert!(!sessions.contains_key("s-000"));
    }

    #[test]
    fn saved_cost_only_baselines_load_without_per_model_tokens() {
        let loaded: BTreeMap<String, ClaudeBaseline> =
            serde_json::from_value(serde_json::json!({"s1": 500_000})).unwrap();
        assert_eq!(
            loaded["s1"],
            ClaudeBaseline {
                cost_micros: 500_000,
                models: None,
                seq: 0
            }
        );
        let saved = serde_json::to_value(&loaded).unwrap();
        assert_eq!(
            saved,
            serde_json::json!({"s1": {"cost_micros": 500_000, "seq": 0}})
        );
        let again: BTreeMap<String, ClaudeBaseline> = serde_json::from_value(saved).unwrap();
        assert_eq!(again, loaded);
    }

    fn resumed_result(total: Micros, output: u64) -> TurnOutcome {
        TurnOutcome {
            reported_cost_micros: Some(total),
            usage: TokenUsage {
                output_tokens: output,
                ..TokenUsage::default()
            },
            model_usage: vec![crate::driver::ModelTokenUsage {
                model: "claude-haiku-4-5".into(),
                usage: TokenUsage {
                    output_tokens: output,
                    ..TokenUsage::default()
                },
                reported: None,
                reported_cost_micros: Some(total),
            }],
            ..TurnOutcome::default()
        }
    }

    #[test]
    fn a_cost_only_baseline_gives_no_share_of_per_model_tokens() {
        let prior = ClaudeBaseline {
            cost_micros: 500_000,
            models: None,
            seq: 1,
        };
        let mut outcome = resumed_result(800_000, 9_000);
        assert_eq!(
            take_share(Some(&prior), &mut outcome),
            SessionTotals::BaselineUnknown
        );
        assert_eq!(outcome.reported_cost_micros, None);
        assert!(outcome.model_usage.is_empty());
        assert_eq!(outcome.usage, TokenUsage::default());
    }

    #[test]
    fn a_total_below_the_baseline_gives_no_share() {
        let mut models = BTreeMap::new();
        models.insert(
            "claude-haiku-4-5".to_owned(),
            TokenUsage {
                output_tokens: 1_000,
                ..TokenUsage::default()
            },
        );
        let prior = ClaudeBaseline {
            cost_micros: 900_000,
            models: Some(models),
            seq: 1,
        };
        let mut outcome = resumed_result(800_000, 9_000);
        assert_eq!(
            take_share(Some(&prior), &mut outcome),
            SessionTotals::BaselineUnknown
        );
        let mut outcome = resumed_result(950_000, 9_000);
        assert_eq!(take_share(Some(&prior), &mut outcome), SessionTotals::Delta);
        assert_eq!(outcome.reported_cost_micros, Some(50_000));
        assert_eq!(outcome.usage.output_tokens, 8_000);
        assert_eq!(outcome.model_usage[0].reported_cost_micros, None);
    }
}
