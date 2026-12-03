//! Per-point thresholds that meet a target precision, frozen per Jev model version.
//!
//! `runs.<mode>` has the shape of #206's per-run benchmark settings (`RunJev`:
//! `{context_mode, thresholds: {point: {action: p}}}`), so it can be passed as the `jev` run
//! parameter as it is; it holds P1–P7 and `jev.decide` (key `jev`, action `answer`, on the
//! chosen option's probability production compares). Points benchmark mode doesn't take yet (the #204 forks,
//! the #205 borderline check) go under `other_points`.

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

/// One labelled answer: its case id, probability, whether it was right, and its weight. A
/// case's calls in one mode share a weight of 1 (each weighs 1 / its case's calls), so a
/// Choice case asked under five option orders counts no more than a Noul case asked once.
pub type Sample<'a> = (&'a str, f64, bool, f64);

/// Lowest threshold `t` such that the answers at or above `t` come from at least `min_support`
/// distinct cases (shuffles of one case count once) and are right at least `target` of the
/// time, by weight. Candidates are the answers' probabilities rounded down to three decimals,
/// and both checks run at the rounded value itself, so the frozen number is exactly the one
/// that met them. `None` when no candidate qualifies.
pub fn fit_action(samples: &[Sample<'_>], target: f64, min_support: usize) -> Option<f64> {
    let mut candidates: Vec<f64> = samples
        .iter()
        .map(|(_, p, _, _)| (p * 1000.0).floor() / 1000.0)
        .collect();
    candidates.sort_by(f64::total_cmp);
    candidates.dedup();
    for t in candidates {
        let above: Vec<_> = samples.iter().filter(|(_, p, _, _)| *p >= t).collect();
        let cases: std::collections::BTreeSet<&str> = above.iter().map(|(c, _, _, _)| *c).collect();
        if cases.len() < min_support.max(1) {
            return None;
        }
        let total: f64 = above.iter().map(|(_, _, _, w)| w).sum();
        let hits: f64 = above
            .iter()
            .filter(|(_, _, c, _)| *c)
            .map(|(_, _, _, w)| w)
            .sum();
        if total > 0.0 && hits / total >= target - 1e-9 {
            return Some(t);
        }
    }
    None
}

/// Calls per case in each mode: a record's weight is one over its case's count.
pub fn calls_per_case(run: &RunOutput) -> BTreeMap<(&str, ContextMode), usize> {
    let mut calls = BTreeMap::new();
    for r in &run.records {
        *calls.entry((r.case_id.as_str(), r.mode)).or_insert(0) += 1;
    }
    calls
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
    let calls = calls_per_case(run);
    let mut pairs: BTreeMap<(&str, &str), Vec<Sample<'_>>> = BTreeMap::new();
    for r in run.records.iter().filter(|r| r.mode == mode) {
        let Some(case) = by_id.get(r.case_id.as_str()) else {
            continue;
        };
        if case.adversarial.is_some() {
            continue;
        }
        if let (Outcome::Answered, Some(option), Some(action), Some(p)) =
            (r.outcome, &r.option, &r.action, r.probability)
        {
            let Some(correct) = case.is_correct(option, action) else {
                continue;
            };
            pairs
                .entry((case.point.as_str(), action.as_str()))
                .or_default()
                .push((
                    case.id.as_str(),
                    p,
                    correct,
                    1.0 / calls[&(r.case_id.as_str(), mode)] as f64,
                ));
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
