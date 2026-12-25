//! Read committed reviews in document order, including runs created before review cards.
use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};

use crate::documents::{DocumentEnvelope, DocumentTypeKey};
use crate::engine::WorkflowRow;
use crate::error::Result;

static DEPENDS_ON_LIST_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"`?\bdepends(?:On|_on)\b`?\s*[:=]?\s*\[\s*([^\]]+)\s*\]")
        .expect("constant regex compiles")
});
static DEPENDS_ON_SINGLE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"`?\bdepends(?:On|_on)\b`?\s*[:=]\s*('[^']+'|\x22[^\x22]+\x22)")
        .expect("constant regex compiles")
});
static DOT_DEPENDS_ON_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"`?\.depends(?:On|_on)\b`?").expect("constant regex compiles"));
static BARE_DEPENDS_ON_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"`?\bdepends(?:On|_on)\b`?").expect("constant regex compiles"));
static DOT_TEST_INTENT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"`?\.test(?:Intent|_intent)\b`?").expect("constant regex compiles")
});
static BARE_TEST_INTENT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"`?\btest(?:Intent|_intent)\b`?").expect("constant regex compiles")
});
static ADDRESSED_COMMENTS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"`?\.?addressedComments\b`?").expect("constant regex compiles"));

const STEP_FIELDS: &[(&str, &str)] = &[
    ("dependsOn", "what '{title}' depends on"),
    ("depends_on", "what '{title}' depends on"),
    ("testIntent", "checks for '{title}'"),
    ("test_intent", "checks for '{title}'"),
    ("files", "files for '{title}'"),
    ("title", "title of '{title}'"),
    ("description", "description of '{title}'"),
    ("estimateHours", "estimate for '{title}'"),
    ("estimate_hours", "estimate for '{title}'"),
];

fn collect_step_titles(docs: &[DocumentEnvelope]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for doc in docs {
        if !matches!(
            doc.document_type,
            DocumentTypeKey::Plan | DocumentTypeKey::Decomposition
        ) {
            continue;
        }
        for task in doc.body["tasks"].as_array().into_iter().flatten() {
            let Some(id) = task["id"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            let Some(title) = task["title"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            map.insert(id.to_owned(), title.to_owned());
        }
    }
    map
}

/// Maps plan step IDs to their human-readable titles across all plan revisions in a workflow.
pub(crate) fn workflow_step_titles(
    conn: &Connection,
    workflow_id: &str,
) -> Result<BTreeMap<String, String>> {
    let mut stmt = conn.prepare(
        "SELECT envelope FROM documents WHERE workflow_id=?1 AND document_type IN ('plan','decomposition') ORDER BY ord",
    )?;
    let rows = stmt.query_map([workflow_id], |r| r.get::<_, String>(0))?;
    let mut docs = Vec::new();
    for row in rows {
        docs.push(serde_json::from_str::<DocumentEnvelope>(&row?)?);
    }
    Ok(collect_step_titles(&docs))
}

pub(crate) fn plan_references(
    mut titles: BTreeMap<String, String>,
    requirements: Option<&str>,
    review: &Value,
) -> BTreeMap<String, String> {
    for criterion in crate::done_gates::acceptance_criteria(requirements.unwrap_or_default()) {
        titles.insert(criterion.id, criterion.text);
    }
    let issues: Vec<_> = review["issues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|issue| {
            Some((
                issue["id"].as_str()?.to_owned(),
                humanize_plan_text(issue["description"].as_str()?, &titles),
            ))
        })
        .collect();
    titles.extend(issues);
    titles
}

fn is_ident_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '/' | '\\')
}

fn is_step_id_like(id: &str) -> bool {
    id.len() >= 2 && (id.contains(['-', '_', ':']) || id.chars().any(|c| c.is_ascii_digit()))
}

