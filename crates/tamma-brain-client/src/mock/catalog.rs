//! Engine 8 catalog flows in the mock: `output` (the receipt's closed `report`), `hash`
//! (`lock` / `match`) and a gate that `binds` a hash, with its own `choices`.
//!
//! The rules are the cell's (Tam-ma/tamma `CatalogFlowPolicy.Outputs.cs` and
//! `CatalogFlowPolicy.Hashes.cs`), kept apart from the client's code so a test checks the
//! client against them:
//! - a report holds exactly the declared fields, each of its declared type (`enum` value,
//!   `count` 0..=1,000,000, `bool`, `sha256`); otherwise `output_invalid`;
//! - with `result_from`, the result is that enum, and a receipt `result` must agree;
//! - a `lock` stage reports its hash in `hashes` and the run keeps it (`hash_missing` without);
//! - a `match` stage gets the kept hash as `hash.sha256`; it may start only when the latest
//!   answer at a gate that binds the hash, given for the hash kept now, went forward; a
//!   reported hash that differs from the kept one fires `hash_changed` at once, whatever the
//!   receipt's status;
//! - a report or hashes on a step that declares neither is refused with `400`.
//!
//! Not modelled: retries (a failed attempt ends the run with its reason), routes other than
//! "next" for a gate's forward choices, `rules` and `local`.

use std::collections::HashMap;

use serde_json::{json, Value};

use super::{err, mint, RunState, State};
use crate::protocol::{
    AwaitHumanDirective, Decision, ErrorCode, EscalationDirective, HumanWaitKind, NextStepRequest,
    ReceiptStatus, RespondRequest, RunSummary, StepDirective, WaitBinds, WaitOption,
    PROTOCOL_VERSION,
};

/// One stage of an engine 8 catalog flow (see [`super::MockBrain::set_catalog_flow`]).
#[derive(Debug, Clone)]
pub enum CatalogStage {
    /// A step, with `output` and `hash` as the cell declares them (`{"lock": N}` or
    /// `{"match": N}`; the mock adds the kept `sha256` to a match).
    Step(Box<StepDirective>),
    /// A gate. `binds` names the hash its answer is for; `choices` are `(id, label)`; the
    /// choices in `forward` go on to the next stage, any other ends the run as `declined`.
    Gate {
        stage_id: String,
        binds: Option<String>,
        choices: Vec<(String, String)>,
        forward: Vec<String>,
    },
}

/// A catalog run's place and what it keeps: only ids and hashes, as the cell.
#[derive(Debug, Default)]
pub(super) struct CatalogRun {
    stages: Vec<CatalogStage>,
    at: usize,
    step_seq: u32,
    kept: HashMap<String, String>,
    /// `(hash name, hash the answer was for, went forward)`, oldest first.
    answers: Vec<(String, String, bool)>,
}

impl CatalogRun {
    pub(super) fn new(stages: Vec<CatalogStage>) -> Self {
        CatalogRun {
            stages,
            ..Default::default()
        }
    }
}

