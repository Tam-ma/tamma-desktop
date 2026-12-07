use super::*;

#[derive(Debug)]
pub struct Candidate {
    pub action: String,
    pub probability: f64,
}

/// Checks a 200 reply's answers against the questions asked, as the engine does before it
/// trusts them: every question answered in its own shape, the optional none_fits companion only
/// when a Choice was asked, and nothing else. Returns the companion's probability if present.
/// Shape problems fail as `invalid_response`; see [`check_answer`] for the Choice reason codes.
pub fn check_answers(
    questions: &BTreeMap<String, Question>,
    answers: &BTreeMap<String, Answer>,
) -> Result<Option<f64>, &'static str> {
    let asks_choice = questions
        .values()
        .any(|q| matches!(q, Question::Choice { .. }));
    // The companion is optional on the wire: a missing one is no signal.
    let none_fits = match answers.get(NONE_FITS_QUESTION) {
        None => None,
        Some(Answer::Noul { noul }) if asks_choice && prob(*noul) => Some(*noul),
        Some(_) => return Err("invalid_response"),
    };
    if answers.len() != questions.len() + usize::from(none_fits.is_some()) {
        return Err("invalid_response");
    }
    for (id, question) in questions {
        check_answer(question, answers.get(id).ok_or("invalid_response")?)?;
    }
    Ok(none_fits)
}
fn prob(v: f64) -> bool {
    (0.0..=1.0).contains(&v)
}
fn distribution(p: &BTreeMap<String, f64>) -> bool {
    p.values().all(|v| prob(*v)) && (p.values().sum::<f64>() - 1.).abs() < 0.01
}
/// The `confidence` Jev reports for a Choice whose chosen option has probability `p_max` among
/// `n` options: `(p_max - 1/n) / (1 - 1/n)`, 0 for an even spread and 1 when all the mass is on
/// one option (<https://docs.typesafe.ai/confidence>). It is a rescaled top probability, not
/// the probability itself. `None` for a single option, where the formula is undefined.
pub fn choice_confidence(p_max: f64, n: usize) -> Option<f64> {
    (n >= 2).then(|| {
        let even = 1.0 / n as f64;
        (p_max - even) / (1.0 - even)
    })
}
/// Shape checks fail as `invalid_response`; a Choice whose chosen option is not the argmax of
/// its probabilities, or whose confidence disagrees with the documented formula
/// ([`choice_confidence`]), fails with its own reason code.
fn check_answer(question: &Question, answer: &Answer) -> Result<(), &'static str> {
    if let (
        Question::Choice { criteria, .. },
        Answer::Choice {
            choice,
            confidence,
            probabilities,
        },
    ) = (question, answer)
    {
        if !(criteria.contains_key(choice)
            && prob(*confidence)
            && criteria.keys().eq(probabilities.keys())
            && distribution(probabilities))
        {
            return Err("invalid_response");
        }
        let chosen = probabilities[choice];
        // Allow half a percentage point for rounded wire probabilities.
        if probabilities.values().any(|p| *p > chosen + 0.005) {
            return Err("choice_not_argmax");
        }
        if choice_confidence(chosen, criteria.len())
            .is_some_and(|expected| (confidence - expected).abs() > CONFIDENCE_TOLERANCE)
        {
            return Err("confidence_mismatch");
        }
        return Ok(());
    }
    matches_question(question, answer)
        .then_some(())
        .ok_or("invalid_response")
}
fn matches_question(question: &Question, answer: &Answer) -> bool {
    match (question, answer) {
        (Question::Noul { .. }, Answer::Noul { noul }) => prob(*noul),
        (
            Question::Score { criteria, .. },
            Answer::Score {
                score,
                confidence,
                probabilities,
            },
        ) => {
            (0.0..=(criteria.len() - 1) as f64).contains(score)
                && prob(*confidence)
                && probabilities.len() == criteria.len()
                && (0..criteria.len()).all(|n| probabilities.contains_key(&n.to_string()))
                && distribution(probabilities)
        }
        _ => false,
    }
}

#[cfg(feature = "jev")]
mod engine;
#[cfg(feature = "jev")]
pub use engine::{JevEngine, KeyCheckOutcome};

#[cfg(all(test, feature = "jev"))]
mod gate_tests {
    use super::*;
    use std::sync::Arc;
    use tamma_connectors::http::HttpResponse;
    use tamma_connectors::vault::Secret;

    #[test]
    fn gated_requires_both_consent_and_key() {
        let wire = Arc::new(tamma_connectors::testing::Scripted::new());
        let key = Secret::new("fixture").expect("fixture key");
        assert!(JevEngine::gated(false, Some(key.clone()), wire.clone()).is_none());
        assert!(JevEngine::gated(true, None, wire.clone()).is_none());
        assert!(JevEngine::gated(true, Some(key), wire.clone()).is_some());
        assert!(wire.requests().is_empty());
    }

    #[test]
    fn check_key_uses_free_models_endpoint_and_maps_statuses() {
        let key = Secret::new("ts_test_fake_key_9942").expect("fixture key");
        for (status, expected) in [
            (200, KeyCheckOutcome::Valid),
            (401, KeyCheckOutcome::Rejected),
            (403, KeyCheckOutcome::Rejected),
            (429, KeyCheckOutcome::RateLimited),
            (529, KeyCheckOutcome::RateLimited),
            (500, KeyCheckOutcome::Unreachable),
        ] {
            let wire = tamma_connectors::testing::Scripted::new();
            wire.on("GET", "/v1/models", HttpResponse::new(status, "{}"));
            assert_eq!(JevEngine::check_key(&key, &wire), expected);
            let reqs = wire.requests();
            assert_eq!(reqs.len(), 1);
            assert_eq!(reqs[0].method, "GET");
            assert_eq!(reqs[0].url, "https://api.typesafe.ai/v1/models");
            assert!(reqs[0].body.is_none());
        }

        // Transport failure (no scripted response) maps to Unreachable.
        let offline = tamma_connectors::testing::Scripted::new();
        assert_eq!(
            JevEngine::check_key(&key, &offline),
            KeyCheckOutcome::Unreachable
        );
    }
}