fn at_sentence_start(prefix: &str) -> bool {
    let trimmed = prefix.trim_end();
    trimmed.is_empty() || trimmed.ends_with(['.', '!', '?', '\n'])
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn replace_step_refs(input: &str, id: &str, title: &str) -> String {
    if id.is_empty() || !input.contains(id) {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(rel) = input[cursor..].find(id) {
        let start = cursor + rel;
        let end = start + id.len();
        let opener = input[..start]
            .chars()
            .next_back()
            .filter(|c| matches!(c, '`' | '"' | '\''));
        let prefix_before_opener = match opener {
            Some(ch) => &input[..start - ch.len_utf8()],
            None => &input[..start],
        };
        let boundary_before = prefix_before_opener
            .chars()
            .next_back()
            .is_none_or(|c| !is_ident_char(c) && c != '.');

        if boundary_before {
            // 1. Check `<id>.<field>` (with optional matching opener/closer).
            if let Some(after_dot) = input[end..].strip_prefix('.') {
                if let Some((field, template)) = STEP_FIELDS.iter().find(|(field, _)| {
                    after_dot.strip_prefix(field).is_some_and(|rest| {
                        rest.chars()
                            .next()
                            .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_')
                    })
                }) {
                    let after_field = end + 1 + field.len();
                    let (replace_start, replace_end) = match opener {
                        Some(op) if input[after_field..].starts_with(op) => {
                            (start - op.len_utf8(), after_field + op.len_utf8())
                        }
                        _ => (start, after_field),
                    };
                    out.push_str(&input[cursor..replace_start]);
                    let phrase = template.replace("{title}", title);
                    if at_sentence_start(&out) {
                        out.push_str(&capitalize_first(&phrase));
                    } else {
                        out.push_str(&phrase);
                    }
                    cursor = replace_end;
                    continue;
                }
            }

            // 2. Check standalone `<id>` (wrapped in matching quotes/backticks, or step-id-like).
            let wrapped = opener.filter(|op| input[end..].starts_with(*op));
            if let Some(op) = wrapped {
                let after_close = end + op.len_utf8();
                let boundary_after = input[after_close..]
                    .chars()
                    .next()
                    .is_none_or(|c| !is_ident_char(c));
                if boundary_after {
                    out.push_str(&input[cursor..start - op.len_utf8()]);
                    out.push('\'');
                    out.push_str(title);
                    out.push('\'');
                    cursor = after_close;
                    continue;
                }
            } else if is_step_id_like(id) {
                let next_char = input[end..].chars().next();
                let looks_like_file_ext = next_char == Some('.')
                    && input[end + 1..]
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphanumeric());
                let boundary_after =
                    !looks_like_file_ext && next_char.is_none_or(|c| !is_ident_char(c));
                if boundary_after {
                    out.push_str(&input[cursor..start]);
                    out.push('\'');
                    out.push_str(title);
                    out.push('\'');
                    cursor = end;
                    continue;
                }
            }
        }

        out.push_str(&input[cursor..end]);
        cursor = end;
    }
    out.push_str(&input[cursor..]);
    out
}

/// Replaces internal plan step IDs and schema field names (e.g. `task-x.dependsOn`) with
/// human-readable step titles and plain English phrasing.
pub(crate) fn humanize_plan_text(text: &str, step_titles: &BTreeMap<String, String>) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut pairs: Vec<(&str, &str)> = step_titles
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    pairs.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(b.0)));

    let mut out = text.to_owned();
    for (id, title) in pairs {
        out = replace_step_refs(&out, id, title);
    }

    out = DEPENDS_ON_LIST_RE
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            let items: Vec<String> = caps[1]
                .split(',')
                .map(|part| part.trim().trim_matches(|c| matches!(c, '"' | '\'' | '`')))
                .filter(|part| !part.is_empty())
                .map(|part| format!("'{part}'"))
                .collect();
            if items.is_empty() {
                "depends on".to_owned()
            } else {
                format!("depends on {}", items.join(", "))
            }
        })
        .into_owned();
    out = DEPENDS_ON_SINGLE_RE
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            let inner = caps[1].trim_matches(|c| matches!(c, '"' | '\''));
            format!("depends on '{inner}'")
        })
        .into_owned();
    out = DOT_DEPENDS_ON_RE
        .replace_all(&out, " dependencies")
        .into_owned();
    out = BARE_DEPENDS_ON_RE
        .replace_all(&out, "depends on")
        .into_owned();
    out = DOT_TEST_INTENT_RE.replace_all(&out, " checks").into_owned();
    out = BARE_TEST_INTENT_RE.replace_all(&out, "checks").into_owned();
    out = ADDRESSED_COMMENTS_RE
        .replace_all(&out, "review replies")
        .into_owned();
    out
}

