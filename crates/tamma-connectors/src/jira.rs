//! Jira Cloud (REST v3 + Agile 1.0): board/sprint and story-point field discovery, per-issue
//! transition discovery with required fields, and transition execution validated against
//! metadata discovered immediately before dispatch.
//!
//! Custom field IDs differ per site and context, so the story-point and sprint fields are
//! discovered (by schema `custom` key, then by name) rather than hard-coded. Issue bodies in
//! Atlassian Document Format are kept verbatim in the cache so unsupported blocks survive.

use serde::Serialize;
use serde_json::{json, Value};

use crate::cache::Entity;
use crate::error::{codes, ConnectorError, Result};

/// Story-point field schema keys used by Jira Software (classic and team-managed).
const STORY_POINT_KEYS: [&str; 2] = [
    "com.pyxis.greenhopper.jira:jsw-story-points",
    "com.atlassian.jira.plugin.system.customfieldtypes:float",
];
const SPRINT_KEY: &str = "com.pyxis.greenhopper.jira:gh-sprint";

/// Discovered custom-field context for a site.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct FieldContext {
    pub story_points_field: Option<String>,
    pub sprint_field: Option<String>,
}

/// Finds story-point and sprint fields in `GET /rest/api/3/field`.
pub fn discover_fields(fields: &Value) -> FieldContext {
    let mut ctx = FieldContext::default();
    let list = fields.as_array().cloned().unwrap_or_default();
    for f in &list {
        let custom = f["schema"]["custom"].as_str().unwrap_or_default();
        let id = f["id"].as_str().unwrap_or_default().to_owned();
        let name = f["name"].as_str().unwrap_or_default().to_ascii_lowercase();
        if custom == SPRINT_KEY && ctx.sprint_field.is_none() {
            ctx.sprint_field = Some(id.clone());
        }
        if custom == STORY_POINT_KEYS[0] {
            ctx.story_points_field = Some(id.clone());
        } else if ctx.story_points_field.is_none()
            && custom == STORY_POINT_KEYS[1]
            && (name == "story points" || name == "story point estimate")
        {
            ctx.story_points_field = Some(id);
        }
    }
    ctx
}

/// A transition available for one issue right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Transition {
    pub id: String,
    pub name: String,
    pub to_status_id: String,
    pub to_status: String,
    pub to_category: String,
    pub required_fields: Vec<String>,
    /// Allowed value IDs per field (when the field has an enumerated domain).
    pub allowed: Vec<(String, Vec<String>)>,
}

/// Parses `GET /rest/api/3/issue/{key}/transitions?expand=transitions.fields`.
pub fn parse_transitions(v: &Value) -> Vec<Transition> {
    v["transitions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            let mut required = Vec::new();
            let mut allowed = Vec::new();
            if let Some(fields) = t["fields"].as_object() {
                for (fid, meta) in fields {
                    if meta["required"].as_bool().unwrap_or(false)
                        && !meta["hasDefaultValue"].as_bool().unwrap_or(false)
                    {
                        required.push(fid.clone());
                    }
                    if let Some(values) = meta["allowedValues"].as_array() {
                        allowed.push((
                            fid.clone(),
                            values
                                .iter()
                                .filter_map(|x| x["id"].as_str().map(str::to_owned))
                                .collect(),
                        ));
                    }
                }
            }
            required.sort();
            Some(Transition {
                id: t["id"].as_str()?.to_owned(),
                name: t["name"].as_str().unwrap_or_default().to_owned(),
                to_status_id: t["to"]["id"].as_str().unwrap_or_default().to_owned(),
                to_status: t["to"]["name"].as_str().unwrap_or_default().to_owned(),
                to_category: t["to"]["statusCategory"]["key"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                required_fields: required,
                allowed,
            })
        })
        .collect()
}

