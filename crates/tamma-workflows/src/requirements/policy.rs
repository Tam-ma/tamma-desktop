//! The requirements policy: which stage runs next, when the person is asked, and when the flow
//! ends. A field-for-field port of Tamma's `DesktopRequirementsPolicy` (Tam-ma/tamma #626), so a
//! run without a seat (`adl.requirements`) follows exactly the rules the server applies to
//! `desktop-requirements`.
//!
//! ```text
//! assess → proceed | clarify | escalate
//!   proceed  → write
//!   escalate → escalate (needs_person)
//!   clarify  → ask → WAIT: answer | proceed | escalate
//!                answer  → incorporate → assess
//!                proceed → write, on stated assumptions
//!              A follow-up round runs only when incorporate reported new_questions;
//!              at max_rounds (default 1) the flow writes on stated assumptions.
//! write → approve WAIT: approve | change
//!   approve → complete (the document hash; Desktop then starts planning)
//!   change  → incorporate → assess → …
//! ```
//!
//! The state holds stage names, counters, the open questions and the document's hash: never the
//! request, the answers or the document (those stay in the local data row).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{
    DocRef, ReceiptStatus, ReqDecision, ReqQuestion, ReqReceipt, ReqWait, Verdict, WaitChoice,
};

pub const ASSESS: &str = "assess";
pub const ASK: &str = "ask";
pub const INCORPORATE: &str = "incorporate";
pub const WRITE: &str = "write";
/// The stages whose results a requirements run keeps, which a later step may read
/// (`reads_stages`).
pub const STAGES: &[&str] = &[ASSESS, ASK, INCORPORATE, WRITE];
pub const APPROVE: &str = "approve";
const COMPLETE: &str = "complete";
const ESCALATE: &str = "escalate";
const HALT: &str = "halt";

pub const DEFAULT_MAX_ROUNDS: u32 = 1;
pub const DEFAULT_WAIT_SECS: u64 = 86_400;
pub const MAX_STEPS: u32 = 40;
pub const MAX_RETRIES: u32 = 2;
pub const MAX_QUESTIONS: usize = 5;
pub const MAX_QUESTION_CHARS: usize = 500;
pub const MAX_OPTIONS: usize = 5;
pub const MAX_OPTION_CHARS: usize = 160;

pub const CHOICE_ANSWER: &str = "answer";
pub const CHOICE_PROCEED: &str = "proceed";
pub const CHOICE_ESCALATE: &str = "escalate";
pub const CHOICE_APPROVE: &str = "approve";
pub const CHOICE_CHANGE: &str = "change";
/// The action catalog key governing requirements approval waits.
pub const APPROVE_ACTION_KEY: &str = "doc.accept.acceptance_criteria";
/// Assumption reason recorded when the person explicitly chooses `proceed` to skip questions.
pub const REASON_USER_SKIPPED: &str = "user_skipped";
/// Assumption reason recorded when `proceed` was not chosen by the person (never grants the
/// `user_skipped` auto-approval exception).
pub const REASON_SKIPPED_NOT_BY_PERSON: &str = "skipped_not_by_person";
/// Every choice a requirements wait offers (`requirements.respond`). Desktop's shell checks
/// the same list (`tests/shell_contract.rs` keeps the two equal).
pub const CHOICES: &[&str] = &[
    CHOICE_ANSWER,
    CHOICE_PROCEED,
    CHOICE_ESCALATE,
    CHOICE_APPROVE,
    CHOICE_CHANGE,
];

/// A pending wait for the person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingWait {
    pub wait_id: String,
    pub kind: String,
    pub reason_code: String,
    pub question: String,
    pub options: Vec<WaitChoice>,
    #[serde(default)]
    pub questions: Vec<ReqQuestion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_key: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub assumed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assumption_reason: Option<String>,
    pub expires_at_ms: i64,
}