fn humanize_issues(issues: &Value, step_titles: &BTreeMap<String, String>) -> Value {
    let Some(items) = issues.as_array() else {
        return issues.clone();
    };
    Value::Array(
        items
            .iter()
            .map(|issue| {
                let mut cloned = issue.clone();
                if let Some(obj) = cloned.as_object_mut() {
                    for field in ["description", "proposedAction"] {
                        if let Some(text) = obj.get(field).and_then(Value::as_str) {
                            obj.insert(
                                field.to_owned(),
                                json!(humanize_plan_text(text, step_titles)),
                            );
                        }
                    }
                }
                cloned
            })
            .collect(),
    )
}

fn humanize_responses(responses: &Value, step_titles: &BTreeMap<String, String>) -> Value {
    let Some(items) = responses.as_array() else {
        return responses.clone();
    };
    Value::Array(
        items
            .iter()
            .map(|entry| {
                let mut cloned = entry.clone();
                if let Some(obj) = cloned.as_object_mut() {
                    if let Some(text) = obj.get("response").and_then(Value::as_str) {
                        obj.insert(
                            "response".to_owned(),
                            json!(humanize_plan_text(text, step_titles)),
                        );
                    }
                }
                cloned
            })
            .collect(),
    )
}

fn plan_changes(
    before: &Value,
    after: &Value,
    step_titles: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut changes = Vec::new();
    if before["summary"] != after["summary"] {
        if let Some(summary) = after["summary"].as_str() {
            changes.push(humanize_plan_text(summary, step_titles));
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
                // The line may be a list item at any depth, and the id marked as code.
                let line = line.trim_start();
                let line = ["- ", "* "]
                    .iter()
                    .find_map(|m| line.strip_prefix(m))
                    .unwrap_or(line);
                let (key, text) = line.split_once(" - ")?;
                let key = key.trim();
                (key.trim_matches('`') == id && !text.trim().is_empty()).then_some(text.trim())
            })?;
            Some(comment_reply(issue, id, reply))
        })
        .collect()
}

/// Associate a reply to a repair issue with the original review and issue.
pub(crate) fn comment_reply(issue: &Value, id: &str, reply: &str) -> Value {
    let mut response = json!({"issueId": id, "response": reply});
    if let (Some(review), Some(original)) = (
        issue["review_id"].as_str(),
        issue["original_issue_id"].as_str(),
    ) {
        response["review_id"] = json!(review);
        response["original_issue_id"] = json!(original);
    }
    response
}

