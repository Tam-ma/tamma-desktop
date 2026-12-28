//! GitHub Projects v2: field discovery, item hydration and typed field updates (GraphQL).
//!
//! Project *item* IDs are distinct from issue (content) IDs: one issue can sit in several
//! projects with different field values. Field types and their option / iteration IDs are
//! discovered first and every write is validated against the discovered schema; unknown
//! field types are preserved read-only instead of being coerced.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{codes, ConnectorError, Result};

pub const PROJECT_FIELDS: &str = "query ProjectFields($id: ID!) { node(id: $id) { ... on ProjectV2 { id title number fields(first: 50) { nodes { __typename ... on ProjectV2FieldCommon { id name dataType } ... on ProjectV2SingleSelectField { options { id name } } ... on ProjectV2IterationField { configuration { iterations { id title startDate duration } completedIterations { id title startDate duration } } } } } } } }";

pub const PROJECT_ITEMS: &str = "query ProjectItems($id: ID!, $first: Int!, $after: String) { node(id: $id) { ... on ProjectV2 { items(first: $first, after: $after) { nodes { id type updatedAt content { __typename ... on Issue { id number title state url repository { nameWithOwner } assignees(first: 5) { nodes { login } } labels(first: 20) { nodes { name } } } ... on PullRequest { id number title state url repository { nameWithOwner } } ... on DraftIssue { id title } } fieldValues(first: 30) { nodes { __typename ... on ProjectV2ItemFieldTextValue { text field { ... on ProjectV2FieldCommon { id name } } } ... on ProjectV2ItemFieldNumberValue { number field { ... on ProjectV2FieldCommon { id name } } } ... on ProjectV2ItemFieldDateValue { date field { ... on ProjectV2FieldCommon { id name } } } ... on ProjectV2ItemFieldSingleSelectValue { optionId name field { ... on ProjectV2FieldCommon { id name } } } ... on ProjectV2ItemFieldIterationValue { iterationId title field { ... on ProjectV2FieldCommon { id name } } } } } } pageInfo { hasNextPage endCursor } } } } }";

pub const ITEM_REPO: &str = "query ProjectItemRepo($id: ID!) { node(id: $id) { ... on ProjectV2Item { id content { __typename ... on Issue { repository { nameWithOwner } } ... on PullRequest { repository { nameWithOwner } } } } } }";

pub const UPDATE_FIELD: &str = "mutation UpdateProjectV2ItemFieldValue($input: UpdateProjectV2ItemFieldValueInput!) { updateProjectV2ItemFieldValue(input: $input) { projectV2Item { id updatedAt } } }";

pub const CLEAR_FIELD: &str = "mutation ClearProjectV2ItemFieldValue($input: ClearProjectV2ItemFieldValueInput!) { clearProjectV2ItemFieldValue(input: $input) { projectV2Item { id updatedAt } } }";

/// A discovered project field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectField {
    pub id: String,
    pub name: String,
    /// `TEXT`, `NUMBER`, `DATE`, `SINGLE_SELECT`, `ITERATION`, or a read-only built-in type.
    pub data_type: String,
    #[serde(default)]
    pub options: Vec<FieldOption>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldOption {
    pub id: String,
    pub name: String,
}

impl ProjectField {
    /// Only these types are writable through `updateProjectV2ItemFieldValue`.
    pub fn writable(&self) -> bool {
        matches!(
            self.data_type.as_str(),
            "TEXT" | "NUMBER" | "DATE" | "SINGLE_SELECT" | "ITERATION"
        )
    }
}

/// Parses `ProjectFields` data.
pub fn parse_fields(data: &Value) -> Result<(String, Vec<ProjectField>)> {
    let node = &data["node"];
    if node.is_null() {
        return Err(ConnectorError::not_found(
            "project not found or not visible to this account",
        ));
    }
    let title = node["title"].as_str().unwrap_or_default().to_owned();
    let fields = node["fields"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| {
            let id = f["id"].as_str()?.to_owned();
            let data_type = f["dataType"].as_str().unwrap_or("UNKNOWN").to_owned();
            let options: Vec<FieldOption> = if data_type == "ITERATION" {
                let cfg = &f["configuration"];
                cfg["iterations"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .chain(cfg["completedIterations"].as_array().into_iter().flatten())
                    .filter_map(|i| {
                        Some(FieldOption {
                            id: i["id"].as_str()?.to_owned(),
                            name: i["title"].as_str().unwrap_or_default().to_owned(),
                        })
                    })
                    .collect()
            } else {
                f["options"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|o| {
                        Some(FieldOption {
                            id: o["id"].as_str()?.to_owned(),
                            name: o["name"].as_str().unwrap_or_default().to_owned(),
                        })
                    })
                    .collect()
            };
            Some(ProjectField {
                id,
                name: f["name"].as_str().unwrap_or_default().to_owned(),
                data_type,
                options,
            })
        })
        .collect();
    Ok((title, fields))
}

/// A typed value for one field. Exactly one variant is sent; `Clear` unsets the field
/// (distinct from setting an empty text).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum FieldValue {
    Text(String),
    Number(f64),
    Date(String),
    SingleSelectOptionId(String),
    IterationId(String),
    Clear(bool),
}

