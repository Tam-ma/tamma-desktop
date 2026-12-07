//! Typed Juice failures. Every way a Juice call can end other than success is one variant, so a
//! caller acts on the variant and never on message text. There is no fallback path: a failure
//! is reported as what it is.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Why a Juice call did not succeed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JuiceFailure {
    /// No credential is stored, or Juice refused it (`401 UNAUTHORIZED`).
    NotSignedIn,
    /// The account has no credits left (`402 INSUFFICIENT_FUNDS`). Nothing was created.
    OutOfCredits,
    /// Juice refused the brief, an image, or a public share (`403 REQUEST_NOT_ALLOWED`), or a
    /// content filter stopped the design (`CONTENT_FILTERED`).
    PromptRefused,
    /// The account already has its limit of active jobs (`429 TOO_MANY_REQUESTS`).
    TooManyJobs,
    /// The design did not finish in time: the wait ran out, or the job hit Juice's own limit.
    Timeout,
    /// The Juice team turned API access off (`403 PLATFORM_ACCESS_DISABLED`).
    AccessDisabled,
    /// No such generation on this account (`404 NOT_FOUND`).
    NotFound,
    /// The job has no design yet, or never will (`409 GENERATION_NOT_COMPLETED`).
    NotCompleted,
    /// The request was invalid (`400 INVALID_REQUEST`, `413 PAYLOAD_TOO_LARGE`).
    InvalidRequest,
    /// The job ran and failed on Juice's side.
    GenerationFailed,
    /// The job was canceled before it finished.
    Canceled,
    /// Juice could not be reached, or answered with something this client cannot read.
    Unavailable,
    /// A create was sent but its reply was lost: Juice may have made the design and charged
    /// for it. It is never retried blindly; the recent designs say whether it exists.
    OutcomeUnknown,
}

impl JuiceFailure {
    /// Every variant, for table-driven callers and tests.
    pub const ALL: [JuiceFailure; 13] = [
        JuiceFailure::NotSignedIn,
        JuiceFailure::OutOfCredits,
        JuiceFailure::PromptRefused,
        JuiceFailure::TooManyJobs,
        JuiceFailure::Timeout,
        JuiceFailure::AccessDisabled,
        JuiceFailure::NotFound,
        JuiceFailure::NotCompleted,
        JuiceFailure::InvalidRequest,
        JuiceFailure::GenerationFailed,
        JuiceFailure::Canceled,
        JuiceFailure::Unavailable,
        JuiceFailure::OutcomeUnknown,
    ];