/// Validates `fields` against the transition's discovered requirements.
pub fn validate_transition(t: &Transition, fields: &Value) -> Result<()> {
    let provided = fields.as_object();
    let missing: Vec<&String> = t
        .required_fields
        .iter()
        .filter(|f| provided.is_none_or(|p| !p.contains_key(*f)))
        .collect();
    if !missing.is_empty() {
        return Err(ConnectorError::coded(
            tamma_core::ErrorCode::InvalidParams,
            codes::TRACKER_REQUIRED,
            format!("transition `{}` requires fields {missing:?}", t.name),
        )
        .with_detail(json!({"missing": missing})));
    }
    if let Some(p) = provided {
        for (fid, allowed) in &t.allowed {
            if let Some(v) = p.get(fid) {
                let id = v["id"].as_str().or_else(|| v.as_str()).unwrap_or_default();
                if !allowed.is_empty() && !allowed.iter().any(|a| a == id) {
                    return Err(ConnectorError::coded(
                        tamma_core::ErrorCode::InvalidParams,
                        codes::TRACKER_INVALID,
                        format!("`{fid}` value is not allowed by transition `{}`", t.name),
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Jira status category → desktop status.
pub fn desktop_status(category: &str, name: &str) -> &'static str {
    match category {
        "done" => "done",
        "indeterminate" if name.to_ascii_lowercase().contains("review") => "in_review",
        "indeterminate" => "in_progress",
        _ if name.eq_ignore_ascii_case("backlog") => "backlog",
        _ => "todo",
    }
}

/// Jira priority name → desktop priority (Jira priorities are never mapped to Linear's
/// integer scale; the native name is preserved alongside).
pub fn desktop_priority(name: &str) -> &'static str {
    match name.to_ascii_lowercase().as_str() {
        "highest" | "blocker" => "urgent",
        "high" | "critical" => "high",
        "medium" | "major" => "medium",
        "low" | "lowest" | "minor" | "trivial" => "low",
        _ => "none",
    }
}

/// Maps a Jira issue (REST v3) to a cached entity.
pub fn map_issue(
    account_id: &str,
    site: &str,
    v: &Value,
    ctx: &FieldContext,
    now: &str,
) -> Option<Entity> {
    let id = v["id"].as_str()?.to_owned();
    let key = v["key"].as_str()?.to_owned();
    let f = &v["fields"];
    let sprint = ctx
        .sprint_field
        .as_ref()
        .map(|sf| f[sf.as_str()].clone())
        .unwrap_or(Value::Null);
    let points = ctx
        .story_points_field
        .as_ref()
        .map(|pf| f[pf.as_str()].clone())
        .unwrap_or(Value::Null);
    Some(Entity {
        account_id: account_id.to_owned(),
        tenant: site.to_owned(),
        kind: "jira_issue".into(),
        external_id: id,
        key: Some(key.clone()),
        title: f["summary"].as_str().unwrap_or_default().to_owned(),
        state: Some(
            f["status"]["statusCategory"]["key"]
                .as_str()
                .unwrap_or("new")
                .to_owned(),
        ),
        source_version: f["updated"]
            .as_str()
            .unwrap_or("1970-01-01T00:00:00.000+0000")
            .to_owned(),
        fields: json!({
            "status": f["status"]["name"],
            "status_id": f["status"]["id"],
            "priority": f["priority"]["name"],
            "assignee": f["assignee"]["displayName"],
            "labels": f["labels"],
            "parent_key": f["parent"]["key"],
            "issue_type": f["issuetype"]["name"],
            "description_adf": f["description"],
            "sprint": sprint,
            "story_points": points,
            "url": format!("https://{site}/browse/{key}"),
            "project_key": f["project"]["key"],
        }),
        observed_at: now.to_owned(),
        tombstone: false,
    })
}

/// `TASK.ISSUE.SYNCED` payload for a cached Jira issue.
pub fn task_payload(account_id: &str, e: &Entity) -> Value {
    let f = &e.fields;
    let task_id = format!("jira:{}", e.external_id);
    let sprint_id = f["sprint"]
        .as_array()
        .and_then(|a| a.last())
        .map(|s| s["id"].to_string());
    json!({
        "task_id": task_id,
        "taskId": task_id,
        "title": format!("{} {}", e.key.clone().unwrap_or_default(), e.title).trim(),
        "status": desktop_status(e.state.as_deref().unwrap_or(""), f["status"].as_str().unwrap_or("")),
        "priority": desktop_priority(f["priority"].as_str().unwrap_or("")),
        "milestoneId": sprint_id,
        "projectId": f["project_key"],
        "source": "jira",
        "url": f["url"],
        "assignee": f["assignee"],
        "labels": f["labels"],
        "issueKey": e.key,
        "issueId": e.external_id,
        "accountId": account_id,
        "nativeStatus": f["status"],
    })
}

/// Validates a Jira issue key (`ABC-123`).
pub fn validate_key(key: &str) -> Result<()> {
    let ok = key.split_once('-').is_some_and(|(p, n)| {
        !p.is_empty()
            && p.len() <= 32
            && p.bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            && !n.is_empty()
            && n.bytes().all(|b| b.is_ascii_digit())
    });
    if ok {
        Ok(())
    } else {
        Err(ConnectorError::invalid(format!(
            "invalid Jira issue key `{key}`"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_context_specific_fields() {
        let fields = json!([
            {"id": "customfield_10020", "name": "Sprint", "schema": {"custom": SPRINT_KEY}},
            {"id": "customfield_10016", "name": "Story point estimate", "schema": {"custom": STORY_POINT_KEYS[1]}},
            {"id": "customfield_10026", "name": "Story Points", "schema": {"custom": STORY_POINT_KEYS[0]}},
        ]);
        let ctx = discover_fields(&fields);
        assert_eq!(ctx.sprint_field.as_deref(), Some("customfield_10020"));
        assert_eq!(ctx.story_points_field.as_deref(), Some("customfield_10026"));
    }

    #[test]
    fn transitions_require_fields() {
        let v = json!({"transitions": [{"id": "31", "name": "Done", "to": {"id": "10002", "name": "Done", "statusCategory": {"key": "done"}},
            "fields": {"resolution": {"required": true, "allowedValues": [{"id": "1"}, {"id": "2"}]}}}]});
        let t = &parse_transitions(&v)[0];
        assert_eq!(t.required_fields, vec!["resolution"]);
        assert!(validate_transition(t, &json!({})).is_err());
        assert!(validate_transition(t, &json!({"resolution": {"id": "9"}})).is_err());
        assert!(validate_transition(t, &json!({"resolution": {"id": "1"}})).is_ok());
        assert!(validate_key("ENG-12").is_ok());
        assert!(validate_key("eng-12").is_err());
    }
}
