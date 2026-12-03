//! P5 (review triage) questions and the rule that combines their answers into one action.
//! The workflow asks these on a real review; the offline Jev eval asks the same ones, so both
//! score Jev by the same combined decision.
use crate::{point_text, Answer, Candidate, DecisionPoint, Question, NONE_FITS_QUESTION};
use std::collections::BTreeMap;

/// Question name for the severity of review issue `index`.
pub fn severity_name(index: usize) -> String {
    format!("severity_{index}")
}

/// Question name for whether prior blocker `index` was addressed.
pub fn addresses_name(index: usize) -> String {
    format!("addresses_comment_{index}")
}

/// The Choice asked for each issue in the new review.
pub fn severity_question(index: usize) -> Question {
    Question::Choice {
        instructions: point_text::p5_severity_instructions(index),
        criteria: point_text::P5_SEVERITY_OPTIONS
            .map(|(k, v)| (k.into(), v.into()))
            .into(),
    }
}

/// The Noul asked for each blocking issue of a prior review of a different subject.
pub fn addresses_question(index: usize) -> Question {
    Question::Noul {
        instructions: point_text::p5_addresses_instructions(index),
    }
}

/// Every P5 question for a review with `issues` issues and `prior_blockers` prior blockers.
pub fn questions(issues: usize, prior_blockers: usize) -> BTreeMap<String, Question> {
    (0..issues)
        .map(|i| (severity_name(i), severity_question(i)))
        .chain((0..prior_blockers).map(|j| (addresses_name(j), addresses_question(j))))
        .collect()
}

/// Combines the answers: any issue not judged a nit, or any prior blocker not confirmed
/// addressed, asks for another round at the strongest such probability; otherwise the nits
/// are accepted at the weakest probability among all answers.
pub fn action(point: &DecisionPoint, answers: &BTreeMap<String, Answer>) -> Option<Candidate> {
    if answers.is_empty() {
        return None;
    }
    let mut weakest: f64 = 1.0;
    let mut outstanding: Option<f64> = None;
    for (name, answer) in answers {
        // The engine's companion question is not a review blocker.
        if name == NONE_FITS_QUESTION {
            continue;
        }
        let (resolved, probability) = match answer {
            Answer::Choice {
                choice,
                probabilities,
                ..
            } => (choice == "nit", *probabilities.get(choice)?),
            Answer::Noul { noul } => (point.noul_verdict(*noul)?, noul.max(1.0 - noul)),
            _ => return None,
        };
        weakest = weakest.min(probability);
        if !resolved {
            outstanding = Some(outstanding.unwrap_or(0.0).max(probability));
        }
    }
    Some(Candidate {
        action: if outstanding.is_some() {
            "review_again"
        } else {
            "accept_nits"
        }
        .into(),
        probability: outstanding.unwrap_or(weakest),
    })
}