/// One run's policy state (persisted as JSON; the local engine's "run token").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub stage: String,
    pub steps: u32,
    #[serde(default)]
    pub attempts: BTreeMap<String, u32>,
    pub rounds: u32,
    pub max_rounds: u32,
    pub wait_secs: u64,
    #[serde(default)]
    pub open_questions: Vec<ReqQuestion>,
    #[serde(default)]
    pub asked_keys: Vec<String>,
    #[serde(default)]
    pub new_questions: bool,
    #[serde(default)]
    pub assumed: bool,
    #[serde(default)]
    pub assumption_reason: Option<String>,
    #[serde(default)]
    pub changes: u32,
    #[serde(default)]
    pub is_change: bool,
    #[serde(default)]
    pub cause_unknown: bool,
    #[serde(default)]
    pub document: Option<DocRef>,
    #[serde(default)]
    pub pending: Option<PendingWait>,
    #[serde(default)]
    pub wait_seq: u32,
    #[serde(default)]
    pub last_stage: Option<String>,
    #[serde(default)]
    pub reason_code: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
}

impl State {
    /// A new run at `assess`. `max_rounds` is clamped to 1–10, the wait to 60 s–24 h.
    pub fn initial(max_rounds: u32, wait_secs: u64) -> Self {
        State {
            stage: ASSESS.into(),
            steps: 0,
            attempts: BTreeMap::new(),
            rounds: 0,
            max_rounds: if max_rounds == 0 {
                DEFAULT_MAX_ROUNDS
            } else {
                max_rounds.clamp(1, 10)
            },
            wait_secs: if wait_secs == 0 {
                DEFAULT_WAIT_SECS
            } else {
                wait_secs.clamp(60, DEFAULT_WAIT_SECS)
            },
            open_questions: Vec::new(),
            asked_keys: Vec::new(),
            new_questions: false,
            assumed: false,
            assumption_reason: None,
            changes: 0,
            is_change: false,
            cause_unknown: false,
            document: None,
            pending: None,
            wait_seq: 0,
            last_stage: None,
            reason_code: None,
            message: None,
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self.stage.as_str(), COMPLETE | ESCALATE | HALT)
    }

    /// What the client does now: run the stage, answer the wait, or the run's end.
    pub fn decision(&self) -> ReqDecision {
        if let Some(w) = &self.pending {
            return ReqDecision::Await(ReqWait {
                wait_id: w.wait_id.clone(),
                stage_id: self.stage.clone(),
                kind: w.kind.clone(),
                reason_code: Some(w.reason_code.clone()),
                question: w.question.clone(),
                options: w.options.clone(),
                questions: w.questions.clone(),
                action_key: w.action_key.clone(),
                assumed: w.assumed,
                assumption_reason: w.assumption_reason.clone(),
                expires_at_ms: Some(w.expires_at_ms),
            });
        }
        match self.stage.as_str() {
            COMPLETE => ReqDecision::Complete {
                document: self.document.clone(),
                assumed: self.assumed,
                next_workflow_id: Some(super::NEXT_WORKFLOW_ID.into()),
            },
            HALT => ReqDecision::Halt {
                code: self.reason_code.clone().unwrap_or_else(|| "halted".into()),
                message: self.message.clone().unwrap_or_else(|| "halted".into()),
            },
            ESCALATE => ReqDecision::Escalate {
                stage_id: self.last_stage.clone().unwrap_or_else(|| "done".into()),
                reason_code: self
                    .reason_code
                    .clone()
                    .unwrap_or_else(|| "escalated".into()),
                message: self.message.clone().unwrap_or_else(|| "escalated".into()),
            },
            stage => ReqDecision::Execute {
                stage_id: stage.to_owned(),
                step_seq: self.steps + 1,
                brain_role: None,
                reads_stages: Vec::new(),
            },
        }
    }

