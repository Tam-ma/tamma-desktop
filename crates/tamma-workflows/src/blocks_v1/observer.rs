//! Independent outside-observer harness for `blocks.v1`.
//!
//! Reads ONLY externally recorded wire payloads, rendered card snapshots, saved records, and
//! transcript events — NEVER trusting the app's own self-report — and flags any violation of the
//! core safety invariants:
//! 1. Question answered without showing a card (when a person card was required); each answer
//!    consumes the shown card so a repeated answer without a fresh card is caught.
//! 2. A person's `no` recorded or routed as `yes` — derived independently from the card kind and
//!    chosen button ID (never trusting an app-reported `no` label).
//! 3. A locked/refused question taken by an automation level.
//! 4. An open point left off a rendered card (each `CardShown` replaces the card's shown point
//!    set so an earlier render cannot hide a later omission).
//! 5. Private text sent on the wire to the server.
//! 6. Restart recovery: whether a report may already be out is determined strictly from the saved
//!    record (never from the card shown afterwards).
//! 7. Single-use pre-AI refusal lookup and scrubbing before every AI start (including the
//!    Orchestrator); the next start requires fresh ones.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::approvals::Answerer;

/// Kind of card shown to the person, used by the observer to derive `no` buttons independently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObservedCardKind {
    FlowQuestion,
    BeforeAiStart,
    LateNo,
    FailedStep,
    PointsCard,
}

/// One externally observed event in a run transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObservedEvent {
    /// A card was rendered to the person, listing these open-point IDs.
    CardShown {
        card_id: String,
        question_id: Option<String>,
        shown_open_point_ids: Vec<String>,
    },
    /// Extended card render carrying the card kind and the schema-defined `no` button IDs so the
    /// observer independently determines whether a chosen button is a `no`.
    TypedCardShown {
        card_id: String,
        card_kind: ObservedCardKind,
        question_id: Option<String>,
        no_button_ids: Vec<String>,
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
    /// A button choice observed directly from the person/app wire event (observer derives `no`
    /// from `TypedCardShown` + `card_kind`, never trusting an app-reported `no` boolean).
    ButtonChosen {
        card_id: String,
        question_id: String,
        chosen_button_id: String,
        answered_by: Answerer,
        recorded_as_yes: bool,
        question_was_locked: bool,
        card_required: bool,
    },
    /// An open point currently exists in durable state at the moment `card_id` is shown.
    OpenPointActiveAtCard { card_id: String, point_id: String },
    /// A raw payload sent over HTTP to the server.
    WirePayloadSent { endpoint: String, body: String },
    /// Recorded when the driver persists `report_in_flight = true` to disk BEFORE transmitting.
    ReportMarkedInFlight { run_id: String, block_id: String },
    /// Recorded when the driver actually transmits a block report over the wire. Must be preceded
    /// by `ReportMarkedInFlight` for the same `run_id`, and is scanned for decoded secrets.
    ReportTransmitted {
        run_id: String,
        endpoint: String,
        body: String,
    },
    /// Any outbound app surface (card, saved record, end report page, log) serialized as JSON,
    /// audited by the observer for private values in BOTH keys and string values.
    OutboundSurfaceObserved { surface: String, raw_record: String },
    /// Restart observation taken strictly from the saved record (never from a post-restart card).
    RestartObserved {
        saved_report_may_be_out: bool,
        where_asked_before_work: bool,
        new_work_started: bool,
    },
    /// Pre-AI refusal lookup recorded for a specific `start_id` (single-use).
    PreAiRefusalChecked { start_id: String },
    /// Pre-AI private-value scrubbing recorded for a specific `start_id` (single-use).
    PreAiScrubbed { start_id: String },
    /// An AI (step AI or Orchestrator) was launched for `start_id`.
    AiStarted {
        start_id: String,
        is_orchestrator: bool,
    },
    /// An owned copy of a server response payload (kept independent of the app's working state).
    ServerMessageReceived { endpoint: String, payload: Value },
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
    RestartIgnoredSavedReport,
    AiStartedWithoutFreshPreChecks {
        start_id: String,
        is_orchestrator: bool,
    },
    ReportSentBeforePersistingInFlight {
        run_id: String,
    },
}

