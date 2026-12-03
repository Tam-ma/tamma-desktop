//! Benchmark mode: per-run Jev settings for a benchmark (unattended) data folder.
//!
//! When a benchmark run starts with Jev settings, every point in [`BENCHMARK_POINTS`] runs in
//! act mode with the run's own thresholds, and every Jev call is recorded against the run.
//! The safety rules stay with each point: P4 only ever tightens, hard caps and the matrix
//! floor still apply, and a timeout, low confidence or a failed response check falls back to
//! the normal rule. A new point plugs in by adding its id here and calling
//! [`crate::DecisionEngine::configure`], `evaluate` and, when it applied Jev's answer,
//! [`crate::DecisionEngine::outcome_changed`].

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ContextMode;

/// Threshold key for `jev.decide` (its one action is `answer`).
pub const JEV_DECIDE_POINT: &str = "jev";

/// Points that act in a benchmark run.
pub const BENCHMARK_POINTS: [&str; 8] =
    ["P1", "P2", "P3", "P4", "P5", "P6", "P7", JEV_DECIDE_POINT];

const MAX_ACTIONS: usize = 32;
const MAX_ACTION_CHARS: usize = 64;

/// A benchmark run's Jev settings (`orc.chat` `jev` param).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunJev {
    #[serde(default)]
    pub context_mode: ContextMode,
    /// Point id → action → the probability Jev's answer needs before it acts.
    #[serde(default)]
    pub thresholds: BTreeMap<String, BTreeMap<String, f64>>,
}

/// Why a run's Jev settings were not accepted.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RunJevError {
    #[error("per-run Jev settings are only accepted in a benchmark data folder")]
    NotBenchmark,
    #[error("invalid Jev run settings: {0}")]
    Invalid(&'static str),
    #[error("the run's Jev settings could not be recorded")]
    Ledger,
}

impl RunJevError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotBenchmark => "jev.not_benchmark",
            Self::Invalid(_) => "jev.invalid_run",
            Self::Ledger => "jev.ledger_unavailable",
        }
    }
}

impl RunJev {
    pub fn validate(&self) -> Result<(), RunJevError> {
        for (point, actions) in &self.thresholds {
            if !BENCHMARK_POINTS.contains(&point.as_str()) {
                return Err(RunJevError::Invalid("unknown point"));
            }
            if actions.len() > MAX_ACTIONS {
                return Err(RunJevError::Invalid("too many thresholds"));
            }
            for (action, value) in actions {
                let name_ok = (1..=MAX_ACTION_CHARS).contains(&action.len())
                    && action
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
                let value_ok =
                    (0.0..=1.0).contains(value) && (action != "noul_certainty" || *value > 0.5);
                if !name_ok || !value_ok {
                    return Err(RunJevError::Invalid("threshold"));
                }
            }
        }
        Ok(())
    }

    /// The run's thresholds for one point (empty when none were given: nothing acts).
    pub fn thresholds_for(&self, point: &str) -> BTreeMap<String, f64> {
        self.thresholds.get(point).cloned().unwrap_or_default()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn run_settings_parse_and_validate() {
        let run: RunJev = serde_json::from_value(json!({
            "context_mode": "abstract",
            "thresholds": {"P4": {"ask": 0.8}, "jev": {"answer": 0.7}},
        }))
        .unwrap();
        assert_eq!(run.context_mode, ContextMode::Abstract);
        assert!(run.validate().is_ok());
        assert_eq!(run.thresholds_for("P4")["ask"], 0.8);
        assert!(run.thresholds_for("P3").is_empty());
        // P1 and P2 take per-run thresholds too.
        let p1: RunJev = serde_json::from_value(
            json!({"thresholds": {"P1": {"propose_work": 0.9}, "P2": {"plan": 0.8}}}),
        )
        .unwrap();
        assert!(p1.validate().is_ok());
        // Full is the default.
        let empty: RunJev = serde_json::from_value(json!({})).unwrap();
        assert_eq!(empty.context_mode, ContextMode::Full);
        for bad in [
            json!({"thresholds": {"P8": {"x": 0.5}}}),
            json!({"thresholds": {"P3": {"small": 1.5}}}),
            json!({"thresholds": {"P5": {"noul_certainty": 0.4}}}),
            json!({"thresholds": {"P6": {"": 0.5}}}),
        ] {
            let run: RunJev = serde_json::from_value(bad).unwrap();
            assert_eq!(run.validate().unwrap_err().code(), "jev.invalid_run");
        }
        assert!(serde_json::from_value::<RunJev>(json!({"mode": "act"})).is_err());
    }
}