    /// The stable id used in tool results and events.
    pub const fn as_str(self) -> &'static str {
        match self {
            JuiceFailure::NotSignedIn => "not_signed_in",
            JuiceFailure::OutOfCredits => "out_of_credits",
            JuiceFailure::PromptRefused => "prompt_refused",
            JuiceFailure::TooManyJobs => "too_many_jobs",
            JuiceFailure::Timeout => "timeout",
            JuiceFailure::AccessDisabled => "access_disabled",
            JuiceFailure::NotFound => "not_found",
            JuiceFailure::NotCompleted => "not_completed",
            JuiceFailure::InvalidRequest => "invalid_request",
            JuiceFailure::GenerationFailed => "generation_failed",
            JuiceFailure::Canceled => "canceled",
            JuiceFailure::Unavailable => "unavailable",
            JuiceFailure::OutcomeUnknown => "outcome_unknown",
        }
    }

    /// Only the person can clear this: work must stop and ask them.
    pub const fn needs_person(self) -> bool {
        matches!(
            self,
            JuiceFailure::NotSignedIn | JuiceFailure::OutOfCredits | JuiceFailure::AccessDisabled
        )
    }

    /// The same call may succeed later without any change.
    pub const fn retry_later(self) -> bool {
        matches!(
            self,
            JuiceFailure::TooManyJobs | JuiceFailure::Timeout | JuiceFailure::Unavailable
        )
    }

    /// What to tell the person or the agent. Never carries a credential or a prompt.
    pub const fn message(self) -> &'static str {
        match self {
            JuiceFailure::NotSignedIn => {
                "Juice is not signed in. Sign in under Settings → Connectors → Juice."
            }
            JuiceFailure::OutOfCredits => {
                "The Juice account is out of credits. Nothing was created. Add credits in Juice billing."
            }
            JuiceFailure::PromptRefused => {
                "Juice refused this request under its usage policy. Nothing was created. Send a different brief or image."
            }
            JuiceFailure::TooManyJobs => {
                "The Juice account already has its limit of designs in progress. Nothing was created. Wait for one to finish."
            }
            JuiceFailure::Timeout => "The design did not finish in time.",
            JuiceFailure::AccessDisabled => {
                "Juice turned API access off for this account. Ask the Juice team to turn it back on."
            }
            JuiceFailure::NotFound => "Juice has no such design on this account.",
            JuiceFailure::NotCompleted => "This design is not finished, so it has no page yet.",
            JuiceFailure::InvalidRequest => "Juice did not accept the request.",
            JuiceFailure::GenerationFailed => "Juice could not make the design.",
            JuiceFailure::Canceled => "The design was canceled before it finished.",
            JuiceFailure::Unavailable => "Juice could not be reached.",
            JuiceFailure::OutcomeUnknown => {
                "The request reached Juice but its reply was lost, so Juice may have made the design and spent credits. Check the recent designs with juice.list_generations before creating again."
            }
        }
    }

    /// The failure a documented Juice error code stands for (HTTP errors and job errors).
    pub fn from_code(code: &str) -> Option<JuiceFailure> {
        Some(match code {
            "UNAUTHORIZED" => JuiceFailure::NotSignedIn,
            "INSUFFICIENT_FUNDS" => JuiceFailure::OutOfCredits,
            "REQUEST_NOT_ALLOWED" | "CONTENT_FILTERED" => JuiceFailure::PromptRefused,
            "TOO_MANY_REQUESTS" => JuiceFailure::TooManyJobs,
            "TIMEOUT" => JuiceFailure::Timeout,
            "PLATFORM_ACCESS_DISABLED" => JuiceFailure::AccessDisabled,
            "NOT_FOUND" => JuiceFailure::NotFound,
            "GENERATION_NOT_COMPLETED" => JuiceFailure::NotCompleted,
            "INVALID_REQUEST" | "PAYLOAD_TOO_LARGE" => JuiceFailure::InvalidRequest,
            "GENERATION_FAILED" | "EMPTY_OUTPUT" | "INTERRUPTED" => JuiceFailure::GenerationFailed,
            "INTERNAL_ERROR" | "PLATFORM_UNAVAILABLE" => JuiceFailure::Unavailable,
            _ => return None,
        })
    }

    /// The failure an HTTP status stands for when the body names no known code.
    pub const fn from_status(status: u16) -> JuiceFailure {
        match status {
            401 => JuiceFailure::NotSignedIn,
            402 => JuiceFailure::OutOfCredits,
            403 => JuiceFailure::PromptRefused,
            404 => JuiceFailure::NotFound,
            409 => JuiceFailure::NotCompleted,
            429 => JuiceFailure::TooManyJobs,
            400 | 413 | 422 => JuiceFailure::InvalidRequest,
            _ => JuiceFailure::Unavailable,
        }
    }
}

impl std::fmt::Display for JuiceFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A failed Juice call: the typed failure and the facts Juice gave about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JuiceError {
    pub failure: JuiceFailure,
    /// Facts only: `billing_url`, `retry_after_secs`, `active_jobs`, `max_active_jobs`,
    /// `generation_id`, `code`. Never a credential.
    pub detail: Value,
}