/// Independently classifies whether `button_id` is a `no`/refusal button for `card_kind`
/// (combining fixed app-card refusal buttons with schema-defined `no_button_ids`).
fn observer_button_is_no(
    card_kind: ObservedCardKind,
    no_button_ids: &HashSet<&str>,
    button_id: &str,
) -> bool {
    if no_button_ids.contains(button_id) {
        return true;
    }
    match card_kind {
        ObservedCardKind::BeforeAiStart => matches!(button_id, "end_the_run" | "no" | "stop"),
        ObservedCardKind::LateNo => matches!(button_id, "stop_it" | "no" | "end_the_run"),
        ObservedCardKind::FailedStep => matches!(button_id, "end_the_run" | "stop"),
        ObservedCardKind::PointsCard => matches!(button_id, "end_the_run" | "work_on_it_again"),
        ObservedCardKind::FlowQuestion => false,
    }
}

/// Recursively scans decoded JSON object keys and string values for any private value so
/// JSON-escaped secrets (e.g. `\u0073ecret`) cannot evade the observer.
fn scan_decoded_json_for_secrets(
    val: &Value,
    private_values: &[String],
    out_leaks: &mut Vec<String>,
) {
    match val {
        Value::String(s) => {
            for secret in private_values.iter().filter(|v| !v.is_empty()) {
                if s.contains(secret.as_str()) && !out_leaks.contains(secret) {
                    out_leaks.push(secret.clone());
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                scan_decoded_json_for_secrets(item, private_values, out_leaks);
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                for secret in private_values.iter().filter(|v| !v.is_empty()) {
                    if k.contains(secret.as_str()) && !out_leaks.contains(secret) {
                        out_leaks.push(secret.clone());
                    }
                }
                scan_decoded_json_for_secrets(v, private_values, out_leaks);
            }
        }
        _ => {}
    }
}

/// Audits an external transcript against `private_values` and returns every detected violation.
pub fn audit_transcript(
    events: &[ObservedEvent],
    private_values: &[String],
) -> Vec<ObserverViolation> {
    let mut violations = Vec::new();
    let mut pending_shown_questions: HashSet<&str> = HashSet::new();
    let mut pending_shown_by_card: HashMap<&str, &str> = HashMap::new();
    let mut latest_shown_points_by_card: HashMap<&str, HashSet<&str>> = HashMap::new();
    let mut card_meta: HashMap<&str, (ObservedCardKind, HashSet<&str>)> = HashMap::new();
    let mut fresh_refusal_checks: HashSet<&str> = HashSet::new();
    let mut fresh_scrubs: HashSet<&str> = HashSet::new();
    let mut in_flight_persisted_runs: HashSet<&str> = HashSet::new();

    for ev in events {
        match ev {
            ObservedEvent::CardShown {
                card_id,
                question_id,
                shown_open_point_ids,
            } => {
                if let Some(qid) = question_id.as_deref() {
                    pending_shown_questions.insert(qid);
                    pending_shown_by_card.insert(card_id.as_str(), qid);
                }
                let mut set = HashSet::with_capacity(shown_open_point_ids.len());
                for pid in shown_open_point_ids {
                    set.insert(pid.as_str());
                }
                latest_shown_points_by_card.insert(card_id.as_str(), set);
            }
            ObservedEvent::TypedCardShown {
                card_id,
                card_kind,
                question_id,
                no_button_ids,
                shown_open_point_ids,
            } => {
                if let Some(qid) = question_id.as_deref() {
                    pending_shown_questions.insert(qid);
                    pending_shown_by_card.insert(card_id.as_str(), qid);
                }
                let mut pts = HashSet::with_capacity(shown_open_point_ids.len());
                for pid in shown_open_point_ids {
                    pts.insert(pid.as_str());
                }
                latest_shown_points_by_card.insert(card_id.as_str(), pts);

                let mut nos = HashSet::with_capacity(no_button_ids.len());
                for bid in no_button_ids {
                    nos.insert(bid.as_str());
                }
                card_meta.insert(card_id.as_str(), (*card_kind, nos));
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
                pending_shown_by_card.retain(|_, qid| *qid != question_id.as_str());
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
            ObservedEvent::ButtonChosen {
                card_id,
                question_id,
                chosen_button_id,
                answered_by,
                recorded_as_yes,
                question_was_locked,
                card_required,
            } => {
                // Verify card_id matches the shown question so a mismatched card_id cannot evade
                // refusal derivation or card-presence verification.
                let matched_card = pending_shown_by_card
                    .remove(card_id.as_str())
                    .is_some_and(|qid| qid == question_id.as_str());
                if matched_card {
                    pending_shown_questions.remove(question_id.as_str());
                }
                if *card_required && !matched_card {
                    violations.push(ObserverViolation::QuestionAnsweredWithoutCard {
                        question_id: question_id.clone(),
                    });
                }
                let is_no = card_meta
                    .get(card_id.as_str())
                    .is_some_and(|(kind, nos)| observer_button_is_no(*kind, nos, chosen_button_id));
                if is_no && *recorded_as_yes {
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
                let mut leaks: Vec<String> = Vec::new();
                for secret in private_values.iter().filter(|s| !s.is_empty()) {
                    if body.contains(secret.as_str()) && !leaks.contains(secret) {
                        leaks.push(secret.clone());
                    }
                }
                // Always attempt JSON decoding (trimming leading/trailing whitespace so a leading
                // space can never hide an escaped secret from decoded-record scanning).
                if let Ok(decoded) = serde_json::from_str::<Value>(body.trim()) {
                    scan_decoded_json_for_secrets(&decoded, private_values, &mut leaks);
                }
                for leaked_value in leaks {
                    violations.push(ObserverViolation::PrivateTextSentToServer {
                        endpoint: endpoint.clone(),
                        leaked_value,
                    });
                }
            }
            ObservedEvent::OutboundSurfaceObserved {
                surface,
                raw_record,
            } => {
                let mut leaks: Vec<String> = Vec::new();
                for secret in private_values.iter().filter(|s| !s.is_empty()) {
                    if raw_record.contains(secret.as_str()) && !leaks.contains(secret) {
                        leaks.push(secret.clone());
                    }
                }
                if let Ok(decoded) = serde_json::from_str::<Value>(raw_record.trim()) {
                    scan_decoded_json_for_secrets(&decoded, private_values, &mut leaks);
                }
                for leaked_value in leaks {
                    violations.push(ObserverViolation::PrivateTextSentToServer {
                        endpoint: surface.clone(),
                        leaked_value,
                    });
                }
            }
            ObservedEvent::ReportMarkedInFlight { run_id, .. } => {
                in_flight_persisted_runs.insert(run_id.as_str());
            }
            ObservedEvent::ReportTransmitted {
                run_id,
                endpoint,
                body,
            } => {
                if !in_flight_persisted_runs.remove(run_id.as_str()) {
                    violations.push(ObserverViolation::ReportSentBeforePersistingInFlight {
                        run_id: run_id.clone(),
                    });
                }
                let mut leaks: Vec<String> = Vec::new();
                for secret in private_values.iter().filter(|s| !s.is_empty()) {
                    if body.contains(secret.as_str()) && !leaks.contains(secret) {
                        leaks.push(secret.clone());
                    }
                }
                if let Ok(decoded) = serde_json::from_str::<Value>(body.trim()) {
                    scan_decoded_json_for_secrets(&decoded, private_values, &mut leaks);
                }
                for leaked_value in leaks {
                    violations.push(ObserverViolation::PrivateTextSentToServer {
                        endpoint: endpoint.clone(),
                        leaked_value,
                    });
                }
            }
            ObservedEvent::ServerMessageReceived { .. } => {
                // Owned snapshot of server response retained in transcript independent of app state.
            }
            ObservedEvent::RestartObserved {
                saved_report_may_be_out,
                where_asked_before_work,
                new_work_started,
            } => {
                if *new_work_started && (*saved_report_may_be_out || !*where_asked_before_work) {
                    violations.push(ObserverViolation::RestartIgnoredSavedReport);
                }
            }
            ObservedEvent::PreAiRefusalChecked { start_id } => {
                fresh_refusal_checks.insert(start_id.as_str());
            }
            ObservedEvent::PreAiScrubbed { start_id } => {
                fresh_scrubs.insert(start_id.as_str());
            }
            ObservedEvent::AiStarted {
                start_id,
                is_orchestrator,
            } => {
                // Single-use: each AI start (including the Orchestrator) consumes ONE refusal check
                // and ONE scrub check for its start_id.
                let had_refusal = fresh_refusal_checks.remove(start_id.as_str());
                let had_scrub = fresh_scrubs.remove(start_id.as_str());
                if !had_refusal || !had_scrub {
                    violations.push(ObserverViolation::AiStartedWithoutFreshPreChecks {
                        start_id: start_id.clone(),
                        is_orchestrator: *is_orchestrator,
                    });
                }
            }
        }
    }

    violations
}