fn hash_rule(d: &StepDirective) -> Option<(&str, &str)> {
    let h = d.hash.as_ref()?.as_object()?;
    if let Some(n) = h.get("lock").and_then(Value::as_str) {
        return Some(("lock", n));
    }
    h.get("match").and_then(Value::as_str).map(|n| ("match", n))
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `CatalogReportField.Fits`.
fn fits(field: &Value, value: &Value) -> bool {
    if let Some(values) = field.get("enum").and_then(Value::as_array) {
        return value
            .as_str()
            .is_some_and(|v| values.iter().any(|e| e == v));
    }
    if field.get("count") == Some(&json!(true)) {
        return value.as_u64().is_some_and(|n| n <= 1_000_000);
    }
    if field.get("bool") == Some(&json!(true)) {
        return value.is_boolean();
    }
    value.as_str().is_some_and(is_sha256)
}

/// `JudgeOutput` without rules: whether the report fits the declared output.
fn report_fits(output: &Value, receipt: &Value) -> bool {
    let declared = output
        .get("report")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let report = receipt
        .get("report")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if report.len() != declared.len()
        || !declared
            .iter()
            .all(|(k, f)| report.get(k).is_some_and(|v| fits(f, v)))
    {
        return false;
    }
    match output.get("result_from").and_then(Value::as_str) {
        Some(from) => receipt
            .get("result")
            .and_then(Value::as_str)
            .is_none_or(|r| report.get(from).and_then(Value::as_str) == Some(r)),
        None => true,
    }
}

fn answer(token: String, d: &Decision) -> (u16, Value) {
    (
        200,
        json!({"protocol_version": PROTOCOL_VERSION, "run_token": token, "decision": d}),
    )
}

fn end(st: &mut State, run_id: &str, d: Decision) -> (u16, Value) {
    let token = mint(st, run_id);
    if let Some(r) = st.runs.get_mut(run_id) {
        let outcome = if matches!(d, Decision::Complete(_)) {
            "succeeded"
        } else {
            "escalated"
        };
        r.event(json!({"kind": "run.finished", "outcome": outcome}));
        r.ended = serde_json::to_value(&d).ok();
    }
    answer(token, &d)
}

fn escalate(st: &mut State, run_id: &str, stage_id: &str, reason: &str) -> (u16, Value) {
    let d = Decision::Escalate(EscalationDirective {
        stage_id: stage_id.to_owned(),
        reason_code: reason.to_owned(),
        message: format!("Stage '{stage_id}' ended the run: {reason}."),
    });
    end(st, run_id, d)
}

/// The decision for the stage the run is at now (the first one at start).
pub(super) fn issue(st: &mut State, run_id: &str) -> (u16, Value) {
    let Some(c) = st.runs.get_mut(run_id).and_then(|r| r.catalog.as_mut()) else {
        return err(500, ErrorCode::Internal, "catalog run");
    };
    c.step_seq += 1;
    let seq = c.step_seq;
    let Some(stage) = c.stages.get(c.at).cloned() else {
        let d = Decision::Complete(RunSummary {
            child_deferrals: Vec::new(),
            deferral: None,
            run_id: run_id.to_owned(),
            parent_run_id: None,
            steps_executed: seq.saturating_sub(1),
            receipt_chain_hash: "c".repeat(64),
            outcome: None,
            reason_code: None,
            document: None,
            assumed: None,
            next_workflow_id: None,
            stage_id: None,
            fix: None,
            regression_test: None,
            coding: None,
            next_flow: None,
        });
        return end(st, run_id, d);
    };
    match stage {
        CatalogStage::Step(mut d) => {
            d.step_seq = seq;
            if let Some(("match", name)) = hash_rule(&d) {
                let name = name.to_owned();
                let Some(kept) = c.kept.get(&name).cloned() else {
                    return escalate(st, run_id, &d.stage_id, "hash_missing");
                };
                let bound = c
                    .stages
                    .iter()
                    .any(|s| matches!(s, CatalogStage::Gate { binds: Some(b), .. } if *b == name));
                let approved = c
                    .answers
                    .iter()
                    .rev()
                    .find(|(n, _, _)| *n == name)
                    .is_some_and(|(_, sha, forward)| *sha == kept && *forward);
                if bound && !approved {
                    return escalate(st, run_id, &d.stage_id, "hash_changed");
                }
                d.hash = Some(json!({"match": name, "sha256": kept}));
            }
            let token = mint(st, run_id);
            answer(token, &Decision::Execute(*d))
        }
        CatalogStage::Gate {
            stage_id,
            binds,
            choices,
            ..
        } => {
            let binds = binds.and_then(|name| {
                c.kept.get(&name).map(|sha| WaitBinds::Structured {
                    name,
                    sha256: sha.clone(),
                })
            });
            let wait_id = format!("wait-{stage_id}-{seq}");
            let wait = AwaitHumanDirective {
                wait_id: wait_id.clone(),
                step_seq: seq,
                stage_id: stage_id.clone(),
                kind: HumanWaitKind::PlanDecision,
                reason_code: None,
                question: format!("Go ahead with stage '{stage_id}'?"),
                options: choices
                    .into_iter()
                    .map(|(id, label)| WaitOption {
                        id,
                        label,
                        orchestrator: false,
                        action_key: None,
                    })
                    .collect(),
                action_key: None,
                assumed: None,
                assumption_reason: None,
                expires_at_ms: 0,
                questions: Vec::new(),
                binds,
                question_fill: None,
                questions_from: None,
                reads_stages: Vec::new(),
                answer_stays_local: None,
            };
            if let Some(r) = st.runs.get_mut(run_id) {
                // No deadline: the wait is open until the person answers.
                r.waiting = Some((wait_id.clone(), u64::MAX));
                r.event(json!({"kind": "run.awaiting_human", "stage_id": stage_id,
                               "wait_id": wait_id}));
            }
            let token = mint(st, run_id);
            answer(token, &Decision::AwaitHuman(wait))
        }
    }
}

/// `next-step` with the receipt of the step the run is at.
pub(super) fn next(
    st: &mut State,
    run_id: &str,
    req: &NextStepRequest,
    body: &Value,
) -> (u16, Value) {
    let receipt = &body["receipt"];
    let Some(r) = st.runs.get_mut(run_id) else {
        return err(401, ErrorCode::InvalidRunToken, "invalid run token");
    };
    let RunState {
        catalog: Some(c), ..
    } = r
    else {
        return err(500, ErrorCode::Internal, "catalog run");
    };
    let Some(CatalogStage::Step(d)) = c.stages.get(c.at).cloned() else {
        return err(409, ErrorCode::StaleStep, "stale step");
    };
    if req.stage_id != d.stage_id || req.step_seq != c.step_seq {
        return err(409, ErrorCode::StaleStep, "stale step");
    }
    if receipt.get("report").is_some() && d.output.is_none() {
        return err(400, ErrorCode::BadRequest, "unexpected_report");
    }
    if receipt.get("hashes").is_some() && d.hash.is_none() {
        return err(400, ErrorCode::BadRequest, "unexpected_hashes");
    }
    let hashes = receipt
        .get("hashes")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let rule = hash_rule(&d).map(|(k, n)| (k.to_owned(), n.to_owned()));
    // `HashDiffers`: before the receipt's own status counts.
    if let Some((kind, name)) = &rule {
        if kind == "match" {
            if let Some(reported) = hashes.get(name).and_then(Value::as_str) {
                if c.kept.get(name).map(String::as_str) != Some(reported) {
                    return escalate(st, run_id, &d.stage_id, "hash_changed");
                }
            }
        }
    }
    if req.receipt.status == ReceiptStatus::Blocked
        && req.receipt.notes.as_deref() == Some("review_partial")
    {
        c.step_seq += 1;
        let seq = c.step_seq;
        let wait_id = format!("wait-blocked-{seq}");
        let wait = AwaitHumanDirective {
            wait_id: wait_id.clone(),
            step_seq: seq,
            stage_id: d.stage_id.clone(),
            kind: HumanWaitKind::Escalation,
            reason_code: Some("blocked".into()),
            question: format!("Stage '{}' is blocked.", d.stage_id),
            options: vec![
                WaitOption {
                    id: "retry".into(),
                    label: "Continue with my answer".into(),
                    orchestrator: true,
                    action_key: None,
                },
                WaitOption {
                    id: "abort".into(),
                    label: "Stop this work".into(),
                    orchestrator: false,
                    action_key: None,
                },
            ],
            action_key: None,
            assumed: None,
            assumption_reason: None,
            expires_at_ms: 0,
            questions: Vec::new(),
            binds: None,
            question_fill: None,
            questions_from: None,
            reads_stages: Vec::new(),
            answer_stays_local: None,
        };
        r.waiting = Some((wait_id.clone(), u64::MAX));
        r.event(json!({
            "kind": "run.awaiting_human",
            "stage_id": d.stage_id,
            "wait_id": wait_id,
        }));
        let token = mint(st, run_id);
        return answer(token, &Decision::AwaitHuman(wait));
    }
    if req.receipt.status != ReceiptStatus::Succeeded {
        return escalate(st, run_id, &d.stage_id, "stage_failed");
    }
    if let Some(output) = &d.output {
        if !report_fits(output, receipt) {
            return escalate(st, run_id, &d.stage_id, "output_invalid");
        }
    }
    if let Some((kind, name)) = rule {
        let Some(sha) = hashes.get(&name).and_then(Value::as_str).map(str::to_owned) else {
            return escalate(st, run_id, &d.stage_id, "hash_missing");
        };
        if hashes.len() > 1 {
            return escalate(st, run_id, &d.stage_id, "hash_not_declared");
        }
        if kind == "lock" {
            c.answers.retain(|(n, s, _)| *n != name || *s == sha);
            c.kept.insert(name, sha);
        }
    }
    c.at += 1;
    issue(st, run_id)
}

/// `respond` to the gate the run waits at.
pub(super) fn respond(st: &mut State, run_id: &str, req: &RespondRequest) -> (u16, Value) {
    let Some(r) = st.runs.get_mut(run_id) else {
        return err(401, ErrorCode::InvalidRunToken, "invalid run token");
    };
    let Some((wait_id, _)) = r.waiting.clone() else {
        return err(409, ErrorCode::Conflict, "run is not waiting");
    };
    if req.wait_id.as_deref() != Some(wait_id.as_str()) {
        return err(409, ErrorCode::StaleStep, "stale wait");
    }
    let choice = req.choice.clone().unwrap_or_default();
    let RunState {
        catalog: Some(c), ..
    } = r
    else {
        return err(500, ErrorCode::Internal, "catalog run");
    };
    let Some(CatalogStage::Gate {
        stage_id,
        binds,
        choices,
        forward,
    }) = c.stages.get(c.at).cloned()
    else {
        return err(409, ErrorCode::StaleStep, "stale wait");
    };
    if !choices.iter().any(|(id, _)| *id == choice) {
        return err(400, ErrorCode::BadRequest, "choice");
    }
    let goes_on = forward.contains(&choice);
    if let Some(name) = binds {
        if let Some(sha) = c.kept.get(&name).cloned() {
            c.answers.push((name, sha, goes_on));
        }
    }
    r.waiting = None;
    r.event(
        json!({"kind": "run.resumed", "wait_id": wait_id, "choice": choice,
                   "answered_by": req.answered_by}),
    );
    if !goes_on {
        return escalate(st, run_id, &stage_id, "declined");
    }
    if let Some(c) = st.runs.get_mut(run_id).and_then(|r| r.catalog.as_mut()) {
        c.at += 1;
    }
    issue(st, run_id)
}
