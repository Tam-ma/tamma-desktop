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
/// are accepted at the weakest probability among all answers. A prior-blocker answer in the
/// uncertain band can only block acceptance: it gives no decision when nothing else asks for
/// another round, and it does not hide an issue that does.
pub fn action(point: &DecisionPoint, answers: &BTreeMap<String, Answer>) -> Option<Candidate> {
    if answers.is_empty() {
        return None;
    }
    let mut weakest: f64 = 1.0;
    let mut outstanding: Option<f64> = None;
    let mut uncertain = false;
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
            Answer::Noul { noul } => match point.noul_verdict(*noul) {
                Some(addressed) => (addressed, noul.max(1.0 - noul)),
                None => {
                    uncertain = true;
                    continue;
                }
            },
            _ => return None,
        };
        weakest = weakest.min(probability);
        if !resolved {
            outstanding = Some(outstanding.unwrap_or(0.0).max(probability));
        }
    }
    match outstanding {
        Some(probability) => Some(Candidate {
            action: "review_again".into(),
            probability,
        }),
        None if uncertain => None,
        None => Some(Candidate {
            action: "accept_nits".into(),
            probability: weakest,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn severity(choice: &str, p: f64) -> Answer {
        let rest = (1.0 - p) / 2.0;
        Answer::Choice {
            choice: choice.into(),
            confidence: crate::choice_confidence(p, 3).unwrap_or(1.0),
            probabilities: ["blocking", "should-fix", "nit"]
                .map(|o| (o.into(), if o == choice { p } else { rest }))
                .into(),
        }
    }

    #[test]
    fn an_uncertain_prior_blocker_only_blocks_acceptance() {
        let point = DecisionPoint::new("P5");
        let answers = |issue: Answer, noul: f64| -> BTreeMap<String, Answer> {
            [
                (severity_name(0), issue),
                (addresses_name(0), Answer::Noul { noul }),
            ]
            .into()
        };
        // An outstanding issue decides, whatever the uncertain prior-blocker answer says.
        let decided = action(&point, &answers(severity("should-fix", 0.97), 0.5)).unwrap();
        assert_eq!(
            (decided.action.as_str(), decided.probability),
            ("review_again", 0.97)
        );
        // Only nits: an uncertain prior blocker leaves no decision.
        assert!(action(&point, &answers(severity("nit", 0.97), 0.5)).is_none());
        // A certain one decides either way, as before.
        let decided = action(&point, &answers(severity("nit", 0.97), 0.9)).unwrap();
        assert_eq!(
            (decided.action.as_str(), decided.probability),
            ("accept_nits", 0.9)
        );
        let decided = action(&point, &answers(severity("nit", 0.97), 0.1)).unwrap();
        assert_eq!(
            (decided.action.as_str(), decided.probability),
            ("review_again", 0.9)
        );
    }
}
