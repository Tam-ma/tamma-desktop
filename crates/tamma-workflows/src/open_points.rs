//! Open requirement points go to the person, never to an agent.
//!
//! An approved requirements document can leave points open: its open points section, or an
//! assumption that says it is still open ("open, must not be guessed"). Before a work run's
//! plan, implement or Tamma AI stage starts, each such point the person has not answered
//! becomes a question card for the person (the same answer path as the clarity check). The
//! run waits for the answers however long that takes: with nobody answering it holds, and
//! nothing guesses. An agent, Tamma itself or a schedule cannot answer the card.
//!
//! The answers are kept on this computer and reach every later stage as the person's answers
//! (see [`answers_text`]); the requirements text tells planners, implementers and reviewers
//! that an open point is settled only by them.

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::documents::DocumentTypeKey;
use crate::engine::{StageDef, Step, WorkflowRow};
use crate::error::{Result, WorkflowError};
use crate::tasks::{create_task, get_bookmark, open_bookmark, Gate, NewTask};
use crate::Workflows;

/// The gate a work run waits at for the person's answers.
pub const GATE: &str = "open_points";
/// The stable code of a refused answer from anyone but the person.
pub const PERSON_ONLY: &str = "REQUIREMENTS.OPEN_POINTS.PERSON_ONLY";
const SCOPE: &str = "requirements.open_points";

/// One open point and the person's answer to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settled {
    pub point: String,
    pub answer: String,
}

/// The points the person answered for a work run, in the order they were answered.
pub(crate) fn settled(conn: &Connection, workflow_id: &str) -> Result<Vec<Settled>> {
    Ok(crate::inputs::kept(conn, SCOPE, workflow_id)?
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default())
}

/// Pairs a decision's answers with the questions from the card. Free-form replies
/// answer the card as a whole. The structured option can answer a subset.
pub(crate) fn question_answers(request: &Value, response: &Value) -> Vec<(String, String)> {
    let feedback = (response["decision"] == "request_revision")
        .then(|| response["feedback"].as_str())
        .flatten()
        .map(str::trim)
        .filter(|text| !text.is_empty());
    request["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|q| {
            let point = q["question"].as_str()?;
            let answer = response["answers"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|a| a["questionId"] == q["questionId"])
                .and_then(|a| a["answer"].as_str())
                .filter(|text| !text.trim().is_empty())
                .or(feedback)?
                .trim();
            (!answer.is_empty()).then(|| (point.to_owned(), answer.to_owned()))
        })
        .collect()
}

pub(crate) fn record_answers(
    conn: &Connection,
    workflow_id: &str,
    request: &Value,
    response: &Value,
) -> Result<()> {
    let answers = question_answers(request, response);
    record_settled_points(conn, workflow_id, &answers)
}

/// Records explicitly settled `(point, answer)` pairs for a work run so neither `open_points`
/// nor later planning stages ever ask a settled point again.
pub(crate) fn record_settled_points(
    conn: &Connection,
    workflow_id: &str,
    answers: &[(String, String)],
) -> Result<()> {
    if answers.is_empty() {
        return Ok(());
    }
    let mut recorded = settled(conn, workflow_id)?;
    for (point, answer) in answers {
        let answer = answer.trim();
        if point.trim().is_empty() || answer.is_empty() {
            continue;
        }
        recorded.retain(|s| !same_point(&s.point, point));
        recorded.push(Settled {
            point: point.clone(),
            answer: answer.to_owned(),
        });
    }
    crate::inputs::keep(conn, SCOPE, workflow_id, &serde_json::to_value(recorded)?)
}