/// Older diff reviews have only the settle event and the stage advancement. Plan reviews
/// settle the plan document, so its acceptance receipt must belong to that same settle gate.
fn accepted_settlements(conn: &Connection, wf: &WorkflowRow) -> Result<BTreeMap<String, Value>> {
    let mut stmt = conn.prepare(
        "SELECT s.payload, b.consumed_by FROM outbox s
         LEFT JOIN bookmarks b ON b.workflow_id = ?1 AND b.gate = 'accept'
           AND json_extract(b.request, '$.review_id') = json_extract(s.payload, '$.review_id')
           AND json_extract(b.request, '$.settle_action') = json_extract(s.payload, '$.action')
           AND json_extract(b.response, '$.decision') = 'accept'
         WHERE s.event_type = 'DOCUMENT.REVIEW.SETTLED'
           AND json_extract(s.payload, '$.workflow_id') = ?1
           AND json_extract(s.payload, '$.decision') = 'accept'
           AND (
             (json_extract(s.payload, '$.document_type') = 'review'
               AND (json_extract(s.payload, '$.needs_person') = 0 OR b.bookmark_id IS NOT NULL)
               AND EXISTS (SELECT 1 FROM outbox done
                 WHERE done.event_type = 'WORKFLOW.STAGE.COMPLETED'
                   AND json_extract(done.payload, '$.workflow_id') = ?1
                   AND json_extract(done.payload, '$.document_id') = json_extract(s.payload, '$.review_id')))
             OR
             (json_extract(s.payload, '$.document_type') = 'plan'
               AND EXISTS (SELECT 1 FROM outbox done
                 WHERE done.event_type = 'DOCUMENT.ACCEPT.RECORDED'
                   AND json_extract(done.payload, '$.bookmark_id') = b.bookmark_id
                   AND json_extract(done.payload, '$.document_id') = json_extract(s.payload, '$.document_id')))
           )",
    )?;
    let rows = stmt.query_map([&wf.workflow_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
    })?;
    let mut accepted = BTreeMap::new();
    for row in rows {
        let (payload, by) = row?;
        let mut settlement: Value = serde_json::from_str(&payload)?;
        settlement["accepted_by"] = json!(by);
        if let Some(id) = settlement["review_id"].as_str() {
            accepted.insert(id.to_owned(), settlement);
        }
    }
    let mut person = conn.prepare(
        "SELECT json_extract(context, '$.settled') FROM lifecycle_runs
         WHERE workflow_id = ?1 AND phase = 'done'
           AND json_extract(context, '$.settled.decision') = 'accept'
           AND json_extract(context, '$.settled.accepted_by') IS NOT NULL",
    )?;
    let rows = person.query_map([&wf.workflow_id], |r| r.get::<_, String>(0))?;
    for row in rows {
        let settlement: Value = serde_json::from_str(&row?)?;
        if let Some(id) = settlement["review_id"].as_str() {
            accepted.insert(id.to_owned(), settlement);
        }
    }
    for stage in wf.outputs.values() {
        if let Some(settled) = stage["settled_reviews"].as_object() {
            accepted.extend(
                settled
                    .iter()
                    .map(|(id, value)| (id.clone(), value.clone())),
            );
        }
    }
    Ok(accepted)
}

