//! Select local batches by operation ID and project them onto a closed export schema.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::commands::{Ctx, Outcome};
use crate::exit::CliError;
use serde::Deserialize;
use serde_json::{json, Value};
use tamma_core::{EventFilter, EventType, Seq};

const EVENT: &str = "DECISION.EVALUATE.COMPLETED";
const MODEL: &str = "jev-1.14.0";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    operation_id: String,
    run: u32,
    project: u32,
    generation: u32,
    phase: u32,
    heldout: bool,
    point: String,
    baseline: Option<String>,
    outcome: Option<String>,
    /// Point-owner mapping of the observed answers. Bind it to the exact local event.
    candidate: Option<Mapped>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mapped {
    event_id: String,
    action: String,
    probability: f64,
}

fn options(point: &str) -> Result<&'static [&'static str], CliError> {
    match point {
        "P1" => Ok(&["answer", "propose_work", "settings"]),
        "P2" => Ok(&["plan", "clarify", "escalate"]),
        "P3" => Ok(&["small", "large"]),
        "P4" => Ok(&["run", "ask", "refuse"]),
        "P5" => Ok(&["review_again", "accept_nits"]),
        "P6" => Ok(&["retry_once", "ask", "stop"]),
        "P7" => Ok(&["notify", "quiet"]),
        _ => Err(CliError::usage("Unknown decision point")),
    }
}

fn reason(value: &Value) -> Value {
    match value.as_str() {
        Some(
            code @ ("flag_off" | "point_off" | "consent_required" | "ledger_unavailable"
            | "offline" | "missing_key" | "oversize_state" | "oversize_request"
            | "invalid_response" | "invalid_point" | "deadline" | "unauthorized"
            | "invalid_request" | "http_error" | "rate_limited" | "overloaded"
            | "transport_error" | "no_opinion" | "no_candidate" | "below_threshold"
            | "missing_threshold"),
        ) => json!(code),
        None if value.is_null() => Value::Null,
        _ => json!("other"),
    }
}

// Dynamic flow names and question keys may contain private labels. Only export
// ordinal identifiers, answer kinds, numbers and the permutation for each batch.
fn evidence(payload: &Value) -> Result<(Value, Value), CliError> {
    let invalid = || CliError::usage("Malformed decision answers");
    let mut answers = BTreeMap::new();
    let mut orders = BTreeMap::new();
    for (i, (name, a)) in payload["answers"]
        .as_object()
        .ok_or_else(invalid)?
        .iter()
        .enumerate()
    {
        let q = format!("q{}", i + 1);
        let number = |v: &Value| {
            v.as_f64()
                .filter(|x| (0.0..=1.0).contains(x))
                .ok_or_else(invalid)
        };
        let kind = &a["type"];
        let out = match kind.as_str() {
            Some("noul") => json!({"type":"noul","noul":number(&a["noul"])?}),
            Some("choice" | "score") => {
                let mut probabilities = BTreeMap::new();
                let mut aliases = BTreeMap::new();
                for (j, (label, p)) in a["probabilities"]
                    .as_object()
                    .ok_or_else(invalid)?
                    .iter()
                    .enumerate()
                {
                    let alias = if kind == "score" {
                        label.parse::<u8>().map_err(|_| invalid())?.to_string()
                    } else {
                        format!("o{}", j + 1)
                    };
                    probabilities.insert(alias.clone(), number(p)?);
                    aliases.insert(label.as_str(), alias);
                }
                let mut out = json!({"type":kind,"confidence":number(&a["confidence"])?,"probabilities":probabilities});
                if kind == "choice" {
                    let alias = |v: &Value| {
                        aliases
                            .get(v.as_str().ok_or_else(invalid)?)
                            .cloned()
                            .ok_or_else(invalid)
                    };
                    out["choice"] = json!(alias(&a["choice"])?);
                    let order = payload["option_order"][name]
                        .as_array()
                        .ok_or_else(invalid)?;
                    orders.insert(
                        q.clone(),
                        order.iter().map(alias).collect::<Result<Vec<_>, _>>()?,
                    );
                } else {
                    out["score"] = json!(a["score"].as_f64().ok_or_else(invalid)?);
                }
                out
            }
            _ => return Err(invalid()),
        };
        answers.insert(q, out);
    }
    Ok((json!(answers), json!(orders)))
}