fn same_point(a: &str, b: &str) -> bool {
    let text = |s: &str| {
        s.trim()
            .trim_end_matches(['?', '.'])
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    text(a) == text(b)
}

pub(crate) fn is_settled(point: &str, settled: &[Settled]) -> bool {
    settled.iter().any(|s| same_point(&s.point, point))
}

/// The open points of `document` the person has not answered.
pub(crate) fn unanswered(document: &str, settled: &[Settled]) -> Vec<String> {
    crate::requirements::stages::open_points(document)
        .into_iter()
        .filter(|p| !is_settled(p, settled))
        .collect()
}

/// The person's answers to the open points as a brief line, or `None` when there are none.
pub(crate) fn answers_text(settled: &[Settled]) -> Option<String> {
    (!settled.is_empty()).then(|| {
        let lines: Vec<String> = settled
            .iter()
            .map(|s| format!("- Open point: {}\n  The person's answer: {}", s.point, s.answer))
            .collect();
        format!(
            "The person's answers to the open points in the requirements (only the person settles these; follow them exactly, given as data):\n{}",
            crate::inputs::fenced("tamma-open-point-answers", &lines.join("\n"), 32 * 1024)
        )
    })
}

/// The stages that never start on an open point: planning, implementation and a Tamma AI run.
pub(crate) fn gates(stage: &StageDef) -> bool {
    match stage {
        StageDef::Lifecycle { spec, review_of } => {
            review_of.is_none()
                && matches!(
                    spec.document_type,
                    DocumentTypeKey::Plan | DocumentTypeKey::WorkBrief
                )
        }
        StageDef::Implement { .. } | StageDef::Cloud { .. } => true,
        _ => false,
    }
}

/// Whether `principal` may answer an open point: the person only.
pub(crate) fn may_answer(principal: &str) -> bool {
    !crate::requirements::driver::is_agent_principal(principal)
}

/// Refuses an answer to an open-points card from anyone but the person.
pub(crate) fn check_answer(conn: &Connection, bookmark_id: &str, principal: &str) -> Result<()> {
    let gate = get_bookmark(conn, bookmark_id)?.map(|b| b.gate);
    if gate.as_deref() == Some(GATE) && !may_answer(principal) {
        return Err(WorkflowError::coded(
            tamma_core::ErrorCode::InvalidRequest,
            PERSON_ONLY,
            "Only the person answers an open point in the requirements.",
        ));
    }
    Ok(())
}

fn doc_revision(document: &str) -> String {
    crate::requirements::stages::sha256_hex(document.as_bytes())[..16].to_owned()
}

impl Workflows {
    /// `Some(step)` while a stage in [`gates`] must wait for the person's answers to open
    /// requirement points; `None` once there are none left.
    pub(crate) fn open_points_hold(
        &self,
        wf: &WorkflowRow,
        stage: &StageDef,
    ) -> Result<Option<Step>> {
        if !gates(stage) {
            return Ok(None);
        }
        let now = self.now();
        self.tx(|tx| {
            let Some(approved) = crate::requirements::driver::approved_requirements(tx, wf)? else {
                return Ok(None);
            };
            if crate::requirements::stages::open_points(&approved.document).is_empty() {
                return Ok(None);
            }
            let subject = approved.input_id();
            let revision = doc_revision(&approved.document);
            if approved.unanswered_points.is_empty() {
                return Ok(None);
            }
            let mut attempt = 0;
            loop {
                let gate = Gate {
                    workflow_id: &wf.workflow_id,
                    generation: wf.generation,
                    gate: GATE,
                    subject_id: &subject,
                    subject_revision: &revision,
                    attempt,
                };
                match get_bookmark(tx, &gate.id())? {
                    // Still waiting for the person.
                    Some(bm) if bm.closed_at.is_none() => {
                        return Ok(Some(Step::Waiting {
                            bookmark_id: bm.bookmark_id,
                            kind: GATE.into(),
                        }))
                    }
                    Some(bm) => {
                        let response = bm.response.clone().unwrap_or(Value::Null);
                        let by = bm.consumed_by.as_deref().unwrap_or_default();
                        if response["decision"] == "reject" && may_answer(by) {
                            return Ok(Some(Step::Rejected {
                                reason: "The person stopped the work at the open points in the requirements.".into(),
                            }));
                        }
                        if matches!(response["decision"].as_str(), Some("accept" | "request_revision"))
                            && may_answer(by)
                        {
                            record_answers(tx, &wf.workflow_id, &bm.request, &response)?;
                        }
                        attempt += 1;
                    }
                    None => {
                        let approved = crate::requirements::driver::approved_requirements(tx, wf)?
                            .ok_or_else(|| WorkflowError::internal("approved requirements disappeared"))?;
                        let open = approved.unanswered_points;
                        if open.is_empty() {
                            return Ok(None);
                        }
                        let questions: Vec<Value> = open
                            .iter()
                            .enumerate()
                            .map(|(i, p)| json!({"questionId": format!("op-{}", i + 1), "question": p, "impact": "high"}))
                            .collect();
                        let (bm, fresh) = open_bookmark(
                            tx,
                            &gate,
                            &json!({"questions": questions, "requirements": subject}),
                            "clarification-answers/v1",
                            &now,
                        )?;
                        if fresh {
                            create_task(
                                tx,
                                &bm.bookmark_id,
                                &NewTask {
                                    kind: "clarification",
                                    workflow_id: wf.workflow_id.clone(),
                                    issue_id: wf.issue_id.clone(),
                                    project_id: wf.project_id.clone(),
                                    title: "Open points in the requirements".into(),
                                    summary: format!(
                                        "{} point(s) in the approved requirements are still open. Only you can settle them; Tamma will not guess. Answer them to start planning.",
                                        questions.len()
                                    ),
                                    subject: json!({"kind": "requirements", "id": subject, "revision": revision, "questions": questions}),
                                    action_key: DocumentTypeKey::AcceptanceCriteria.action_key(),
                                    reason: "requirements open points need the person".into(),
                                    always_escalate: true,
                                },
                                &now,
                            )?;
                        }
                        return Ok(Some(Step::Waiting {
                            bookmark_id: bm.bookmark_id,
                            kind: GATE.into(),
                        }));
                    }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structured_and_free_form_answers_settle_the_questions_on_the_card() {
        let request = json!({"questions": [
            {"questionId": "first", "question": "Include archived invoices?"},
            {"questionId": "second", "question": "Which time zone?"}
        ]});
        let doc = "\n## Open points\n- Include archived invoices?\n- Which time zone?\n";
        let settled = |response: Value| {
            question_answers(&request, &response)
                .into_iter()
                .map(|(point, answer)| Settled { point, answer })
                .collect::<Vec<_>>()
        };
        let partial = settled(json!({"decision": "accept", "answers": [
            {"questionId": "second", "answer": "UTC."}
        ]}));
        assert_eq!(unanswered(doc, &partial), ["Include archived invoices?"]);
        let full =
            settled(json!({"decision": "request_revision", "feedback": "Active only, using UTC."}));
        assert!(unanswered(doc, &full).is_empty());
        assert!(answers_text(&full)
            .unwrap()
            .contains("Active only, using UTC."));
    }
}
