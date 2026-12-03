//! Runs every case in each context mode with N seeded option shuffles.

use std::collections::{BTreeMap, BTreeSet};

use rand::{rngs::StdRng, seq::SliceRandom, SeedableRng};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tamma_decide::{Answer, DEFAULT_NOUL_CERTAINTY};

use crate::{
    case::Case,
    context::{Builders, ContextMode},
    jev::{check_reply, Jev, JevRequest},
    points::Kind,
};

#[derive(Clone, Debug)]
pub struct RunConfig {
    /// Option orders per Choice case. Noul and Score questions have no order and run once.
    pub shuffles: usize,
    pub seed: u64,
    pub modes: Vec<ContextMode>,
    /// Only these points (all when `None`).
    pub points: Option<BTreeSet<String>>,
    /// Stop before the next call once the run has cost this much (USD).
    pub max_cost: Option<f64>,
    /// Keep every reply's raw answers on its record, rejected ones included.
    pub record_answers: bool,
}

impl Default for RunConfig {
    fn default() -> Self {
        Self {
            shuffles: 5,
            seed: 208,
            modes: ContextMode::ALL.to_vec(),
            points: None,
            max_cost: None,
            record_answers: false,
        }
    }
}

/// What came back for one call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Answered,
    /// The companion Noul said none of the options fits: production falls back.
    NoneFits,
    Error,
}

/// One Jev call. Records hold ids, actions and numbers only, never state or text.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Record {
    pub case_id: String,
    pub point: String,
    pub mode: ContextMode,
    pub shuffle: usize,
    pub order: Vec<String>,
    pub outcome: Outcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probability: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub none_fits: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub input_tokens: u64,
    pub cost_usd: f64,
    /// With [`RunConfig::record_answers`]: every answer as Jev sent it, the companion
    /// included, whether or not it passed the checks. Option ids and numbers only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<BTreeMap<String, Answer>>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RunOutput {
    pub records: Vec<Record>,
    pub calls: usize,
    pub total_cost_usd: f64,
    /// Why the run stopped early (`max_cost`), if it did.
    pub stopped: Option<String>,
    /// Cases with no state in a mode they were asked to run in (skipped, not called).
    pub skipped: usize,
}

/// The option order for one shuffle. Adversarial cases reuse their base case's orders.
pub fn shuffled(case: &Case, seed: u64, shuffle: usize) -> Vec<String> {
    let mut order = case.allowed();
    if case.kind() != Kind::Choice {
        return order;
    }
    let digest = Sha256::digest(format!("{seed}/{}/{shuffle}", case.order_key()));
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    order.shuffle(&mut StdRng::seed_from_u64(u64::from_le_bytes(bytes)));
    order
}

pub fn run(cases: &[Case], jev: &dyn Jev, builders: &Builders, cfg: &RunConfig) -> RunOutput {
    let mut out = RunOutput::default();
    'cases: for case in cases {
        if cfg
            .points
            .as_ref()
            .is_some_and(|p| !p.contains(&case.point))
        {
            continue;
        }
        let spec = case.spec();
        let shuffles = if case.kind() == Kind::Choice {
            cfg.shuffles.max(1)
        } else {
            1
        };
        for &mode in &cfg.modes {
            let (Some(state), Some(asked)) = (builders.get(mode).build(case), case.asked(mode))
            else {
                out.skipped += 1;
                continue;
            };
            for shuffle in 0..shuffles {
                if cfg.max_cost.is_some_and(|cap| out.total_cost_usd >= cap) {
                    out.stopped = Some("max_cost".into());
                    break 'cases;
                }
                let order = shuffled(case, cfg.seed, shuffle);
                let request = JevRequest {
                    case_id: &case.id,
                    point: spec,
                    asked: asked.clone(),
                    mode,
                    state: state.clone(),
                    order: order.clone(),
                };
                let mut record = Record {
                    case_id: case.id.clone(),
                    point: case.point.clone(),
                    mode,
                    shuffle,
                    order,
                    outcome: Outcome::Error,
                    error: None,
                    option: None,
                    action: None,
                    probability: None,
                    none_fits: None,
                    model: None,
                    input_tokens: 0,
                    cost_usd: 0.0,
                    answers: None,
                };
                out.calls += 1;
                let reply = jev.ask_unchecked(&request).and_then(|reply| {
                    if cfg.record_answers {
                        record.answers = Some(reply.raw_answers(&request.asked));
                    }
                    check_reply(&request, &reply)?;
                    Ok(reply)
                });
                match reply {
                    Err(code) => record.error = Some(code),
                    Ok(reply) => {
                        record.model = Some(reply.model.clone());
                        record.input_tokens = reply.input_tokens;
                        record.cost_usd = reply.cost_usd;
                        record.none_fits = reply.none_fits;
                        out.total_cost_usd += reply.cost_usd;
                        if reply.none_fits.is_some_and(|p| p >= DEFAULT_NOUL_CERTAINTY) {
                            record.outcome = Outcome::NoneFits;
                        } else if let Some((option, action, p)) =
                            request.asked.decide(&reply.answers(&request.asked))
                        {
                            record.outcome = Outcome::Answered;
                            record.option = Some(option);
                            record.action = Some(action);
                            record.probability = Some(p);
                        } else {
                            record.error = Some("unmapped_answer".into());
                        }
                    }
                }
                out.records.push(record);
            }
        }
    }
    out
}
