//! Jev as a reasoning step for the orchestrator (`jev.decide`).
//!
//! The orchestrator's model writes a question (and optionally a few options and context),
//! Tamma sends it to Jev and hands back Jev's answer. The question is model-written text, so
//! it is checked before it can leave, according to the [`ContextMode`]:
//! - `full` (the default): real text is sent. Known credential shapes are redacted with
//!   `redact_known_tokens`; a request carrying a credential value or naming a secret file
//!   (anything `fs.read.secrets` covers) is refused with [`ReasoningError::Sensitive`].
//! - `abstract` (opt-in privacy): a request that names a path, file, web address, issue or
//!   person, or carries anything shaped like a credential, is refused with
//!   [`ReasoningError::NotAbstract`] and never sent.
//!
//! The typed [`DecisionState::Reasoning`] state itself carries no text at all, and no question,
//! context or option text is ever written to events.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    Answer, ContextMode, DecisionMode, DecisionPoint, DecisionState, Evaluation, Question,
    MAX_DEADLINE,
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
/// Larger bounds for real text in `full` mode (the whole request stays under Jev's 32 KiB).
const MAX_FULL_QUESTION_CHARS: usize = 2000;
const MAX_FULL_CONTEXT_CHARS: usize = 12_000;
const MAX_FULL_OPTION_CHARS: usize = 500;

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
    /// The request carried secret material (`full` mode); it was not sent.
    #[error("the request carries a {0}; remove it and ask again")]
    Sensitive(&'static str),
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
            Self::Sensitive(_) => "jev.sensitive",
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

impl ReasoningAnswer {
    /// The number a `jev.answer` threshold is compared with: the chosen option's probability,
    /// or the more likely side of a yes/no. Never the Choice `confidence`, which is the top
    /// probability rescaled from the even spread and so sits on another scale.
    pub fn strength(&self) -> f64 {
        match (&self.choice, self.yes) {
            (Some(choice), _) => self.probabilities.get(choice).copied().unwrap_or(0.0),
            (None, Some(p)) => p.max(1.0 - p),
            (None, None) => 0.0,
        }
    }
}

/// A checked reasoning request. Only [`ReasoningRequest::parse`] builds one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReasoningRequest {
    question: String,
    context: Option<String>,
    options: BTreeMap<String, String>,
    mode: ContextMode,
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

/// Credential values in prose: `Bearer <token>`, `api_key=<value>`, `"secret": "<value>"`
/// (also with `\"` or `'` quotes, as in JSON inside JSON), `token: <non-word>`, a password in
/// a URL (`scheme://user:pass@host`), and an `Authorization:` header with a value. Ordinary
/// wording ("basic approach", "token rotation", "missing password: ask?") is not a credential.
fn credential_value(text: &str) -> bool {
    static RE: OnceLock<[Regex; 6]> = OnceLock::new();
    let [auth, assign, quoted, colon, userinfo, header] = RE.get_or_init(|| {
        const KEY: &str = r"[\w-]*(?:password|passwd|secret|token|api[_-]?key|authorization|cookie|credential|private[_-]?key)[\w-]*";
        // An optional quote, escaped or not: `"`, `\"` or `'`.
        const Q: &str = r#"(?:\\?["'])"#;
        [
            Regex::new(r"(?i)\b(?:bearer|basic|token)\s+([A-Za-z0-9._~+/=-]{8,})"),
            Regex::new(&format!(r"(?i)\b{KEY}{Q}?\s*=\s*\S")),
            Regex::new(&format!(r"(?i){Q}{KEY}{Q}\s*:\s*{Q}")),
            Regex::new(&format!(r#"(?i)\b{KEY}{Q}?\s*:\s*{Q}?([^\s\\"']+)"#)),
            Regex::new(r"://[^/\s@]*:[^/\s@]+@"),
            Regex::new(&format!(r"(?i)\bauthorization{Q}?\s*:\s*\S+\s+(\S+)")),
        ]
        .map(|r| r.expect("static regex"))
    });
    assign.is_match(text)
        || quoted.is_match(text)
        || userinfo.is_match(text)
        || header.captures_iter(text).any(|c| {
            !c[1]
                .trim_start_matches(['"', '\'', '\\'])
                .starts_with("[REDACTED]")
        })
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

/// `full` mode: refuses credential values and anything naming a secret file (the paths
/// `fs.read.secrets` covers), then redacts known credential shapes.
pub(crate) fn check_sensitive(text: &str) -> Result<String, ReasoningError> {
    static TYPESAFE_KEY: OnceLock<Regex> = OnceLock::new();
    let typesafe_key =
        TYPESAFE_KEY.get_or_init(|| Regex::new(r"\bts_[A-Za-z0-9_]{8,}").expect("static regex"));
    if credential_value(text) || text.contains("-----BEGIN ") || typesafe_key.is_match(text) {
        return Err(ReasoningError::Sensitive("credential"));
    }
    // Shell operators (`&&`, `&`, `#`) and URL query separators (`?`, `&`, `=`) split words
    // too, so `cat .env&&ls` or `?file=.env&x=1` still name `.env`.
    let names_secret = text
        .split(|c: char| c.is_whitespace() || "\"'`()[]{}<>,;|=&#?".contains(c))
        .map(|w| w.trim_end_matches(['.', ':', '!']))
        // A trailing glob (`.env*`) is checked without it too; `.docker/*` keeps its own.
        .flat_map(|w| [w, w.trim_end_matches('*')])
        .map(path_candidate)
        .filter(|w| {
            w.contains(['/', '.']) || BARE_SECRET_NAMES.contains(&w.to_ascii_lowercase().as_str())
        })
        .any(|w| tamma_sensitive_paths::is_secret_path(std::path::Path::new(&w)));
    if names_secret {
        return Err(ReasoningError::Sensitive("secret file"));
    }
    Ok(tamma_core::redact::redact_known_tokens(text))
}

/// Secret file names that have no dot or slash, so they would not look like a path.
const BARE_SECRET_NAMES: [&str; 5] = ["id_rsa", "id_ed25519", "id_ecdsa", "id_dsa", "kubeconfig"];

/// A word as the path it may name: `\` separators become `/`, a `:line[:col]` suffix and a
/// `ref:` prefix (`HEAD:.env`) are dropped, and a drive letter (`C:/…`) is kept.
fn path_candidate(word: &str) -> String {
    let mut w = word.replace('\\', "/");
    while let Some((head, tail)) = w.rsplit_once(':') {
        if tail.is_empty() || !tail.bytes().all(|b| b.is_ascii_digit()) {
            break;
        }
        w = head.to_owned();
    }
    if let Some((head, tail)) = w.rsplit_once(':') {
        let drive = head.len() == 1 && head.bytes().all(|b| b.is_ascii_alphabetic());
        if !(drive && tail.starts_with('/')) {
            w = tail.to_owned();
        }
    }
    w
}

fn bounded(
    text: &str,
    limits: (usize, usize),
    field: &'static str,
    mode: ContextMode,
) -> Result<String, ReasoningError> {
    let t = text.trim();
    let max = match mode {
        ContextMode::Abstract => limits.0,
        ContextMode::Full => limits.1,
    };
    if t.is_empty() || t.chars().count() > max || t.chars().any(|c| c.is_control() && c != '\n') {
        return Err(ReasoningError::Invalid(field));
    }
    match mode {
        ContextMode::Abstract => {
            check_abstract(t)?;
            Ok(t.to_owned())
        }
        ContextMode::Full => check_sensitive(t),
    }
}

impl ReasoningRequest {
    /// Parses and checks the orchestrator's `jev.decide` arguments:
    /// `{question, context?, options?: {id: description}}`. Without options the question is
    /// a yes/no question. `mode` decides how the text is checked (see the module docs).
    pub fn parse(args: Value, mode: ContextMode) -> Result<Self, ReasoningError> {
        let a: Args = serde_json::from_value(args)
            .map_err(|_| ReasoningError::Invalid("expected question, context and options"))?;
        let question = bounded(
            &a.question,
            (MAX_QUESTION_CHARS, MAX_FULL_QUESTION_CHARS),
            "question",
            mode,
        )?;
        let context = a
            .context
            .filter(|c| !c.trim().is_empty())
            .map(|c| {
                bounded(
                    &c,
                    (MAX_CONTEXT_CHARS, MAX_FULL_CONTEXT_CHARS),
                    "context",
                    mode,
                )
            })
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
            let description = bounded(
                &description,
                (MAX_OPTION_CHARS, MAX_FULL_OPTION_CHARS),
                "option",
                mode,
            )?;
            options.insert(id, description);
        }
        Ok(Self {
            question,
            context,
            options,
            mode,
        })
    }

    /// The context mode this request was checked under.
    pub fn mode(&self) -> ContextMode {
        self.mode
    }

    /// The Jev point for this request (recommend-only: Jev answers, the orchestrator acts).
    pub fn point(&self) -> DecisionPoint {
        let mut instructions = self.question.clone();
        let mut untrusted = None;
        match (&self.context, self.mode) {
            // Abstract context is checked to name nothing concrete, so it stays with the
            // question, as before.
            (Some(context), ContextMode::Abstract) => {
                instructions.push_str("\nAbstract context: ");
                instructions.push_str(context);
            }
            // Real text is untrusted data: it goes in the request state's untrusted field,
            // never in the instructions.
            (Some(context), ContextMode::Full) => {
                untrusted = crate::point_context::PointContext::reasoning(context);
            }
            (None, _) => {}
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
        point.context = untrusted;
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

#[cfg(all(test, feature = "jev"))]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::JevEngine;
    use serde_json::json;
    use std::sync::Arc;
    use tamma_connectors::{http::HttpResponse, testing::Scripted, vault::Secret};

    /// The abstract (privacy) mode keeps `check_abstract`.
    fn parse(args: Value) -> Result<ReasoningRequest, ReasoningError> {
        ReasoningRequest::parse(args, ContextMode::Abstract)
    }

    fn not_abstract(args: Value) -> &'static str {
        match parse(args) {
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
            parse(json!({"question": "Which?", "options": {"only": "one"}})),
            Err(ReasoningError::Invalid("options"))
        );
        assert_eq!(
            parse(json!({"question": "x", "path": "y"}))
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
            match parse(q(text)) {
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
            assert!(parse(json!({ "question": prose })).is_ok(), "{prose}");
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
                parse(json!({ "question": format!("Is {secret} fine?") })),
                Err(ReasoningError::NotAbstract("credential")),
                "credential row #{n}"
            );
        }
        // Option ids are checked too, and kept short.
        let opts = |id: &str| json!({"question": "Which first?", "options": {id: "first", "other": "second"}});
        assert!(parse(opts(&lower_key.to_lowercase())).is_err());
        assert_eq!(
            parse(opts("a_twenty_one_chars_xx")),
            Err(ReasoningError::Invalid("option id"))
        );
        assert!(parse(opts("retry_with_backoff")).is_ok());
        // Ordinary abstract phrasing still passes, and `options: null` is a yes/no question.
        for ok in [
            "Option a: retry, option b: stop. Which is safer, e.g. after 2 failures in 10:30 minutes?",
            "The plan is 0.8 done, i.e. most steps passed. Continue?",
        ] {
            assert!(parse(json!({"question": ok})).is_ok(), "{ok}");
        }
        let yes_no = parse(json!({"question": "Retry?", "options": null})).unwrap();
        assert_eq!(
            yes_no.state(),
            DecisionState::Reasoning(ReasoningState { option_count: 0 })
        );
    }

    #[test]
    fn abstract_request_reaches_jev_and_maps_the_answer() {
        let req = parse(json!({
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
                    "answers": {"answer": {"type": "choice", "choice": "debug", "confidence": 0.6,
                        "probabilities": {"debug": 0.8, "retry": 0.2}}}}),
            ),
        );
        let engine =
            JevEngine::gated(true, Some(Secret::new("fixture").unwrap()), wire.clone()).unwrap();
        let e = crate::DecisionEngine::evaluate(&engine, &req.point(), &req.state());
        let answer = req.answer(&e).unwrap();
        assert_eq!(answer.choice.as_deref(), Some("debug"));
        // Thresholds compare the chosen option's probability, not the rescaled confidence.
        assert_eq!((answer.confidence, answer.strength()), (Some(0.6), 0.8));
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
                    "answers": {"answer": {"type": "choice", "choice": "debug", "confidence": 0.6,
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

    #[test]
    fn full_mode_sends_real_text_redacted_and_never_secret_files() {
        let full = |v: Value| ReasoningRequest::parse(v, ContextMode::Full);
        // Real code and text pass in full mode, which abstract mode refuses.
        let real = json!({
            "question": "Should I rewrite /home/sam/shop/src/cart.rs before adding tests?",
            "context": "fn total(items: &[Item]) -> u64 { items.iter().map(|i| i.price).sum() } // see issue #42",
            "options": {"rewrite": "Rewrite cart.rs first", "tests": "Add tests in cart_test.rs"},
        });
        assert!(parse(real.clone()).is_err());
        let req = full(real).unwrap();
        assert_eq!(req.mode(), ContextMode::Full);
        let point = req.point();
        let Question::Choice { instructions, .. } = &point.questions[ANSWER] else {
            panic!("expected a choice");
        };
        // The question is the instruction; the context is untrusted data in its own field,
        // the same convention as the fixed points' real context.
        assert!(instructions.contains("cart.rs") && !instructions.contains("fn total"));
        let context = point.context.as_ref().unwrap();
        assert!(context.get("context").unwrap().starts_with("fn total"));
        let wire = Arc::new(Scripted::new());
        wire.on(
            "POST",
            "/systemone",
            HttpResponse::json(
                200,
                &json!({"model": "jev-1.14.0", "usage": {"input_tokens": 90},
                    "answers": {"answer": {"type": "choice", "choice": "tests", "confidence": 0.4,
                        "probabilities": {"rewrite": 0.3, "tests": 0.7}}}}),
            ),
        );
        let engine =
            JevEngine::gated(true, Some(Secret::new("fixture").unwrap()), wire.clone()).unwrap();
        crate::DecisionEngine::evaluate(&engine, &point, &req.state());
        let sent: Value =
            serde_json::from_slice(wire.requests()[0].body.as_ref().unwrap()).unwrap();
        assert!(
            sent["state"][crate::point_context::UNTRUSTED_FIELD]["context"]
                .as_str()
                .unwrap()
                .starts_with("fn total")
        );
        assert!(!sent["questions"].to_string().contains("fn total"));
        // Known credential shapes are redacted, never sent.
        let token = format!("ghp_{}", "x1".repeat(18));
        let req =
            full(json!({"question": "Retry?", "context": format!("auth failed with {token}")}))
                .unwrap();
        let context = req.point().context.unwrap();
        let context = context.get("context").unwrap();
        assert!(!context.contains(&token));
        assert!(context.contains("[REDACTED]"));
        // Abstract context stays with the question, as before; there is no untrusted field.
        let req =
            parse(json!({"question": "Retry?", "context": "Two prior attempts failed."})).unwrap();
        let point = req.point();
        assert!(point.context.is_none());
        let Question::Noul { instructions } = &point.questions[ANSWER] else {
            panic!("expected a yes/no question");
        };
        assert!(instructions.ends_with("Abstract context: Two prior attempts failed."));
        // Credential values and secret files (`fs.read.secrets`) are refused; rows by index.
        let pem = format!("-----BEGIN {} KEY-----", "RSA PRIVATE");
        let typesafe = format!("The call got 401 with {}_{}.", "ts", "live_abcd1234567890");
        for (n, text) in [
            "password=hunter2",
            pem.as_str(),
            "The .env file sets the port; keep it?",
            "Read ~/.ssh/id_rsa first?",
            "Copy /home/sam/.aws/credentials over?",
            "Is server.pem still valid?",
            typesafe.as_str(),
            "Line .env:12 sets the port; keep it?",
            "Is server.pem:4 the bad line?",
            "Compare HEAD:.env.local with the working copy?",
            r"Open C:\Users\sam\.ssh\config first?",
            r"Copy C:\app\.env.local over?",
            "Is id_rsa still the key in use?",
            "Is id_ed25519 still the key in use?",
            "Is id_ecdsa still the key in use?",
            "Is id_dsa still the key in use?",
            "Should kubeconfig point at staging?",
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(
                full(json!({"question": "Go on?", "context": text}))
                    .map(|_| ())
                    .map_err(|e| e.code()),
                Err("jev.sensitive"),
                "row #{n}"
            );
        }
        // The shared checks also catch shell operators, escaped JSON, URL passwords and
        // Authorization headers; rows by index.
        let pw = format!("{}{}", "s3cr3t", "Pass");
        let short = format!("{}{}", "abc", "12345");
        for (n, text) in [
            "Did cat .env&&ls work?".to_owned(),
            "Was ?file=.env&x=1 the request?".to_owned(),
            format!("The body was {{\\\"password\\\": \\\"{pw}\\\"}}; resend?"),
            format!("The body was {{'password': '{pw}'}}; resend?"),
            format!("Connect with postgres://admin:{pw}@db.internal:5432/prod?"),
            format!("Send Authorization: Bearer {short} again?"),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(
                full(json!({"question": "Go on?", "context": text}))
                    .map(|_| ())
                    .map_err(|e| e.code()),
                Err("jev.sensitive"),
                "shared row #{n}"
            );
        }
        // Templates and public keys are not secret.
        assert!(full(json!({"question": "Copy .env.example to start?"})).is_ok());
        assert!(full(json!({"question": "Add id_ed25519.pub to the list?"})).is_ok());
        // Ordinary paths with lines, refs and drive letters still pass; rows by index.
        for (n, text) in [
            "Fix src/cart.rs:42 first?",
            "Compare HEAD:src/cart.rs with main?",
            r"Open C:\app\src\main.rs first?",
            "Keep the parts_list_builder helper?",
        ]
        .into_iter()
        .enumerate()
        {
            assert!(
                full(json!({"question": "Go on?", "context": text})).is_ok(),
                "row #{n}"
            );
        }
    }
}
