//! Read committed reviews in document order, including runs created before review cards.
use crate::documents::DocumentEnvelope;
use crate::engine::WorkflowRow;
use crate::error::Result;
use rusqlite::Connection;
use serde_json::{json, Value};

fn plan_changes(before: &Value, after: &Value) -> Vec<String> {
    let mut changes = Vec::new();
    if before["summary"] != after["summary"] {
        if let Some(summary) = after["summary"].as_str() {
            changes.push(summary.to_owned());
        }
    }
    for (source, target, removed) in [(after, before, false), (before, after, true)] {
        for task in source["tasks"].as_array().into_iter().flatten() {
            let old = target["tasks"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|t| t["id"] == task["id"]);
            let verb = match (old, removed) {
                (None, true) => "Removed",
                (None, false) => "Added",
                (Some(prev), false) if prev != task => "Updated",
                _ => continue,
            };
            changes.push(format!(
                "{verb} task “{}”.",
                task["title"].as_str().unwrap_or_default()
            ));
        }
    }
    changes
}

/// Capture per-comment replies from the implementer's existing plain-text fix summary.
pub(crate) fn addressed_comments(review: &Value, summary: &Value) -> Vec<Value> {
    let summary = summary.as_str().unwrap_or_default();
    review["issues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|issue| {
            let id = issue["id"].as_str()?;
            let reply = summary.lines().find_map(|line| {
                let (key, text) = line.split_once(" - ")?;
                (key.trim() == id && !text.trim().is_empty()).then_some(text.trim())
            })?;
            Some(json!({"issueId": id, "response": reply}))
        })
        .collect()
}

pub(crate) fn read(conn: &Connection, wf: &WorkflowRow) -> Result<Value> {
    let mut stmt = conn.prepare("SELECT envelope FROM documents WHERE workflow_id=?1 AND document_type IN ('review','plan') ORDER BY ord")?;
    let rows = stmt.query_map([&wf.workflow_id], |r| r.get::<_, String>(0))?;
    let mut docs = Vec::new();
    for row in rows {
        docs.push(serde_json::from_str::<DocumentEnvelope>(&row?)?);
    }

    let mut operations = conn.prepare("SELECT o.output FROM lifecycle_ops o JOIN lifecycle_runs r USING(run_id)
        WHERE r.workflow_id=?1 AND o.status='done' AND
        ((o.kind='produce' AND o.document_id=?2) OR (o.kind='review' AND json_extract(o.output,'$.body.subject.id')=?3))
        ORDER BY o.rowid")?;
    let mut history = Vec::new();
    let mut legacy_fixes = wf
        .outputs
        .get("implement")
        .and_then(|s| s["fixes"].as_array())
        .into_iter()
        .flatten()
        .filter(|f| f["diagnosis_id"].is_null() && f["review_id"].is_null());
    for review in docs
        .iter()
        .filter(|d| d.document_type == crate::documents::DocumentTypeKey::Review)
    {
        let subject = &review.body["subject"];
        let plan = docs.iter().find(|d| {
            Some(d.document_id.as_str()) == subject["id"].as_str()
                && d.document_type == crate::documents::DocumentTypeKey::Plan
        });
        if plan.is_none() && subject["kind"] != "diff" {
            continue;
        }
        let mut reviewers = Vec::new();
        let rows = operations.query_map(
            rusqlite::params![wf.workflow_id, review.document_id, subject["id"].as_str()],
            |r| r.get::<_, String>(0),
        )?;
        for row in rows {
            let op: Value = serde_json::from_str(&row?)?;
            reviewers.push(json!({"provider":op["provider"],"account":op["account_label"].as_str().or(op["provider_instance_id"].as_str()),"verdict":op["body"]["verdict"],"summary":op["body"]["summary"],"issues":op["body"]["issues"]}));
        }
        let mut responses = Value::Null;
        let mut changes = Vec::new();
        if let Some(plan) = plan {
            if let Some(next) = docs.iter().find(|d| {
                d.lineage_id == plan.lineage_id && d.input_ids.contains(&review.document_id)
            }) {
                responses = next.body["addressedComments"].clone();
                if responses.as_array().is_none_or(Vec::is_empty) {
                    changes = plan_changes(&plan.body, &next.body);
                    if changes.is_empty() {
                        changes.push("The plan text stayed the same.".into());
                    }
                }
            }
        } else if review.body["verdict"] == "request_changes" {
            let fix = wf
                .outputs
                .get("implement")
                .and_then(|s| s["fixes"].as_array())
                .into_iter()
                .flatten()
                .find(|f| f["review_id"] == review.document_id)
                .or_else(|| legacy_fixes.next());
            if let Some(fix) = fix {
                responses = fix["addressedComments"].clone();
                if responses
                    .as_array()
                    .is_none_or(|r| r.len() < review.body["issues"].as_array().map_or(0, Vec::len))
                {
                    if let Some(summary) = fix["verification"]["summary"].as_str() {
                        changes.push(summary.into());
                    }
                }
            }
        }
        history.push(json!({"kind":if plan.is_some() {"plan"} else {"diff"}, "document_id":review.document_id,
            "subject_id":subject["id"],"verdict":review.body["verdict"],"summary":review.body["summary"],"issues":review.body["issues"],
            "reviewers":reviewers,"responses":responses,"changes":changes}));
    }
    Ok(json!(history))
}