fn redacted_event(
    event: &tamma_core::StoredEvent,
    selection: &Selection,
    row: usize,
    case: &mut Value,
) -> Result<Value, CliError> {
    let payload = &event.payload;
    if payload["point_id"] != selection.point || payload["chosen_action"] != "baseline" {
        return Err(CliError::usage("Point or Observe action mismatch"));
    }
    let (answers, orders) = evidence(payload)?;
    let alias = format!("event-{row}");
    if let Some(mapped) = &selection.candidate {
        if mapped.event_id != event.event_id.to_string()
            || answers.as_object().is_none_or(|a| a.is_empty())
        {
            return Err(CliError::usage(
                "Candidate does not match the recorded evidence",
            ));
        }
        case["candidate"] = json!({
            "event_id": alias, "action": mapped.action, "probability": mapped.probability
        });
    }
    let tokens = payload["input_tokens"]
        .as_u64()
        .ok_or_else(|| CliError::usage("Invalid token count"))?;
    let latency = payload["latency_ms"]
        .as_u64()
        .ok_or_else(|| CliError::usage("Invalid latency"))?;
    let model = payload["model"]
        .as_str()
        .map(|model| if model == MODEL { MODEL } else { "other" });
    Ok(json!({
        "event_id": alias, "correlation_id": format!("op-{row}"), "type": EVENT,
        "payload": {
            "mode": "observe", "point_id": selection.point, "chosen_action": "baseline",
            "answers": answers, "option_order": orders, "model": model, "latency_ms": latency,
            "input_tokens": tokens, "fallback_reason": reason(&payload["fallback_reason"])
        }
    }))
}

pub(crate) async fn export(ctx: &Ctx, index: &Path, consent: bool) -> Result<Outcome, CliError> {
    if !consent {
        return Err(CliError::usage(
            "Confirm permission for the selected operations with --consent",
        ));
    }
    let selections: Vec<Selection> = serde_json::from_slice(&std::fs::read(index)?)
        .map_err(|_| CliError::usage("Invalid local operation index"))?;
    let mut by_id = BTreeMap::new();
    let mut runs = BTreeMap::new();
    let mut splits = BTreeMap::new();
    let mut cases = Vec::new();
    for (i, s) in selections.iter().enumerate() {
        let allowed = options(&s.point)?;
        if by_id.insert(s.operation_id.clone(), i).is_some()
            || [&s.baseline, &s.outcome]
                .into_iter()
                .flatten()
                .any(|v| !allowed.contains(&v.as_str()))
            || s.candidate.as_ref().is_some_and(|c| {
                !allowed.contains(&c.action.as_str()) || !(0.0..=1.0).contains(&c.probability)
            })
        {
            return Err(CliError::usage("Duplicate operation or unknown label"));
        }
        let run = format!("run-{}", s.run);
        let group = json!({"project":format!("project-{}",s.project),"split":if s.heldout {"heldout"} else {"tune"}});
        if runs
            .insert(run.clone(), group.clone())
            .is_some_and(|old| old != group)
            || splits
                .insert(s.project, s.heldout)
                .is_some_and(|old| old != s.heldout)
        {
            return Err(CliError::usage(
                "Inconsistent project or split in operation index",
            ));
        }
        cases.push(json!({"operation_id":format!("op-{i}"),"point":s.point,"phase":format!("phase-{}",s.phase),
            "generation":s.generation,"run":run,"schema":"d12-v1","state":{},"options":allowed,
            "baseline":s.baseline,"outcome":s.outcome}));
    }
    let mut session = ctx.session().await?;
    let status = session.client.call("daemon.status", json!({})).await?;
    let through: Seq = serde_json::from_value(status["head"].clone())
        .map_err(|_| CliError::internal("Invalid replay head"))?;
    let filter = EventFilter {
        types: vec![EventType::parse(EVENT)?],
        ..Default::default()
    };
    let mut events = Vec::new();
    let mut invalid = None;
    let mut seen = BTreeSet::new();
    let mut matched = BTreeSet::new();
    crate::model::replay_pages(
        &mut session.client,
        filter,
        Seq::ZERO,
        Some(through),
        None,
        |page| {
            for event in &page.events {
                let Some(&row) = by_id.get(&event.correlation_id.to_string()) else {
                    continue;
                };
                if event.payload["mode"] != "observe" || !seen.insert(event.event_id) {
                    continue;
                }
                if !matched.insert(row) {
                    invalid = Some(CliError::usage("Multiple batches for one operation"));
                    break;
                }
                match redacted_event(event, &selections[row], row, &mut cases[row]) {
                    Ok(result) => events.push(result),
                    Err(error) => {
                        invalid = Some(error);
                        break;
                    }
                }
            }
        },
    )
    .await?;
    if let Some(e) = invalid {
        return Err(e);
    }
    if selections
        .iter()
        .enumerate()
        .any(|(i, s)| s.candidate.is_some() && !matched.contains(&i))
    {
        return Err(CliError::usage("Candidate lacks an observed batch"));
    }
    let bundle = json!({"manifest":{"revision":"local-v1","schema":"d12-v1","model":MODEL,"source":"observe-export","runs":runs},
        "cases":cases,"pages":[{"events":events,"has_more":false,"next_after_seq":events.len().to_string()}]});
    Ok(Outcome::ok(
        "export-decisions",
        json!({"dataset":bundle}),
        bundle.to_string(),
    ))
}
