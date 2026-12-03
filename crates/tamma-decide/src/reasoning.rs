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
const MAX_OPTION_ID_CHARS: usize = 20;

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
    options: Option<BTreeMap<String, String>>,
}

/// Concrete shapes refused in a reasoning request, with what each one names.
fn concrete_patterns() -> &'static [(Regex, &'static str)] {
    static RE: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    RE.get_or_init(|| {
        [
            // TypeSafe keys, PEM headers, and opaque runs (keys, hashes, ids).
            (r"\bts_[A-Za-z0-9_]{8,}", "credential"),
            (r"-----BEGIN ", "credential"),
            (r"[A-Za-z0-9_+=]*[0-9][A-Za-z0-9_+=]*", "opaque"),
            (r"(?i)(?:://|\bwww\.)", "web address"),
            (r"[@#]", "issue, account or person reference"),
            (r"(?i)\blocalhost\b", "host"),
            (r"\b(?:\d{1,3}\.){3}\d{1,3}\b", "host"),
            (r"\b[A-Za-z][\w.-]*:\d{2,5}\b", "host"),
            (r"[/\\~]", "path"),
            // A Windows drive (`C:\`, `C:Makefile`), but not `option a: retry`.
            (r"(?i)(?:^|[^\w])[a-z]:\S", "path"),
            // Dotfiles (`.env`, `.npmrc`).
            (r#"(?:^|[\s"'(\[{`,;:])\.[A-Za-z][\w.-]*"#, "file name"),
            // `name.ext`, any stem with a letter and any short extension (`a.rs`, `archive.7z`).
            (r"\b[\w-]*[A-Za-z][\w-]*\.[A-Za-z0-9]{1,12}\b", "file name"),
            // Linear / Jira issue keys (`ENG-12`).
            (r"\b[A-Z]{2,10}-[0-9]+\b", "issue reference"),
        ]
        .into_iter()
        .map(|(p, what)| (Regex::new(p).expect("static regex"), what))
        .collect()
    })
}

/// A value that is not an ordinary word: it has a digit or a symbol, or mixed case inside.
fn opaque_value(raw: &str) -> bool {
    let v = raw.trim_end_matches(['.', ',', ';', ':', '!', '?', ')', '"', '\'']);
    v.chars()
        .any(|c| c.is_ascii_digit() || "_+/=.~-".contains(c))
        || v.chars().skip(1).any(|c| c.is_ascii_uppercase())
}

/// Credential values in prose: `Bearer <token>`, `api_key=<value>`, `"secret": "<value>"`,
/// `token: <non-word>`. Ordinary wording ("basic approach", "token rotation",
/// "missing password: ask?") is not a credential.
fn credential_value(text: &str) -> bool {
    static RE: OnceLock<[Regex; 4]> = OnceLock::new();
    let [auth, assign, quoted, colon] = RE.get_or_init(|| {
        const KEY: &str = r"[\w-]*(?:password|passwd|secret|token|api[_-]?key|authorization|cookie|credential|private[_-]?key)[\w-]*";
        [
            Regex::new(r"(?i)\b(?:bearer|basic|token)\s+([A-Za-z0-9._~+/=-]{12,})"),
            Regex::new(&format!(r"(?i)\b{KEY}\s*=\s*\S")),
            Regex::new(&format!(r#"(?i)"{KEY}"\s*:\s*""#)),
            Regex::new(&format!(r"(?i)\b{KEY}\s*:\s*(\S+)")),
        ]
        .map(|r| r.expect("static regex"))
    });
    assign.is_match(text)
        || quoted.is_match(text)
        || [auth, colon]
            .iter()
            .any(|re| re.captures_iter(text).any(|c| opaque_value(&c[1])))
}

/// Refuses text that names something concrete. Returns what was found.
pub fn check_abstract(text: &str) -> Result<(), ReasoningError> {
    let refuse = |what| Err(ReasoningError::NotAbstract(what));
    if tamma_core::redact::redact_known_tokens(text) != text || credential_value(text) {
        return refuse("credential");
    }
    // `e.g.` and `i.e.` are the only dotted short forms allowed.
    let mut plain = text.to_owned();
    for allowed in ["e.g.", "E.g.", "i.e.", "I.e."] {
        plain = plain.replace(allowed, " ");
    }
    for (re, what) in concrete_patterns() {
        let hit = if *what == "opaque" {
            // A run of 20+ characters with a digit, or of 24+ without one.
            re.find_iter(&plain).any(|m| m.as_str().len() >= 20)
                || plain
                    .split(|c: char| !(c.is_ascii_alphanumeric() || "_+=".contains(c)))
                    .any(|w| w.len() >= 24)
        } else {
            re.is_match(&plain)
        };
        if hit {
            return refuse(if *what == "opaque" {
                "credential"
            } else {
                what
            });
        }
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
        let raw_options = a.options.unwrap_or_default();
        if raw_options.len() == 1 || raw_options.len() > MAX_OPTIONS {
            return Err(ReasoningError::Invalid("options"));
        }
        let mut options = BTreeMap::new();
        for (id, description) in raw_options {
            if !(1..=MAX_OPTION_ID_CHARS).contains(&id.len())
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            {
                return Err(ReasoningError::Invalid("option id"));
            }
            check_abstract(&id)?;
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
    fn review_bypasses_are_refused() {
        let q = |s: &str| json!({ "question": format!("Should I look at {s} first?") });
        // Assembled at runtime so the source holds no token-shaped literal.
        let ts_key = format!("ts_{}", "test_fake_key_9942");
        let basic = format!("Basic {}", "dXNlcjpwYXNz");
        let bearer = format!("Bearer {}", "my_super_secret_token_abc");
        let pem = format!("-----BEGIN {} KEY-----", "RSA PRIVATE");
        let lower_key = format!("sk_live_{}", "0123456789abcdef");
        let gh = format!("ghp_{}", "a1b2c3d4e5f6g7h8i9j0k1l2");
        let lin = format!("{}_api_{}", "lin", "0123456789abcdef");
        for (text, what) in [
            (ts_key.as_str(), "credential"),
            (&basic, "credential"),
            (&bearer, "credential"),
            ("api_key=my_secret_value", "credential"),
            ("password=hunter2", "credential"),
            (&pem, "credential"),
            (&lower_key, "credential"),
            (&gh, "credential"),
            (&lin, "credential"),
            ("abcdefabcdefabcdefabcdef", "credential"),
            ("0123456789abcdef0123", "credential"),
            ("123456789012345678901234", "credential"),
            ("ABCDEFGHIJKLMNOPQRSTUVWXYZ", "credential"),
            (".env", "file name"),
            (".gitignore", "file name"),
            (".npmrc", "file name"),
            (".DS_Store", "file name"),
            ("a.rs", "file name"),
            ("x.py", "file name"),
            ("a.out", "file name"),
            ("schema.graphql", "file name"),
            ("app.properties", "file name"),
            ("data.sqlite3", "file name"),
            ("App.xcodeproj", "file name"),
            ("archive.7z", "file name"),
            ("backup.001", "file name"),
            ("Cargo.toml", "file name"),
            ("C:Makefile", "path"),
            ("owner/repo", "path"),
            ("ENG-12", "issue reference"),
            ("TAM-182", "issue reference"),
            ("127.0.0.1", "host"),
            ("192.168.1.5:8080", "host"),
            ("localhost:3000", "host"),
            ("WWW.example", "web address"),
            ("alice@example.com", "issue, account or person reference"),
        ] {
            match ReasoningRequest::parse(q(text)) {
                Err(ReasoningError::NotAbstract(found)) => assert_eq!(found, what, "{text}"),
                other => panic!("{text} was not refused: {other:?}"),
            }
        }
        // Ordinary wording around credentials passes; real values do not.
        for prose in [
            "Is a basic approach enough here?",
            "Should token rotation run before the next step?",
            "The step reports a missing password: ask the person?",
            "Is bearer authentication required for this kind of call?",
            "Token: rotate it later?",
        ] {
            assert!(
                ReasoningRequest::parse(json!({ "question": prose })).is_ok(),
                "{prose}"
            );
        }
        let quoted = format!("{{\"client_secret\": \"{}\"}}", "hunter");
        // Rows are named by position in failure messages, never by value.
        for (n, secret) in [
            "token: abc123",
            "password: hunter2",
            "Authorization: Basic dXNlcjpwYXNz",
            "token AbCdEfGhIjKlMn",
            "secret=hunter",
            quoted.as_str(),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(
                ReasoningRequest::parse(json!({ "question": format!("Is {secret} fine?") })),
                Err(ReasoningError::NotAbstract("credential")),
                "credential row #{n}"
            );
        }
        // Option ids are checked too, and kept short.
        let opts = |id: &str| json!({"question": "Which first?", "options": {id: "first", "other": "second"}});
        assert!(ReasoningRequest::parse(opts(&lower_key.to_lowercase())).is_err());
        assert_eq!(
            ReasoningRequest::parse(opts("a_twenty_one_chars_xx")),
            Err(ReasoningError::Invalid("option id"))
        );
        assert!(ReasoningRequest::parse(opts("retry_with_backoff")).is_ok());
        // Ordinary abstract phrasing still passes, and `options: null` is a yes/no question.
        for ok in [
            "Option a: retry, option b: stop. Which is safer, e.g. after 2 failures in 10:30 minutes?",
            "The plan is 0.8 done, i.e. most steps passed. Continue?",
        ] {
            assert!(ReasoningRequest::parse(json!({"question": ok})).is_ok(), "{ok}");
        }
        let yes_no =
            ReasoningRequest::parse(json!({"question": "Retry?", "options": null})).unwrap();
        assert_eq!(
            yes_no.state(),
            DecisionState::Reasoning(ReasoningState { option_count: 0 })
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
        assert_eq!(sent["questions"][crate::NONE_FITS_QUESTION]["type"], "noul");

        // A confident "none of these fits" is not an answer: the orchestrator asks a person
        // or keeps its normal rule.
        wire.on(
            "POST",
            "/systemone",
            HttpResponse::json(
                200,
                &json!({"model": "jev-1.14.0", "usage": {"input_tokens": 120},
                    "answers": {"answer": {"type": "choice", "choice": "debug", "confidence": 0.8,
                        "probabilities": {"debug": 0.8, "retry": 0.2}},
                        "none_fits": {"type": "noul", "noul": 0.9}}}),
            ),
        );
        let e = crate::DecisionEngine::evaluate(&engine, &req.point(), &req.state());
        assert_eq!(
            req.answer(&e),
            Err(ReasoningError::Unavailable(crate::NONE_FITS.into()))
        );
    }
}