/// Detail keys copied from a Juice error. Anything else is dropped.
const DETAIL_KEYS: [&str; 8] = [
    "billing_url",
    "balance_usd",
    "in_flight_designs",
    "estimated_per_design_usd",
    "active_jobs",
    "max_active_jobs",
    "requested",
    "retry_after_secs",
];

impl JuiceError {
    /// Whether a create that ended in this error may still have been charged. A lost reply
    /// may follow a design Juice made. So may `CONTENT_FILTERED`: Juice's docs list it only as
    /// a job error (the filter stopped the design, maybe partway, after Juice took the create)
    /// and never say a filtered design is not charged. Every other refusal made nothing.
    pub fn may_have_charged(&self) -> bool {
        self.failure == JuiceFailure::OutcomeUnknown || self.detail["code"] == "CONTENT_FILTERED"
    }

    pub fn new(failure: JuiceFailure) -> Self {
        JuiceError {
            failure,
            detail: json!({}),
        }
    }

    /// Adds one fact.
    pub fn with(mut self, key: &str, value: impl Into<Value>) -> Self {
        if let Some(map) = self.detail.as_object_mut() {
            map.insert(key.to_owned(), value.into());
        }
        self
    }

    /// Copies the documented detail fields of a Juice error object (`{code, message, details}`).
    pub fn with_error_object(mut self, error: &Value) -> Self {
        if let Some(code) = error["code"].as_str().filter(|c| is_code(c)) {
            self = self.with("code", code);
        }
        for key in DETAIL_KEYS {
            let value = &error["details"][key];
            if value.is_number() || value.is_boolean() {
                self = self.with(key, value.clone());
            } else if let Some(text) = value.as_str() {
                // Only a Juice billing link is passed on, and only over HTTPS.
                if key == "billing_url" && is_juice_https(text) {
                    self = self.with(key, text);
                }
            }
        }
        self
    }

    pub fn message(&self) -> &'static str {
        self.failure.message()
    }

    /// The result an agent or workflow reads.
    pub fn to_value(&self) -> Value {
        json!({
            "outcome": self.failure.as_str(),
            "message": self.failure.message(),
            "needs_person": self.failure.needs_person(),
            "retry_later": self.failure.retry_later(),
            "detail": self.detail,
        })
    }
}

impl std::fmt::Display for JuiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.failure.message())
    }
}

impl std::error::Error for JuiceError {}

/// The failure a generation's own state stands for: a job that failed or was canceled, or a
/// wait that ran out. `value` is one generation or a `{data: [...]}` list of them. `None` when
/// every job is still fine.
pub fn generation_failure(value: &Value) -> Option<JuiceError> {
    let one = |generation: &Value| {
        let failure = match generation["status"].as_str()? {
            "failed" => generation["error"]["code"]
                .as_str()
                .and_then(JuiceFailure::from_code)
                .unwrap_or(JuiceFailure::GenerationFailed),
            "canceled" => JuiceFailure::Canceled,
            _ => return None,
        };
        let mut error = JuiceError::new(failure).with_error_object(&generation["error"]);
        if let Some(id) = generation["id"].as_str().filter(|id| is_generation_id(id)) {
            error = error.with("generation_id", id);
        }
        Some(error)
    };
    let ended_badly = match value["data"].as_array() {
        Some(list) => list.iter().find_map(one),
        None => one(value),
    };
    ended_badly.or_else(|| {
        (value["timed_out"] == true).then(|| {
            let mut error = JuiceError::new(JuiceFailure::Timeout);
            if let Some(id) = value["id"].as_str().filter(|id| is_generation_id(id)) {
                error = error.with("generation_id", id);
            }
            error
        })
    })
}

/// A Juice generation id: short, and safe to use as a file name.
pub fn is_generation_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// An upper-case identifier such as `INSUFFICIENT_FUNDS`.
fn is_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= 64
        && code
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

