//! P2 can supply the initial ambiguity document. The normal lifecycle owns its disposition.
use super::{AgentOutput, DocumentTypeKey, StageCtx};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use tamma_decide::{
    Answer, Candidate, DecisionEngine, DecisionMode, DecisionPoint, Question, StateBuilder,
};

const DOC_THRESHOLD: f64 = 0.5;
const GAPS: [(&str, &str, &str, &str); 2] = [
    (
        "affected_file_named",
        "Does the request or research identify the file or area to change?",
        "scope",
        "Which file or part of the project should change?",
    ),
    (
        "expected_behavior_stated",
        "Is the expected behavior after the change stated?",
        "acceptance",
        "What should happen after the change?",
    ),
];

fn point() -> DecisionPoint {
    let mut point = DecisionPoint::new("P2");
    point.questions.insert(
        "ambiguity".into(),
        Question::Score {
            instructions: "How much essential information is missing before planning can start?"
                .into(),
            criteria: [
                "Ready to plan",
                "Minor details can be resolved during planning",
                "A detail must be clarified",
                "Important information is missing",
                "The scope and intended outcome need human review",
            ]
            .map(String::from)
            .into(),
        },
    );
    for (name, instructions, _, _) in GAPS {
        point.questions.insert(
            name.into(),
            Question::Noul {
                instructions: instructions.into(),
            },
        );
    }
    point.map_action =
        Some(|point, answers| assessment(point, answers).map(|(candidate, _)| candidate));
    point
}

fn assessment(
    point: &DecisionPoint,
    answers: &BTreeMap<String, Answer>,
) -> Option<(Candidate, Value)> {
    let Answer::Score {
        score,
        confidence,
        probabilities,
    } = answers.get("ambiguity")?
    else {
        return None;
    };
    if answers.len() != 3 || !(0.0..=4.0).contains(score) || !(0.0..=1.0).contains(confidence) {
        return None;
    }
    let mut evidence = *confidence;
    let mut gaps = Vec::new();
    for (id, _, kind, question) in GAPS {
        let Answer::Noul { noul } = answers.get(id)? else {
            return None;
        };
        if !point.noul_verdict(*noul)? {
            gaps.push(json!({"id": id, "kind":kind, "description":question, "impact":"medium"}));
            evidence = evidence.min(1.0 - noul);
        } else {
            evidence = evidence.min(*noul);
        }
    }

    let (action, recommendation, levels) = match (score.round() as u8, gaps.len()) {
        (0..=1, 0) => ("plan", "proceed", 0..=1),
        (2..=3, 1..=2) => ("clarify", "clarify", 2..=3),
        (4, 2) => ("escalate", "escalate", 4..=4),
        _ => return None,
    };
    let support = levels
        .map(|i| probabilities.get(&i.to_string()).copied())
        .sum::<Option<f64>>()?;
    Some((
        Candidate {
            action: action.into(),
            probability: evidence.min(support),
        },
        json!({"score": score / 4.0, "threshold": DOC_THRESHOLD, "ambiguities": gaps, "recommendation": recommendation}),
    ))
}

pub(super) fn assess(engine: &dyn DecisionEngine, ctx: &StageCtx) -> Option<AgentOutput> {
    let mut point = point();
    engine.configure(&mut point);
    if point.mode == DecisionMode::Off {
        return None;
    }
    point.correlation_id = ctx.correlation_id.parse().ok();
    let request = ctx.brief_extra.first()?.strip_prefix("Issue brief: ")?;
    if request.trim().is_empty() {
        return None;
    }
    let summary = ctx
        .inputs
        .iter()
        .find(|d| d.envelope.document_type == DocumentTypeKey::Findings)
        .and_then(|d| d.envelope.body["summary"].as_str());
    let state = StateBuilder {
        request: Some(request.into()),
        plan_summary: summary.map(str::to_owned),
        ..Default::default()
    }
    .build();
    // The service applies the effective mode and calibrated threshold before selecting an action.
    let result = engine.evaluate_built(&point, state);
    if point.mode != DecisionMode::Act
        || result.point_id != "P2"
        || result.fallback_reason.is_some()
        || result.chosen_action == "baseline"
    {
        return None;
    }
    let (candidate, body) = assessment(&point, &result.answers)?;
    let threshold = point.thresholds.get(&candidate.action)?;
    (result.chosen_action == candidate.action
        && (0.0..=1.0).contains(threshold)
        && candidate.probability >= *threshold)
        .then_some(AgentOutput {
            body: Some(body),
            provider: None,
            raw: String::new(),
            provider_instance_id: None,
            native_thread_id: None,
            // Decided by the decision layer, not a provider account.
            account_label: None,
            output_tokens: 0,
        })
}

#[cfg(test)]
#[test]
fn d12_uncertain_clarity_uses_baseline() {
    let answers = [
        (
            "ambiguity".into(),
            Answer::Score {
                score: 0.0,
                confidence: 1.0,
                probabilities: [("0".into(), 1.0), ("1".into(), 0.0)].into(),
            },
        ),
        (GAPS[0].0.into(), Answer::Noul { noul: 0.51 }),
        (GAPS[1].0.into(), Answer::Noul { noul: 1.0 }),
    ]
    .into();
    assert!(assessment(&point(), &answers).is_none());
}
