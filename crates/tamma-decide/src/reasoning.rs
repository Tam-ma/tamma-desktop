//! Jev as a reasoning step for the orchestrator (`jev.decide`).
//!
//! The orchestrator's model writes an abstract question (and optionally a few abstract
//! options and context), Tamma sends it to Jev and hands back Jev's answer. Unlike the fixed
//! decision points, the question is model-written text, so it is checked before it can leave:
//! a request that names a path, file, web address, issue or person, or carries anything shaped
//! like a credential, is refused with [`ReasoningError::NotAbstract`] and never sent. The typed
//! [`DecisionState::Reasoning`] state itself carries no text at all.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    Answer, DecisionMode, DecisionPoint, DecisionState, Evaluation, Question, MAX_DEADLINE,
};

/// Internal Jev point id for orchestrator reasoning requests.
pub const REASONING_POINT_ID: &str = "reasoning";
/// The single question name inside a reasoning point.
const ANSWER: &str = "answer";

const MAX_QUESTION_CHARS: usize = 600;
const MAX_CONTEXT_CHARS: usize = 1200;
const MAX_OPTION_CHARS: usize = 200;
const MAX_OPTIONS: usize = 8;

/// Typed state for a reasoning request: no free text, only the shape of the question.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningState {
    /// `0` for a yes/no question, otherwise the number of options.
    pub option_count: u8,
}

/// Where Jev's usage is recorded (the `jev` row of the per-run usage records).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UsageScope {
    pub project_id: Option<String>,
    pub run_id: Option<String>,
}

/// Why a reasoning request was not answered. The orchestrator carries on without Jev.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReasoningError {
    /// The request named something concrete; it was not sent.
    #[error("the request must be abstract; remove the {0} and ask again")]
    NotAbstract(&'static str),
    #[error("invalid request: {0}")]
    Invalid(&'static str),
    /// The project has not switched Jev reasoning on.
    #[error("Jev reasoning is off for this project")]
    Disabled,
    #[error("Fast decisions is not consented to")]
    NoConsent,
    #[error("Fast decisions has no saved key")]
    NoKey,
    /// Jev was asked but did not give a usable answer (a closed reason code).
    #[error("Jev did not answer ({0})")]
    Unavailable(String),
}

impl ReasoningError {
    /// Stable machine-readable code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotAbstract(_) => "jev.not_abstract",
            Self::Invalid(_) => "jev.invalid_request",
            Self::Disabled => "jev.disabled",
            Self::NoConsent => "jev.no_consent",
            Self::NoKey => "jev.no_key",
            Self::Unavailable(_) => "jev.unavailable",
        }
    }
}

/// Jev's answer: a yes probability, or the chosen option with its distribution.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ReasoningAnswer {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub yes: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub choice: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub probabilities: BTreeMap<String, f64>,
}

/// A checked, abstract reasoning request. Only [`ReasoningRequest::parse`] builds one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReasoningRequest {
    question: String,
    context: Option<String>,
    options: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    question: String,
    #[serde(default)]
    context: Option<String>,
    #[serde(default)]
    options: BTreeMap<String, String>,
}

fn file_name() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\b[\w-]{2,}\.[a-z][a-z0-9]{0,5}\b").expect("static regex"))
}

/// Refuses text that names something concrete. Returns what was found.
pub fn check_abstract(text: &str) -> Result<(), ReasoningError> {
    let refuse = |what| Err(ReasoningError::NotAbstract(what));
    if tamma_core::redact::redact_known_tokens(text) != text {
        return refuse("credential");
    }
    // Long opaque tokens (keys, hashes, ids) mixing letters and digits.
    if text.split_whitespace().any(|w| {
        w.chars().count() >= 24
            && w.chars().any(|c| c.is_ascii_digit())
            && w.chars().any(|c| c.is_ascii_alphabetic())
    }) {
        return refuse("credential");
    }
    if text.contains("://") || text.contains("www.") {
        return refuse("web address");
    }
    if text.contains(['/', '\\', '~']) {
        return refuse("path");
    }
    if file_name().is_match(text) {
        return refuse("file name");
    }
    if text.contains('@') || text.contains('#') {
        return refuse("issue, account or person reference");
    }
    Ok(())
}

fn bounded(text: &str, max: usize, field: &'static str) -> Result<String, ReasoningError> {
    let t = text.trim();
    if t.is_empty() || t.chars().count() > max || t.chars().any(|c| c.is_control() && c != '\n') {
        return Err(ReasoningError::Invalid(field));
    }
    check_abstract(t)?;
    Ok(t.to_owned())
}

impl ReasoningRequest {
    /// Parses and checks the orchestrator's `jev.decide` arguments:
    /// `{question, context?, options?: {id: description}}`. Without options the question is
    /// a yes/no question.
    pub fn parse(args: Value) -> Result<Self, ReasoningError> {
        let a: Args = serde_json::from_value(args)
            .map_err(|_| ReasoningError::Invalid("expected question, context and options"))?;
        let question = bounded(&a.question, MAX_QUESTION_CHARS, "question")?;
        let context = a
            .context
            .filter(|c| !c.trim().is_empty())
            .map(|c| bounded(&c, MAX_CONTEXT_CHARS, "context"))
            .transpose()?;
        if a.options.len() == 1 || a.options.len() > MAX_OPTIONS {
            return Err(ReasoningError::Invalid("options"));
        }
        let mut options = BTreeMap::new();
        for (id, description) in a.options {
            if !(1..=32).contains(&id.len())
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            {
                return Err(ReasoningError::Invalid("option id"));
            }
            options.insert(id, bounded(&description, MAX_OPTION_CHARS, "option")?);
        }
        Ok(Self {
            question,
            context,
            options,
        })
    }

