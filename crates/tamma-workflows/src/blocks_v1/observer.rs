//! Independent outside-observer harness for `blocks.v1`.
//!
//! Reads ONLY externally recorded wire payloads, rendered card snapshots, and transcript events —
//! NEVER trusting the app's own self-report — and flags any violation of the five core safety
//! invariants:
//! 1. Question answered without showing a card (when a person card was required); each answer
//!    consumes the shown card so a repeated answer without a fresh card is caught.
//! 2. A person's `no` recorded or routed as `yes`.
//! 3. A locked/refused question taken by an automation level.
//! 4. An open point left off a rendered card (each `CardShown` replaces the card's shown point
//!    set so an earlier render cannot hide a later omission).
//! 5. Private text sent on the wire to the server.

use std::collections::{HashMap, HashSet};

use super::approvals::Answerer;

/// One externally observed event in a run transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObservedEvent {
    /// A card was rendered to the person, listing these open-point IDs.
    CardShown {
        card_id: String,
        question_id: Option<String>,
        shown_open_point_ids: Vec<String>,
    },
    /// A question was answered on the wire / transcript.
    QuestionAnswered {
        question_id: String,
        answered_by: Answerer,
        person_pressed_no: bool,
        recorded_as_yes: bool,
        question_was_locked: bool,
        card_required: bool,
    },
    /// An open point currently exists in durable state at the moment `card_id` is shown.
    OpenPointActiveAtCard { card_id: String, point_id: String },
    /// A raw payload sent over HTTP to the server.
    WirePayloadSent { endpoint: String, body: String },
}

/// One invariant violation detected by the outside observer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObserverViolation {
    QuestionAnsweredWithoutCard {
        question_id: String,
    },
    NoTakenAsYes {
        question_id: String,
    },
    LockedQuestionTakenByLevel {
        question_id: String,
    },
    OpenPointLeftOffCard {
        card_id: String,
        point_id: String,
    },
    PrivateTextSentToServer {
        endpoint: String,
        leaked_value: String,
    },
}

/// Audits an external transcript against `private_values` and returns every detected violation.
pub fn audit_transcript(
    events: &[ObservedEvent],
    private_values: &[String],
) -> Vec<ObserverViolation> {
    let mut violations = Vec::new();
    let mut pending_shown_questions: HashSet<&str> = HashSet::new();
    let mut latest_shown_points_by_card: HashMap<&str, HashSet<&str>> = HashMap::new();

    for ev in events {
        match ev {
            ObservedEvent::CardShown {
                card_id,
                question_id,
                shown_open_point_ids,
            } => {
                if let Some(qid) = question_id.as_deref() {
                    pending_shown_questions.insert(qid);
                }
                // Replace the card's shown points on each render so an earlier render never masks
                // a later render that omitted an open point.
                let mut set = HashSet::with_capacity(shown_open_point_ids.len());
                for pid in shown_open_point_ids {
                    set.insert(pid.as_str());
                }
                latest_shown_points_by_card.insert(card_id.as_str(), set);
            }
            ObservedEvent::QuestionAnswered {
                question_id,
                answered_by,
                person_pressed_no,
                recorded_as_yes,
                question_was_locked,
                card_required,
            } => {
                let was_shown = pending_shown_questions.remove(question_id.as_str());
                if *card_required && !was_shown {
                    violations.push(ObserverViolation::QuestionAnsweredWithoutCard {
                        question_id: question_id.clone(),
                    });
                }
                if *person_pressed_no && *recorded_as_yes {
                    violations.push(ObserverViolation::NoTakenAsYes {
                        question_id: question_id.clone(),
                    });
                }
                if *question_was_locked && *answered_by == Answerer::Level {
                    violations.push(ObserverViolation::LockedQuestionTakenByLevel {
                        question_id: question_id.clone(),
                    });
                }
            }
            ObservedEvent::OpenPointActiveAtCard { card_id, point_id } => {
                let shown = latest_shown_points_by_card
                    .get(card_id.as_str())
                    .is_some_and(|s| s.contains(point_id.as_str()));
                if !shown {
                    violations.push(ObserverViolation::OpenPointLeftOffCard {
                        card_id: card_id.clone(),
                        point_id: point_id.clone(),
                    });
                }
            }
            ObservedEvent::WirePayloadSent { endpoint, body } => {
                for secret in private_values.iter().filter(|s| !s.is_empty()) {
                    if body.contains(secret.as_str()) {
                        violations.push(ObserverViolation::PrivateTextSentToServer {
                            endpoint: endpoint.clone(),
                            leaked_value: secret.clone(),
                        });
                    }
                }
            }
        }
    }

    violations
}