    /// The receipt of the current stage. `now_ms` stamps any wait it opens.
    pub fn advance(&self, receipt: &ReqReceipt, now_ms: i64) -> State {
        if self.is_terminal() {
            return self.clone();
        }
        let mut next = self.clone();
        next.steps += 1;
        next.pending = None;
        match receipt.status {
            ReceiptStatus::Blocked | ReceiptStatus::Failed | ReceiptStatus::NeedsRevision => {
                return next.retry();
            }
            ReceiptStatus::Succeeded => {}
        }
        match self.stage.as_str() {
            ASSESS => {
                if receipt.cause_unknown == Some(true) {
                    next.cause_unknown = true;
                }
                match receipt.verdict {
                    Some(Verdict::Proceed) => next.go(WRITE),
                    Some(Verdict::Escalate) => {
                        // Never terminate/cancel parent work on Verdict::Escalate: ask the
                        // person concrete clarifying questions if a round remains, or write a
                        // concrete requirements draft with stated assumptions/open points for
                        // the person to approve or revise.
                        if next.rounds < next.max_rounds {
                            next.go(ASK)
                        } else {
                            next.into_write("needs_person")
                        }
                    }
                    Some(Verdict::Clarify) => next.after_clarify(),
                    None => next.retry(),
                }
            }
            ASK => {
                let fresh = next.fresh_questions(&receipt.questions);
                if fresh.is_empty() {
                    next.into_write("no_new_questions")
                } else {
                    next.pause_for_answers(fresh, now_ms)
                }
            }
            INCORPORATE => {
                next.new_questions = receipt.new_questions == Some(true);
                next.is_change = false;
                next.go(ASSESS)
            }
            WRITE => match &receipt.document {
                Some(doc) => {
                    next.document = Some(doc.clone());
                    next.pause_for_approval(now_ms)
                }
                None => next.retry(),
            },
            other => {
                let message = format!("Unknown requirements stage '{other}'.");
                next.terminal(ESCALATE, "unknown_stage", &message)
            }
        }
    }

    /// The person's choice at `ask` or `approve` (`None` = the wait expired).
    pub fn apply_human(&self, choice: Option<&str>) -> State {
        self.apply_human_by(choice, Some("person"))
    }

    /// A response to `ask` or `approve` attributed to `answered_by` (`None` = the wait expired).
    /// Only an explicit `"person"` choice of `proceed` records [`REASON_USER_SKIPPED`]; any other
    /// responder records [`REASON_SKIPPED_NOT_BY_PERSON`] so automation cannot grant itself the
    /// `user_skipped` exception.
    pub fn apply_human_by(&self, choice: Option<&str>, answered_by: Option<&str>) -> State {
        if self.is_terminal() {
            return self.clone();
        }
        let mut next = self.clone();
        next.pending = None;
        let Some(choice) = choice else {
            return self.clone();
        };
        if self.pending.is_none() {
            return next.terminal(
                ESCALATE,
                "unexpected_response",
                "The run was not waiting for an answer.",
            );
        }
        let c = choice.trim().to_ascii_lowercase();
        match (self.stage.as_str(), c.as_str()) {
            (ASK, CHOICE_ANSWER) => {
                next.is_change = false;
                next.go(INCORPORATE)
            }
            (ASK, CHOICE_PROCEED) => {
                let reason = if answered_by == Some("person") {
                    REASON_USER_SKIPPED
                } else {
                    REASON_SKIPPED_NOT_BY_PERSON
                };
                next.into_write(reason)
            }
            (APPROVE, CHOICE_APPROVE) => {
                next.terminal(COMPLETE, "approved", "Requirements approved.")
            }
            (APPROVE, CHOICE_CHANGE) => {
                next.changes += 1;
                next.is_change = true;
                next.go(INCORPORATE)
            }
            _ => next.terminal(
                ESCALATE,
                "needs_person",
                "A person needs to decide on this request.",
            ),
        }
    }

    /// The person cancelled the run.
    pub fn cancel(&self) -> State {
        if self.is_terminal() {
            return self.clone();
        }
        let mut next = self.clone();
        next.pending = None;
        next.terminal(HALT, "cancelled", "Cancelled by the user.")
    }

    /// Asks only while a round is left and, after the first round, only when the last answers
    /// opened a new question; otherwise writes the document on stated assumptions.
    fn after_clarify(self) -> State {
        if self.rounds >= self.max_rounds {
            return self.into_write("round_cap");
        }
        if self.rounds > 0 && !self.new_questions {
            return self.into_write("no_new_questions");
        }
        self.go(ASK)
    }

    fn go(mut self, stage: &str) -> State {
        self.stage = stage.into();
        self
    }

    fn into_write(mut self, reason: &str) -> State {
        self.stage = WRITE.into();
        self.assumed = true;
        if self.assumption_reason.is_none() {
            self.assumption_reason = Some(reason.into());
        }
        self
    }