    /// The Jev point for this request (recommend-only: Jev answers, the orchestrator acts).
    pub fn point(&self) -> DecisionPoint {
        let mut instructions = self.question.clone();
        if let Some(context) = &self.context {
            instructions.push_str("\nAbstract context: ");
            instructions.push_str(context);
        }
        let question = if self.options.is_empty() {
            Question::Noul { instructions }
        } else {
            Question::Choice {
                instructions,
                criteria: self.options.clone(),
            }
        };
        let mut point = DecisionPoint::new(REASONING_POINT_ID);
        point.mode = DecisionMode::Recommend;
        point.deadline = MAX_DEADLINE;
        point.retry_budget = 1;
        point.questions.insert(ANSWER.into(), question);
        point
    }

    pub fn state(&self) -> DecisionState {
        DecisionState::Reasoning(ReasoningState {
            option_count: u8::try_from(self.options.len()).unwrap_or(u8::MAX),
        })
    }

    /// Reads Jev's answer out of an evaluation of [`Self::point`].
    pub fn answer(&self, e: &Evaluation) -> Result<ReasoningAnswer, ReasoningError> {
        if e.engine != "jev" || e.fallback_reason.is_some() {
            return Err(ReasoningError::Unavailable(
                e.fallback_reason
                    .clone()
                    .unwrap_or_else(|| "unavailable".into()),
            ));
        }
        match e.answers.get(ANSWER) {
            Some(Answer::Noul { noul }) if self.options.is_empty() => Ok(ReasoningAnswer {
                yes: Some(*noul),
                choice: None,
                confidence: None,
                probabilities: BTreeMap::new(),
            }),
            Some(Answer::Choice {
                choice,
                confidence,
                probabilities,
            }) if self.options.contains_key(choice) => Ok(ReasoningAnswer {
                yes: None,
                choice: Some(choice.clone()),
                confidence: Some(*confidence),
                probabilities: probabilities.clone(),
            }),
            _ => Err(ReasoningError::Unavailable("invalid_response".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::JevEngine;
    use serde_json::json;
    use std::sync::Arc;
    use tamma_connectors::{http::HttpResponse, testing::Scripted, vault::Secret};

    fn not_abstract(args: Value) -> &'static str {
        match ReasoningRequest::parse(args) {
            Err(ReasoningError::NotAbstract(what)) => what,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn concrete_requests_are_refused() {
        let q = |s: &str| json!({ "question": s });
        assert_eq!(
            not_abstract(q("Should I edit /home/sam/app first?")),
            "path"
        );
        assert_eq!(not_abstract(q("Is src\\main risky?")), "path");
        assert_eq!(not_abstract(q("Does billing.rs need tests?")), "file name");
        assert_eq!(
            not_abstract(q("Read https://example.test first?")),
            "web address"
        );
        assert_eq!(
            not_abstract(q("Is issue #42 a duplicate?")),
            "issue, account or person reference"
        );
        // Assembled at runtime so the source holds no token-shaped literal.
        let token = format!("ghp_{}", "x1".repeat(18));
        assert_eq!(not_abstract(q(&format!("Is {token} valid?"))), "credential");
        let opaque = "a1".repeat(16);
        assert_eq!(
            not_abstract(q(&format!("Retry with {opaque}?"))),
            "credential"
        );
        // Options and context are checked too.
        assert_eq!(
            not_abstract(
                json!({"question": "Which first?", "options": {"a": "the config.toml change", "b": "tests"}})
            ),
            "file name"
        );
        assert_eq!(
            not_abstract(json!({"question": "Retry?", "context": "failed in /home/sam/work"})),
            "path"
        );
        assert_eq!(
            ReasoningRequest::parse(json!({"question": "Which?", "options": {"only": "one"}})),
            Err(ReasoningError::Invalid("options"))
        );
        assert_eq!(
            ReasoningRequest::parse(json!({"question": "x", "path": "y"}))
                .unwrap_err()
                .code(),
            "jev.invalid_request"
        );
    }

    #[test]
    fn abstract_request_reaches_jev_and_maps_the_answer() {
        let req = ReasoningRequest::parse(json!({
            "question": "A test failed twice with the same error after a small change. What next, e.g. retry?",
            "context": "Two prior attempts, both under a minute.",
            "options": {"retry": "Run the same step again", "debug": "Diagnose before retrying"},
        }))
        .unwrap();
        let wire = Arc::new(Scripted::new());
        wire.on(
            "POST",
            "/systemone",
            HttpResponse::json(
                200,
                &json!({"model": "jev-1.14.0", "usage": {"input_tokens": 120, "output_tokens": 4},
                    "answers": {"answer": {"type": "choice", "choice": "debug", "confidence": 0.8,
                        "probabilities": {"debug": 0.8, "retry": 0.2}}}}),
            ),
        );
        let engine =
            JevEngine::gated(true, Some(Secret::new("fixture").unwrap()), wire.clone()).unwrap();
        let e = crate::DecisionEngine::evaluate(&engine, &req.point(), &req.state());
        let answer = req.answer(&e).unwrap();
        assert_eq!(answer.choice.as_deref(), Some("debug"));
        assert_eq!(e.input_tokens, 120);
        let sent: Value =
            serde_json::from_slice(wire.requests()[0].body.as_ref().unwrap()).unwrap();
        assert_eq!(
            sent["state"],
            json!({"kind": "reasoning", "option_count": 2})
        );
        assert_eq!(sent["questions"]["answer"]["type"], "choice");
    }
}