/// `https://tryjuice.ai/...` or a subdomain of it, with no user info.
pub(crate) fn is_juice_https(raw: &str) -> bool {
    reqwest::Url::parse(raw).is_ok_and(|url| {
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url
                .host_str()
                .is_some_and(|h| h == "tryjuice.ai" || h.ends_with(".tryjuice.ai"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_failure_has_a_distinct_id_and_a_message() {
        let mut ids = std::collections::BTreeSet::new();
        for failure in JuiceFailure::ALL {
            assert!(ids.insert(failure.as_str()), "{failure} repeats an id");
            assert_eq!(failure.to_string(), failure.as_str());
            assert!(!failure.message().is_empty());
            // The id is the serde form, so results and stored values agree.
            assert_eq!(
                serde_json::to_value(failure).unwrap(),
                json!(failure.as_str())
            );
            let back: JuiceFailure = serde_json::from_value(json!(failure.as_str())).unwrap();
            assert_eq!(back, failure);
        }
        assert_eq!(ids.len(), JuiceFailure::ALL.len());
    }

    #[test]
    fn who_must_act_is_fixed_per_failure() {
        for failure in JuiceFailure::ALL {
            let (person, later) = match failure {
                JuiceFailure::NotSignedIn
                | JuiceFailure::OutOfCredits
                | JuiceFailure::AccessDisabled => (true, false),
                JuiceFailure::TooManyJobs | JuiceFailure::Timeout | JuiceFailure::Unavailable => {
                    (false, true)
                }
                JuiceFailure::PromptRefused
                | JuiceFailure::NotFound
                | JuiceFailure::NotCompleted
                | JuiceFailure::InvalidRequest
                | JuiceFailure::GenerationFailed
                | JuiceFailure::Canceled
                | JuiceFailure::OutcomeUnknown => (false, false),
            };
            assert_eq!(failure.needs_person(), person, "{failure}");
            assert_eq!(failure.retry_later(), later, "{failure}");
            let value = JuiceError::new(failure).to_value();
            assert_eq!(value["outcome"], failure.as_str());
            assert_eq!(value["needs_person"], person);
            assert_eq!(value["retry_later"], later);
            assert_eq!(value["message"], failure.message());
        }
    }

    #[test]
    fn only_a_lost_reply_or_a_filtered_design_may_have_been_charged() {
        let coded = |code: &str| {
            JuiceError::new(JuiceFailure::from_code(code).unwrap())
                .with_error_object(&json!({"code": code}))
        };
        assert!(JuiceError::new(JuiceFailure::OutcomeUnknown).may_have_charged());
        assert!(coded("CONTENT_FILTERED").may_have_charged());
        for code in [
            "UNAUTHORIZED",
            "INSUFFICIENT_FUNDS",
            "REQUEST_NOT_ALLOWED",
            "TOO_MANY_REQUESTS",
            "PLATFORM_ACCESS_DISABLED",
            "INVALID_REQUEST",
            "PAYLOAD_TOO_LARGE",
        ] {
            assert!(!coded(code).may_have_charged(), "{code}");
        }
        assert!(!JuiceError::new(JuiceFailure::PromptRefused).may_have_charged());
    }

    #[test]
    fn documented_codes_and_statuses_map_to_failures() {
        for (code, failure) in [
            ("UNAUTHORIZED", JuiceFailure::NotSignedIn),
            ("INSUFFICIENT_FUNDS", JuiceFailure::OutOfCredits),
            ("REQUEST_NOT_ALLOWED", JuiceFailure::PromptRefused),
            ("CONTENT_FILTERED", JuiceFailure::PromptRefused),
            ("TOO_MANY_REQUESTS", JuiceFailure::TooManyJobs),
            ("TIMEOUT", JuiceFailure::Timeout),
            ("PLATFORM_ACCESS_DISABLED", JuiceFailure::AccessDisabled),
            ("NOT_FOUND", JuiceFailure::NotFound),
            ("GENERATION_NOT_COMPLETED", JuiceFailure::NotCompleted),
            ("INVALID_REQUEST", JuiceFailure::InvalidRequest),
            ("PAYLOAD_TOO_LARGE", JuiceFailure::InvalidRequest),
            ("GENERATION_FAILED", JuiceFailure::GenerationFailed),
            ("EMPTY_OUTPUT", JuiceFailure::GenerationFailed),
            ("INTERRUPTED", JuiceFailure::GenerationFailed),
            ("INTERNAL_ERROR", JuiceFailure::Unavailable),
            ("PLATFORM_UNAVAILABLE", JuiceFailure::Unavailable),
        ] {
            assert_eq!(JuiceFailure::from_code(code), Some(failure), "{code}");
        }
        assert_eq!(JuiceFailure::from_code("SOMETHING_NEW"), None);
        for (status, failure) in [
            (401, JuiceFailure::NotSignedIn),
            (402, JuiceFailure::OutOfCredits),
            (403, JuiceFailure::PromptRefused),
            (404, JuiceFailure::NotFound),
            (409, JuiceFailure::NotCompleted),
            (429, JuiceFailure::TooManyJobs),
            (400, JuiceFailure::InvalidRequest),
            (413, JuiceFailure::InvalidRequest),
            (422, JuiceFailure::InvalidRequest),
            (500, JuiceFailure::Unavailable),
            (503, JuiceFailure::Unavailable),
        ] {
            assert_eq!(JuiceFailure::from_status(status), failure, "{status}");
        }
    }

    #[test]
    fn only_documented_facts_are_copied_from_an_error() {
        let error = json!({
            "code": "INSUFFICIENT_FUNDS",
            "message": "ignored",
            "details": {
                "balance_usd": 0,
                "in_flight_designs": 2,
                "estimated_per_design_usd": 0.4,
                "billing_url": "https://tryjuice.ai/platform/dashboard/billing",
                "access_token": "should-never-be-copied",
                "active_jobs": 12,
                "max_active_jobs": 12,
                "requested": 1,
            }
        });
        let e = JuiceError::new(JuiceFailure::OutOfCredits)
            .with_error_object(&error)
            .with("retry_after_secs", 7);
        assert_eq!(e.detail["code"], "INSUFFICIENT_FUNDS");
        assert_eq!(e.detail["balance_usd"], 0);
        assert_eq!(e.detail["in_flight_designs"], 2);
        assert_eq!(e.detail["active_jobs"], 12);
        assert_eq!(e.detail["requested"], 1);
        assert_eq!(e.detail["retry_after_secs"], 7);
        assert_eq!(
            e.detail["billing_url"],
            "https://tryjuice.ai/platform/dashboard/billing"
        );
        assert!(e.detail.get("access_token").is_none());
        assert_eq!(e.to_string(), JuiceFailure::OutOfCredits.message());
        assert_eq!(e.message(), JuiceFailure::OutOfCredits.message());

        // A link that is not Juice's, a code that is not a code and a non-object detail are dropped.
        let odd =
            json!({"code": "not a code", "details": {"billing_url": "https://example.com/pay"}});
        let e = JuiceError::new(JuiceFailure::OutOfCredits).with_error_object(&odd);
        assert_eq!(e.detail, json!({}));
        let mut bare = JuiceError::new(JuiceFailure::Unavailable);
        bare.detail = json!("text");
        assert_eq!(bare.with("k", 1).detail, json!("text"));
    }

    #[test]
    fn juice_links_must_be_https_on_a_juice_host() {
        for ok in [
            "https://tryjuice.ai/platform/dashboard/billing",
            "https://designs.tryjuice.ai/cooly-breeze-1822",
        ] {
            assert!(is_juice_https(ok), "{ok}");
        }
        for bad in [
            "http://tryjuice.ai/x",
            "https://user:pw@tryjuice.ai/x",
            "https://user@tryjuice.ai/x",
            "https://eviltryjuice.ai/x",
            "https://tryjuice.ai.example.com/x",
            "not a url",
        ] {
            assert!(!is_juice_https(bad), "{bad}");
        }
    }

    #[test]
    fn a_generation_that_ended_badly_is_a_typed_failure() {
        let job = |status: &str, code: Option<&str>| json!({"id": "gen_1", "status": status, "error": code.map(|c| json!({"code": c}))});
        let cases = [
            (job("completed", None), None),
            (job("pending", None), None),
            (job("processing", None), None),
            (job("canceled", None), Some(JuiceFailure::Canceled)),
            (job("failed", None), Some(JuiceFailure::GenerationFailed)),
            (
                job("failed", Some("NEW_CODE")),
                Some(JuiceFailure::GenerationFailed),
            ),
            (
                job("failed", Some("GENERATION_FAILED")),
                Some(JuiceFailure::GenerationFailed),
            ),
            (
                job("failed", Some("EMPTY_OUTPUT")),
                Some(JuiceFailure::GenerationFailed),
            ),
            (
                job("failed", Some("INTERRUPTED")),
                Some(JuiceFailure::GenerationFailed),
            ),
            (
                job("failed", Some("CONTENT_FILTERED")),
                Some(JuiceFailure::PromptRefused),
            ),
            (job("failed", Some("TIMEOUT")), Some(JuiceFailure::Timeout)),
            (
                job("failed", Some("INTERNAL_ERROR")),
                Some(JuiceFailure::Unavailable),
            ),
            (json!({"no": "status"}), None),
        ];
        for (value, expected) in cases {
            let got = generation_failure(&value);
            assert_eq!(got.as_ref().map(|e| e.failure), expected, "{value}");
            if let Some(error) = got {
                assert_eq!(error.detail["generation_id"], "gen_1");
            }
            // The same job inside a list.
            let list = json!({"data": [job("completed", None), value]});
            assert_eq!(generation_failure(&list).map(|e| e.failure), expected);
        }
        let failed = generation_failure(&job("failed", Some("TIMEOUT"))).unwrap();
        assert_eq!(failed.detail["code"], "TIMEOUT");

        // A wait that ran out, for one job and for several.
        let waiting = json!({"id": "gen_2", "status": "processing", "timed_out": true});
        let error = generation_failure(&waiting).unwrap();
        assert_eq!(error.failure, JuiceFailure::Timeout);
        assert_eq!(error.detail["generation_id"], "gen_2");
        let many = json!({"data": [job("processing", None)], "timed_out": true});
        let error = generation_failure(&many).unwrap();
        assert_eq!(error.failure, JuiceFailure::Timeout);
        assert!(error.detail.get("generation_id").is_none());
        // A failed job wins over the wait running out.
        let mixed = json!({"data": [job("failed", None)], "timed_out": true});
        assert_eq!(
            generation_failure(&mixed).unwrap().failure,
            JuiceFailure::GenerationFailed
        );
        // An id that is not a plain id is never passed on.
        let odd = json!({"id": "../x", "status": "canceled"});
        assert!(generation_failure(&odd)
            .unwrap()
            .detail
            .get("generation_id")
            .is_none());
        let odd = json!({"id": "../x", "status": "pending", "timed_out": true});
        assert!(generation_failure(&odd)
            .unwrap()
            .detail
            .get("generation_id")
            .is_none());
    }

    #[test]
    fn generation_ids_are_plain() {
        for (id, ok) in [
            ("gen_0001", true),
            ("a-B_9", true),
            ("", false),
            ("../etc", false),
            ("a b", false),
            ("a/b", false),
            ("a.html", false),
        ] {
            assert_eq!(is_generation_id(id), ok, "{id}");
        }
        assert!(is_generation_id(&"a".repeat(128)));
        assert!(!is_generation_id(&"a".repeat(129)));
    }
}