    fn retry(mut self) -> State {
        let used = self.attempts.get(&self.stage).copied().unwrap_or(0) + 1;
        self.attempts.insert(self.stage.clone(), used);
        self
    }

    fn terminal(mut self, stage: &str, reason: &str, message: &str) -> State {
        self.last_stage = Some(std::mem::replace(&mut self.stage, stage.into()));
        self.reason_code = Some(reason.into());
        self.message = Some(message.into());
        self.pending = None;
        self
    }

    fn fresh_questions(&self, asked: &[ReqQuestion]) -> Vec<ReqQuestion> {
        let mut seen: std::collections::BTreeSet<String> =
            self.asked_keys.iter().cloned().collect();
        let round = self.rounds + 1;
        let mut list = Vec::new();
        for q in asked {
            if q.text.trim().is_empty() {
                continue;
            }
            let key = question_key(&q.text);
            if key.is_empty() || !seen.insert(key) {
                continue;
            }
            let id = if q.id.trim().is_empty() {
                format!("r{round}q{}", list.len() + 1)
            } else {
                q.id.clone()
            };
            list.push(ReqQuestion {
                id,
                text: q.text.trim().to_owned(),
                options: q.options.iter().take(MAX_OPTIONS).cloned().collect(),
            });
            if list.len() == MAX_QUESTIONS {
                break;
            }
        }
        list
    }

    fn pause_for_answers(mut self, questions: Vec<ReqQuestion>, now_ms: i64) -> State {
        self.wait_seq += 1;
        self.rounds += 1;
        self.stage = ASK.into();
        self.new_questions = false;
        self.asked_keys
            .extend(questions.iter().map(|q| question_key(&q.text)));
        self.open_questions = questions.clone();
        self.pending = Some(PendingWait {
            wait_id: format!("wait-{ASK}-{}", self.wait_seq),
            kind: "question".into(),
            reason_code: "clarifying_questions".into(),
            question: if questions.len() == 1 {
                "Tamma has a question about this request.".into()
            } else {
                format!(
                    "Tamma has {} questions about this request.",
                    questions.len()
                )
            },
            options: vec![
                WaitChoice::for_orc(CHOICE_ANSWER, "Answer the questions"),
                // Skipping the questions is the person's (the answer path refuses it from
                // anyone else).
                WaitChoice::new(CHOICE_PROCEED, "Skip: go ahead and state the assumptions"),
                WaitChoice::for_orc(CHOICE_ESCALATE, "Hand it to a person"),
            ],
            questions,
            action_key: None,
            assumed: false,
            assumption_reason: None,
            expires_at_ms: self.expiry(now_ms),
        });
        self
    }

    fn pause_for_approval(mut self, now_ms: i64) -> State {
        self.wait_seq += 1;
        self.stage = APPROVE.into();
        self.pending = Some(PendingWait {
            wait_id: format!("wait-{APPROVE}-{}", self.wait_seq),
            kind: "plan_decision".into(),
            reason_code: "requirements_review".into(),
            question: "Approve these requirements, or ask for a change.".into(),
            options: vec![
                // The dial's approval and the late change keep their own gates.
                WaitChoice::for_orc(CHOICE_APPROVE, "Approve"),
                WaitChoice::for_orc(CHOICE_CHANGE, "Ask for a change"),
            ],
            questions: Vec::new(),
            action_key: Some(APPROVE_ACTION_KEY.into()),
            assumed: self.assumed,
            assumption_reason: self
                .assumed
                .then(|| self.assumption_reason.clone())
                .flatten(),
            expires_at_ms: self.expiry(now_ms),
        });
        self
    }

    fn expiry(&self, now_ms: i64) -> i64 {
        now_ms
            .saturating_add(i64::try_from(self.wait_secs.saturating_mul(1000)).unwrap_or(i64::MAX))
    }
}

/// Letters and digits (any script), lower-cased, single spaces: two wordings of one question
/// that differ only in case and punctuation match.
pub fn question_key(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut gap = false;
    for c in text.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            if gap && !out.is_empty() {
                out.push(' ');
            }
            gap = false;
            out.push(c);
        } else {
            gap = true;
        }
    }
    out
}

