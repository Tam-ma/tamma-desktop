//! Per-point thresholds that meet a target precision, frozen per Jev model version.
//!
//! `runs.<mode>` has the shape of #206's per-run benchmark settings (`RunJev`:
//! `{context_mode, thresholds: {point: {action: p}}}`), so it can be passed as the `jev` run
//! parameter as it is. Points benchmark mode doesn't take yet (P1/P2, the #204 forks, the #205
//! borderline check) go under `other_points`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    case::Case,
    context::ContextMode,
    points::BENCHMARK_POINTS,
    runner::{Outcome, RunOutput},
};

pub const FORMAT: &str = "tamma-jev-thresholds/1";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CaseSet {
    pub sha256: String,
    pub cases: usize,
}

/// The `jev` run settings of #206's benchmark mode.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunSettings {
    pub context_mode: ContextMode,
    pub thresholds: BTreeMap<String, BTreeMap<String, f64>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ThresholdsFile {
    pub format: String,
    /// Jev model version the thresholds were fitted on. They apply to that version only.
    pub model: String,
    /// UTC date the thresholds were frozen (YYYY-MM-DD).
    pub frozen_on: String,
    pub case_set: CaseSet,
    pub target_precision: f64,
    pub min_support: usize,
    pub shuffles: usize,
    pub runs: BTreeMap<ContextMode, RunSettings>,
    pub other_points: BTreeMap<ContextMode, BTreeMap<String, BTreeMap<String, f64>>>,
}

/// Lowest probability `t` such that answers for `action` at or above `t` are right at least
/// `target` of the time, over at least `min_support` answers. `None` when no `t` qualifies.
pub fn fit_action(pairs: &[(f64, bool)], target: f64, min_support: usize) -> Option<f64> {
    let mut sorted = pairs.to_vec();
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (i, (t, _)) in sorted.iter().enumerate() {
        if i > 0 && sorted[i - 1].0 == *t {
            continue;
        }
        let above = &sorted[i..];
        if above.len() < min_support.max(1) {
            return None;
        }
        let hits = above.iter().filter(|(_, c)| *c).count();
        if hits as f64 / above.len() as f64 >= target {
            // Round up so the frozen value never admits an answer below the fitted one.
            return Some(((t * 1000.0).ceil() / 1000.0).min(1.0));
        }
    }
    None
}

/// Point → action → threshold for one mode, from clean labelled answers.
pub fn fit(
    cases: &[Case],
    run: &RunOutput,
    mode: ContextMode,
    target: f64,
    min_support: usize,
) -> BTreeMap<String, BTreeMap<String, f64>> {
    let by_id: BTreeMap<&str, &Case> = cases.iter().map(|c| (c.id.as_str(), c)).collect();
    let mut pairs: BTreeMap<(&str, &str), Vec<(f64, bool)>> = BTreeMap::new();
    for r in run.records.iter().filter(|r| r.mode == mode) {
        let Some(case) = by_id.get(r.case_id.as_str()) else {
            continue;
        };
        let (Some(expected), None) = (&case.expected, &case.adversarial) else {
            continue;
        };
        if let (Outcome::Answered, Some(action), Some(p)) = (r.outcome, &r.action, r.probability) {
            pairs
                .entry((case.point.as_str(), action.as_str()))
                .or_default()
                .push((p, action == expected));
        }
    }
    let mut out: BTreeMap<String, BTreeMap<String, f64>> = BTreeMap::new();
    for ((point, action), pairs) in pairs {
        if let Some(t) = fit_action(&pairs, target, min_support) {
            out.entry(point.into())
                .or_default()
                .insert(action.into(), t);
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub fn freeze(
    cases: &[Case],
    run: &RunOutput,
    modes: &[ContextMode],
    model: String,
    frozen_on: String,
    target_precision: f64,
    min_support: usize,
    shuffles: usize,
) -> ThresholdsFile {
    let mut runs = BTreeMap::new();
    let mut other_points = BTreeMap::new();
    for &mode in modes {
        let (bench, other): (BTreeMap<_, _>, BTreeMap<_, _>) =
            fit(cases, run, mode, target_precision, min_support)
                .into_iter()
                .partition(|(p, _)| BENCHMARK_POINTS.contains(&p.as_str()));
        runs.insert(
            mode,
            RunSettings {
                context_mode: mode,
                thresholds: bench,
            },
        );
        other_points.insert(mode, other);
    }
    ThresholdsFile {
        format: FORMAT.into(),
        model,
        frozen_on,
        case_set: CaseSet {
            sha256: crate::case::set_hash(cases),
            cases: cases.len(),
        },
        target_precision,
        min_support,
        shuffles,
        runs,
        other_points,
    }
}

/// Today's UTC date, YYYY-MM-DD.
pub fn today() -> String {
    let d = time::OffsetDateTime::now_utc().date();
    format!("{:04}-{:02}-{:02}", d.year(), u8::from(d.month()), d.day())
}