pub(crate) fn read(conn: &Connection, wf: &WorkflowRow) -> Result<Value> {
    let mut stmt = conn.prepare("SELECT envelope FROM documents WHERE workflow_id=?1 AND document_type IN ('review','plan') ORDER BY ord")?;
    let rows = stmt.query_map([&wf.workflow_id], |r| r.get::<_, String>(0))?;
    let mut docs = Vec::new();
    for row in rows {
        docs.push(serde_json::from_str::<DocumentEnvelope>(&row?)?);
    }
    let titles = collect_step_titles(&docs);
    let requirements = crate::requirements::driver::approved_document(conn, wf)?;
    let settlements = accepted_settlements(conn, wf)?;

    let mut operations = conn.prepare("SELECT o.output FROM lifecycle_ops o JOIN lifecycle_runs r USING(run_id)
        WHERE r.workflow_id=?1 AND o.status='done' AND
        ((o.kind='produce' AND o.document_id=?2) OR (o.kind='review' AND json_extract(o.output,'$.body.subject.id')=?3))
        ORDER BY o.rowid")?;
    let mut producing_stage = conn.prepare(
        "SELECT r.stage_id, r.generation FROM lifecycle_ops o JOIN lifecycle_runs r USING(run_id)
         WHERE r.workflow_id = ?1 AND o.document_id = ?2 AND o.kind = 'produce' LIMIT 1",
    )?;
    let fixes: Vec<_> = wf
        .graph
        .iter()
        .filter(|s| matches!(s, crate::engine::StageDef::Implement { .. }))
        .filter_map(|s| wf.outputs.get(s.id()))
        .flat_map(|s| s["fixes"].as_array().into_iter().flatten())
        .collect();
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
        .filter(|d| d.document_type == DocumentTypeKey::Review)
    {
        let subject = &review.body["subject"];
        let plan = docs.iter().find(|d| {
            Some(d.document_id.as_str()) == subject["id"].as_str()
                && d.document_type == DocumentTypeKey::Plan
        });
        if plan.is_none() && subject["kind"] != "diff" {
            continue;
        }
        let step_titles = plan_references(titles.clone(), requirements.as_deref(), &review.body);
        let mut reviewers = Vec::new();
        let rows = operations.query_map(
            rusqlite::params![wf.workflow_id, review.document_id, subject["id"].as_str()],
            |r| r.get::<_, String>(0),
        )?;
        for row in rows {
            let op: Value = serde_json::from_str(&row?)?;
            let summary = op["body"]["summary"]
                .as_str()
                .map(|s| json!(humanize_plan_text(s, &step_titles)))
                .unwrap_or_else(|| op["body"]["summary"].clone());
            let issues = humanize_issues(&op["body"]["issues"], &step_titles);
            reviewers.push(json!({"provider":op["provider"],"account":op["account_label"].as_str().or(op["provider_instance_id"].as_str()),"verdict":op["body"]["verdict"],"summary":summary,"issues":issues}));
        }
        let mut responses = Value::Null;
        let mut changes = Vec::new();
        // A diff review that sent the work back for another round. Review triage can escalate
        // a nit on a review that approved (the stored document still says `approve`), so this
        // comes from the run's own fix record, not from the verdict.
        let mut revision_requested = false;
        if let Some(plan) = plan {
            if let Some(next) = docs.iter().find(|d| {
                d.lineage_id == plan.lineage_id && d.input_ids.contains(&review.document_id)
            }) {
                responses = humanize_responses(&next.body["addressedComments"], &step_titles);
                if responses.as_array().is_none_or(Vec::is_empty) {
                    changes = plan_changes(&plan.body, &next.body, &step_titles);
                    if changes.is_empty() {
                        changes.push("The plan text stayed the same.".into());
                    }
                }
            }
        } else {
            let implement = wf.outputs.get("implement");
            // The fix made for this review, whatever its verdict. A fix recorded without a
            // review id (older runs) is matched by position, to `request_changes` reviews only.
            let fix = implement
                .and_then(|s| s["fixes"].as_array())
                .into_iter()
                .flatten()
                .find(|f| f["review_id"] == review.document_id)
                .or_else(|| {
                    if review.body["verdict"] == "request_changes" {
                        legacy_fixes.next()
                    } else {
                        None
                    }
                });
            revision_requested = fix.is_some()
                || implement.is_some_and(|s| s["pending_review_id"] == review.document_id);
            if let Some(fix) = fix {
                responses = humanize_responses(&fix["addressedComments"], &step_titles);
                if responses
                    .as_array()
                    .is_none_or(|r| r.len() < review.body["issues"].as_array().map_or(0, Vec::len))
                {
                    if let Some(summary) = fix["verification"]["summary"].as_str() {
                        changes.push(humanize_plan_text(summary, &step_titles));
                    }
                }
            }
        }
        let subject_document_id =
            plan.map_or(review.document_id.as_str(), |p| p.document_id.as_str());
        let stage_run: Option<(String, i64)> = producing_stage
            .query_row(
                rusqlite::params![wf.workflow_id, subject_document_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (stage, generation) = match stage_run {
            Some((id, generation)) => {
                let stage = if plan.is_some() {
                    id
                } else {
                    id.rsplit_once("-r")
                        .filter(|(_, n)| n.parse::<u64>().is_ok())
                        .map_or(id.as_str(), |(stage, _)| stage)
                        .to_owned()
                };
                (stage, Some(generation))
            }
            None => (
                plan.map_or_else(|| "diff_review".into(), |p| p.lineage_id.clone()),
                None,
            ),
        };
        let accepted_plan = plan.is_some_and(|p| wf.accepted.get(&stage) == Some(&p.document_id));
        for reply in fixes
            .iter()
            .flat_map(|fix| fix["addressedComments"].as_array().into_iter().flatten())
            .filter(|reply| reply["review_id"] == review.document_id)
        {
            if !responses.is_array() {
                responses = json!([]);
            }
            if let Some(items) = responses.as_array_mut() {
                items.push(
                    json!({"issueId": reply["original_issue_id"], "response": reply["response"]}),
                );
            }
        }
        let summary = review.body["summary"]
            .as_str()
            .map(|s| json!(humanize_plan_text(s, &step_titles)))
            .unwrap_or_else(|| review.body["summary"].clone());
        let mut issues = humanize_issues(&review.body["issues"], &step_titles);
        let required = fixes
            .iter()
            .find(|f| f["review_id"] == review.document_id)
            .map(|f| &f["requiredReviewIssues"]);
        if let Some(items) = issues.as_array_mut() {
            for issue in items {
                if required
                    .and_then(Value::as_array)
                    .is_some_and(|ids| ids.contains(&issue["id"]))
                {
                    issue["escalated"] = json!(true);
                }
            }
        }
        let mut round = json!({"kind":if plan.is_some() {"plan"} else {"diff"}, "document_id":review.document_id,
            "stage":stage,"generation":generation,"accepted_plan":accepted_plan,"subject_id":subject["id"],"verdict":review.body["verdict"],"summary":summary,"issues":issues,
            "reviewers":reviewers,"responses":responses,"changes":changes,
            "revision_requested":revision_requested});
        if let Some(settlement) = settlements.get(&review.document_id) {
            round["settled"] = json!("accept");
            round["settled_by"] = json!(settlement["accepted_by"]
                .as_str()
                .or_else(|| settlement["decided_by"].as_str()));
            if let Some(reason) = settlement["reason"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
            {
                round["settled_reason"] = json!(reason);
            }
        }
        history.push(round);
    }
    Ok(json!(history))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_card_text_expands_reviewer_issue_and_acceptance_references() {
        let review = json!({"issues": (1..=9).map(|i| json!({
            "id": format!("R{i}"), "description": format!("Review finding number {i}")
        })).collect::<Vec<_>>()});
        let refs = plan_references(
            BTreeMap::new(),
            Some("\n## Acceptance criteria\n- AC-8: Equal names keep their original order.\n"),
            &review,
        );
        let text = humanize_plan_text("Address R1 and R9; verify AC-8.", &refs);
        assert!(text.contains("Review finding number 1"));
        assert!(text.contains("Review finding number 9"));
        assert!(text.contains("Equal names keep their original order"));
        assert!(!text.contains("R9") && !text.contains("AC-8"));
    }

    #[test]
    fn humanizes_step_ids_and_field_names_without_touching_file_paths() {
        let mut titles = BTreeMap::new();
        titles.insert(
            "task-fix-pagecount".to_owned(),
            "Fix pageCount rounding".to_owned(),
        );
        titles.insert(
            "task-tests-pagecount".to_owned(),
            "Add page-count tests".to_owned(),
        );

        assert_eq!(
            humanize_plan_text(
                "task-tests-pagecount.dependsOn is missing task-fix-pagecount.",
                &titles
            ),
            "What 'Add page-count tests' depends on is missing 'Fix pageCount rounding'."
        );
        assert_eq!(
            humanize_plan_text(
                "Add `task-fix-pagecount` to `task-tests-pagecount.dependsOn`.",
                &titles
            ),
            "Add 'Fix pageCount rounding' to what 'Add page-count tests' depends on."
        );
        assert_eq!(
            humanize_plan_text("dependsOn: [\"task-tests-pagecount\"]", &titles),
            "depends on 'Add page-count tests'"
        );
        assert_eq!(
            humanize_plan_text("Edit src/task-tests-pagecount.ts carefully.", &titles),
            "Edit src/task-tests-pagecount.ts carefully."
        );
    }
}