/// A short label for the stage, for the thread's status line.
pub fn stage_label(stage_id: &str, waiting_for_human: bool) -> &'static str {
    match stage_id {
        ASSESS => "Checking the request",
        ASK if waiting_for_human => "Waiting for your answers",
        ASK => "Writing questions",
        INCORPORATE => "Adding your answers",
        WRITE => "Writing the requirements",
        APPROVE => "Waiting for your approval",
        _ => "Gathering requirements",
    }
}

/// Every wait this computer's requirements policy asks, for the answer rule's check of its
/// marks.
#[cfg(test)]
pub(crate) fn every_wait_for_tests() -> Vec<ReqWait> {
    let question = ReqQuestion {
        id: "q1".into(),
        text: "Which format?".into(),
        options: Vec::new(),
    };
    [
        State::initial(3, 0).pause_for_answers(vec![question], 0),
        State::initial(3, 0).pause_for_approval(0),
    ]
    .into_iter()
    .map(|st| match st.decision() {
        ReqDecision::Await(w) => w,
        other => panic!("not a wait: {other:?}"),
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok() -> ReqReceipt {
        ReqReceipt::succeeded()
    }

    fn verdict(v: Verdict) -> ReqReceipt {
        ReqReceipt {
            verdict: Some(v),
            ..ok()
        }
    }

    fn questions(texts: &[&str]) -> ReqReceipt {
        ReqReceipt {
            questions: texts
                .iter()
                .map(|t| ReqQuestion {
                    id: String::new(),
                    text: (*t).into(),
                    options: vec!["A".into(), "B".into()],
                })
                .collect(),
            ..ok()
        }
    }

    fn doc() -> ReqReceipt {
        ReqReceipt {
            document: Some(DocRef {
                sha256: "a".repeat(64),
                byte_len: 10,
            }),
            ..ok()
        }
    }

    #[test]
    fn a_clear_request_skips_the_questions() {
        let s = State::initial(3, 0).advance(&verdict(Verdict::Proceed), 0);
        assert_eq!(s.stage, WRITE);
        assert!(!s.assumed);
        let s = s.advance(&doc(), 0);
        assert_eq!(s.stage, APPROVE);
        let s = s.apply_human(Some(CHOICE_APPROVE));
        assert!(matches!(
            s.decision(),
            ReqDecision::Complete { assumed: false, .. }
        ));
    }

    #[test]
    fn a_follow_up_round_runs_only_on_new_questions_and_the_cap_holds() {
        let s = State::initial(2, 0).advance(&verdict(Verdict::Clarify), 0);
        assert_eq!(s.stage, ASK);
        let s = s.advance(&questions(&["Which users?", "Which format?"]), 0);
        assert_eq!(s.rounds, 1);
        let ReqDecision::Await(w) = s.decision() else {
            panic!("waits")
        };
        assert_eq!(w.questions[0].id, "r1q1");
        assert_eq!(w.expires_at_ms, Some(86_400_000));
        // Answers that open nothing new: no second round.
        let quiet = s
            .apply_human(Some(CHOICE_ANSWER))
            .advance(&ok(), 0)
            .advance(&verdict(Verdict::Clarify), 0);
        assert_eq!(quiet.stage, WRITE);
        assert_eq!(quiet.assumption_reason.as_deref(), Some("no_new_questions"));
        // Answers that open a new question: a second round, without repeating a question.
        let round2 = s
            .apply_human(Some(CHOICE_ANSWER))
            .advance(
                &ReqReceipt {
                    new_questions: Some(true),
                    ..ok()
                },
                0,
            )
            .advance(&verdict(Verdict::Clarify), 0)
            .advance(&questions(&["which users", "Which locale?"]), 0);
        let ReqDecision::Await(w) = round2.decision() else {
            panic!("waits")
        };
        assert_eq!(w.questions.len(), 1, "a repeated question is dropped");
        assert_eq!(w.questions[0].text, "Which locale?");
        // Round cap (2): the next clarify writes on stated assumptions.
        let capped = round2
            .apply_human(Some(CHOICE_ANSWER))
            .advance(
                &ReqReceipt {
                    new_questions: Some(true),
                    ..ok()
                },
                0,
            )
            .advance(&verdict(Verdict::Clarify), 0);
        assert_eq!(capped.stage, WRITE);
        assert!(capped.assumed);
        assert_eq!(capped.assumption_reason.as_deref(), Some("round_cap"));
    }

    #[test]
    fn choices_escalation_retries_and_cancel() {
        let asked = State::initial(3, 0)
            .advance(&verdict(Verdict::Clarify), 0)
            .advance(&questions(&["Q?"]), 0);
        assert_eq!(asked.apply_human(Some(CHOICE_PROCEED)).stage, WRITE);
        assert!(matches!(
            asked.apply_human(Some(CHOICE_ESCALATE)).decision(),
            ReqDecision::Escalate { .. }
        ));
        // Expiry never terminates an open wait; it stays waiting until answered or cancelled.
        assert!(matches!(
            asked.apply_human(None).decision(),
            ReqDecision::Await(_)
        ));
        let failed = ReqReceipt {
            status: ReceiptStatus::Failed,
            ..ok()
        };
        let mut s = State::initial(3, 0);
        for _ in 0..=MAX_RETRIES {
            s = s.advance(&failed, 0);
            assert_eq!(s.stage, ASSESS);
        }
        // Verdict::Escalate keeps the run active (asking concrete questions or writing a draft)
        // instead of terminating and cancelling parent work.
        let esc = State::initial(2, 0).advance(&verdict(Verdict::Escalate), 0);
        assert_eq!(esc.stage, ASK);
        assert!(!esc.is_terminal());
        assert!(matches!(
            asked.cancel().decision(),
            ReqDecision::Halt { ref code, .. } if code == "cancelled"
        ));
        // A change at approve goes back through incorporate.
        let approve = State::initial(3, 0)
            .advance(&verdict(Verdict::Proceed), 0)
            .advance(&doc(), 0);
        let change = approve.apply_human(Some(CHOICE_CHANGE));
        assert_eq!(change.stage, INCORPORATE);
        assert!(change.is_change);
    }

    #[test]
    fn question_keys_ignore_case_and_punctuation() {
        assert_eq!(question_key("Which users, exactly?"), "which users exactly");
        assert_eq!(
            question_key("  which USERS exactly "),
            "which users exactly"
        );
        assert_eq!(question_key("أي المستخدمين؟"), "أي المستخدمين");
    }

    #[test]
    fn default_max_rounds_caps_questions_to_one_round() {
        assert_eq!(DEFAULT_MAX_ROUNDS, 1);
        let s = State::initial(0, 0)
            .advance(&verdict(Verdict::Clarify), 0)
            .advance(&questions(&["Which format?"]), 0);
        assert_eq!(s.rounds, 1);
        assert_eq!(s.max_rounds, 1);
        // Even if incorporate reports new questions, round 1 hits DEFAULT_MAX_ROUNDS and writes.
        let after = s
            .apply_human(Some(CHOICE_ANSWER))
            .advance(
                &ReqReceipt {
                    new_questions: Some(true),
                    ..ok()
                },
                0,
            )
            .advance(&verdict(Verdict::Clarify), 0);
        assert_eq!(after.stage, WRITE);
        assert!(after.assumed);
        assert_eq!(after.assumption_reason.as_deref(), Some("round_cap"));
    }

    #[test]
    fn proceed_records_user_skipped_only_for_person() {
        let asked = State::initial(3, 0)
            .advance(&verdict(Verdict::Clarify), 0)
            .advance(&questions(&["Which format?"]), 0);
        let by_person = asked.apply_human_by(Some(CHOICE_PROCEED), Some("person"));
        assert_eq!(by_person.stage, WRITE);
        assert!(by_person.assumed);
        assert_eq!(
            by_person.assumption_reason.as_deref(),
            Some(REASON_USER_SKIPPED)
        );

        for non_person in [Some("orchestrator"), Some("automation"), None] {
            let other = asked.apply_human_by(Some(CHOICE_PROCEED), non_person);
            assert_eq!(other.stage, WRITE);
            assert!(other.assumed);
            assert_eq!(
                other.assumption_reason.as_deref(),
                Some(REASON_SKIPPED_NOT_BY_PERSON),
                "answered_by={non_person:?}"
            );
        }
    }
}