/// Validates `value` against the discovered field and returns the GraphQL `value` input
/// (`None` = clear).
pub fn validate_value(field: &ProjectField, value: &FieldValue) -> Result<Option<Value>> {
    if !field.writable() {
        return Err(ConnectorError::unsupported(format!(
            "project field `{}` has type {} which is not writable through Projects v2 field updates",
            field.name, field.data_type
        )));
    }
    let mismatch = || {
        ConnectorError::coded(
            tamma_core::ErrorCode::InvalidParams,
            codes::TRACKER_INVALID,
            format!(
                "value does not match field `{}` of type {}",
                field.name, field.data_type
            ),
        )
    };
    let has_option = |id: &str| field.options.iter().any(|o| o.id == id);
    Ok(match (field.data_type.as_str(), value) {
        (_, FieldValue::Clear(true)) => None,
        ("TEXT", FieldValue::Text(t)) => Some(json!({"text": t})),
        ("NUMBER", FieldValue::Number(n)) if n.is_finite() => Some(json!({"number": n})),
        ("DATE", FieldValue::Date(d))
            if d.len() == 10 && d.as_bytes()[4] == b'-' && d.as_bytes()[7] == b'-' =>
        {
            Some(json!({"date": d}))
        }
        ("SINGLE_SELECT", FieldValue::SingleSelectOptionId(o)) if has_option(o) => {
            Some(json!({"singleSelectOptionId": o}))
        }
        ("ITERATION", FieldValue::IterationId(i)) if has_option(i) => {
            Some(json!({"iterationId": i}))
        }
        (
            "SINGLE_SELECT" | "ITERATION",
            FieldValue::SingleSelectOptionId(_) | FieldValue::IterationId(_),
        ) => {
            return Err(ConnectorError::coded(
                tamma_core::ErrorCode::InvalidParams,
                codes::TRACKER_INVALID,
                format!(
                    "option is not one of the discovered options of `{}`",
                    field.name
                ),
            ))
        }
        _ => return Err(mismatch()),
    })
}

/// Field values of one item keyed by field id (typed, natively identified).
pub fn item_values(item: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for v in item["fieldValues"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let Some(fid) = v["field"]["id"].as_str() else {
            continue;
        };
        let typed = match v["__typename"].as_str().unwrap_or("") {
            "ProjectV2ItemFieldTextValue" => json!({"text": v["text"]}),
            "ProjectV2ItemFieldNumberValue" => json!({"number": v["number"]}),
            "ProjectV2ItemFieldDateValue" => json!({"date": v["date"]}),
            "ProjectV2ItemFieldSingleSelectValue" => {
                json!({"single_select_option_id": v["optionId"], "name": v["name"]})
            }
            "ProjectV2ItemFieldIterationValue" => {
                json!({"iteration_id": v["iterationId"], "title": v["title"]})
            }
            other => json!({"unknown": other, "raw": v}),
        };
        out.insert(fid.to_owned(), typed);
    }
    Value::Object(out)
}

/// Desktop status for a project item: the `Status` single-select wins over issue state.
pub fn desktop_status(item: &Value, fields: &[ProjectField]) -> &'static str {
    let values = item_values(item);
    if let Some(status_field) = fields
        .iter()
        .find(|f| f.name.eq_ignore_ascii_case("status"))
    {
        if let Some(name) = values[&status_field.id]["name"].as_str() {
            let n = name.to_ascii_lowercase();
            return if n.contains("done") || n.contains("closed") {
                "done"
            } else if n.contains("review") {
                "in_review"
            } else if n.contains("progress") {
                "in_progress"
            } else if n.contains("backlog") {
                "backlog"
            } else {
                "todo"
            };
        }
    }
    match item["content"]["state"].as_str() {
        Some("CLOSED" | "MERGED") => "done",
        _ => "todo",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(t: &str) -> ProjectField {
        ProjectField {
            id: "F".into(),
            name: "Status".into(),
            data_type: t.into(),
            options: vec![FieldOption {
                id: "opt1".into(),
                name: "Done".into(),
            }],
        }
    }

    #[test]
    fn typed_validation() {
        assert_eq!(
            validate_value(&field("NUMBER"), &FieldValue::Number(3.0)).unwrap(),
            Some(json!({"number": 3.0}))
        );
        assert!(validate_value(&field("NUMBER"), &FieldValue::Text("x".into())).is_err());
        assert!(validate_value(
            &field("SINGLE_SELECT"),
            &FieldValue::SingleSelectOptionId("nope".into())
        )
        .is_err());
        assert_eq!(
            validate_value(&field("TEXT"), &FieldValue::Clear(true)).unwrap(),
            None
        );
        assert!(validate_value(&field("ASSIGNEES"), &FieldValue::Text("x".into())).is_err());
        assert!(validate_value(&field("DATE"), &FieldValue::Date("2026-13".into())).is_err());
    }
}
