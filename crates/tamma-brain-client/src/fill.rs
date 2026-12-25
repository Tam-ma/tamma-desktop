//! Engine 9 (`calls_and_fill`) local template filling and `questions_from` extraction.
//!
//! All templates (`brief_fill`, `question_fill`, `tracker_action.params` `{"fill": ...}`) arrive
//! unfilled from the Brain cell and are filled strictly on this device from local stage outputs
//! and start inputs. Filled text never crosses back to the Brain.

use std::collections::{BTreeMap, HashSet};

use serde_json::Value;

use crate::protocol::ReportValue;

/// Maximum length (in Unicode scalar values) of a locally filled step brief.
pub const MAX_FILLED_BRIEF_CHARS: usize = 64 * 1024;
/// Maximum length (in Unicode scalar values) of a locally filled wait question (matches
/// `limits::MAX_QUESTION_CHARS` so filled questions are never silently clipped on display).
pub const MAX_FILLED_QUESTION_CHARS: usize = crate::protocol::limits::MAX_QUESTION_CHARS;
/// Maximum total length (in Unicode scalar values) of extracted `questions_from` entries.
pub const MAX_EXTRACTED_QUESTIONS_CHARS: usize = 4_000;
/// Maximum length (in Unicode scalar values) of a single filled `tracker_action.params` value.
pub const MAX_FILLED_PARAM_CHARS: usize = 1_024;
/// Maximum number of questions extracted via `questions_from`.
pub const MAX_EXTRACTED_QUESTIONS: usize = 32;
/// Maximum recursion depth when walking `tracker_action.params`.
const MAX_PARAM_DEPTH: usize = 16;

/// Result of looking up a completed earlier stage's local output on this device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalStageOutput {
    /// Untruncated, verified local output text.
    Present(String),
    /// Earlier stage has no completed output in this run.
    Missing,
    /// Earlier stage output was truncated or failed local integrity verification.
    Truncated,
}

/// Closed reason why local template filling or `questions_from` extraction failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillError {
    MissingStageOutput,
    TruncatedStageOutput,
    TooLong,
}

impl FillError {
    /// Exact closed `reason_code` sent in `StepReceipt.reason_code` or `RespondRequest.reason_code`.
    pub const fn reason_code(self) -> &'static str {
        match self {
            FillError::MissingStageOutput => "missing_stage_output",
            FillError::TruncatedStageOutput => "truncated_stage_output",
            FillError::TooLong => "fill_too_long",
        }
    }
}

/// Renders a single-pass template string containing `{input.<name>}` or `{<stage>.<field>}`
/// placeholders. Substituted values are never re-scanned, preventing recursive expansion.
pub fn render_fill_template(
    template: &str,
    inputs: &BTreeMap<String, ReportValue>,
    lookup_stage: &mut dyn FnMut(&str) -> LocalStageOutput,
    max_chars: usize,
) -> Result<String, FillError> {
    render_with(template, max_chars, &mut |source, field| {
        resolve_placeholder(source, field, inputs, lookup_stage)
    })
}

fn render_with(
    template: &str,
    max_chars: usize,
    resolve: &mut dyn FnMut(&str, &str) -> Result<String, FillError>,
) -> Result<String, FillError> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('}') else {
            // Unclosed brace: keep literal remainder.
            out.push('{');
            out.push_str(after_open);
            rest = "";
            break;
        };
        let expr = &after_open[..close];
        if let Some((source, field)) = expr.split_once('.') {
            if is_placeholder_ident(source) && is_placeholder_ident(field) {
                let value = resolve(source, field)?;
                out.push_str(&value);
                if out.chars().count() > max_chars {
                    return Err(FillError::TooLong);
                }
                rest = &after_open[close + 1..];
                continue;
            }
        }
        // Not a valid `{source.field}` token: preserve verbatim.
        out.push('{');
        out.push_str(expr);
        out.push('}');
        rest = &after_open[close + 1..];
    }
    out.push_str(rest);
    if out.chars().count() > max_chars {
        return Err(FillError::TooLong);
    }
    Ok(out)
}

/// Extracts the template string from a `brief_fill` or `question_fill` JSON object (`{"fill": "..."}`).
pub fn extract_fill_string(spec: &Value) -> Option<&str> {
    spec.as_object()
        .and_then(|obj| obj.get("fill"))
        .and_then(Value::as_str)
}

/// Recursively replaces every `{"fill": "<template>"}` object inside `tracker_action.params`
/// with its locally rendered string value.
pub fn fill_json_params(
    value: &Value,
    inputs: &BTreeMap<String, ReportValue>,
    lookup_stage: &mut dyn FnMut(&str) -> LocalStageOutput,
    max_param_chars: usize,
) -> Result<Value, FillError> {
    fill_json_params_inner(value, inputs, lookup_stage, max_param_chars, 0)
}

fn fill_json_params_inner(
    value: &Value,
    inputs: &BTreeMap<String, ReportValue>,
    lookup_stage: &mut dyn FnMut(&str) -> LocalStageOutput,
    max_param_chars: usize,
    depth: usize,
) -> Result<Value, FillError> {
    if depth > MAX_PARAM_DEPTH {
        return Err(FillError::TooLong);
    }
    match value {
        Value::Object(map) => {
            if map.len() == 1 {
                if let Some(template) = map.get("fill").and_then(Value::as_str) {
                    let rendered =
                        render_fill_template(template, inputs, lookup_stage, max_param_chars)?;
                    return Ok(Value::String(rendered));
                }
            }
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(
                    k.clone(),
                    fill_json_params_inner(v, inputs, lookup_stage, max_param_chars, depth + 1)?,
                );
            }
            Ok(Value::Object(out))
        }
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(fill_json_params_inner(
                    item,
                    inputs,
                    lookup_stage,
                    max_param_chars,
                    depth + 1,
                )?);
            }
            Ok(Value::Array(out))
        }
        other => Ok(other.clone()),
    }
}

/// Extracts local follow-up questions declared by `AwaitHumanDirective.questions_from`
/// (`{"stage": "plan", "field": "questions", "dedupe": true}`).
pub fn extract_questions_from(
    spec: &Value,
    lookup_stage: &mut dyn FnMut(&str) -> LocalStageOutput,
) -> Result<Vec<String>, FillError> {
    let Some(obj) = spec.as_object() else {
        return Err(FillError::MissingStageOutput);
    };
    let Some(stage) = obj.get("stage").and_then(Value::as_str) else {
        return Err(FillError::MissingStageOutput);
    };
    let Some(field) = obj.get("field").and_then(Value::as_str) else {
        return Err(FillError::MissingStageOutput);
    };
    let dedupe = obj.get("dedupe").and_then(Value::as_bool).unwrap_or(false);

    let text = match lookup_stage(stage) {
        LocalStageOutput::Present(t) => t,
        LocalStageOutput::Missing => return Err(FillError::MissingStageOutput),
        LocalStageOutput::Truncated => return Err(FillError::TruncatedStageOutput),
    };
    let parsed = parse_stage_json(&text).ok_or(FillError::MissingStageOutput)?;
    let arr = parsed
        .get(field)
        .and_then(Value::as_array)
        .ok_or(FillError::MissingStageOutput)?;

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut total_chars = 0usize;
    for entry in arr {
        let q = entry
            .as_str()
            .or_else(|| entry.get("text").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            // An entry this app cannot show is not left out: the person would answer without it.
            .ok_or(FillError::MissingStageOutput)?;
        if dedupe && !seen.insert(q.to_ascii_lowercase()) {
            continue;
        }
        if out.len() >= MAX_EXTRACTED_QUESTIONS {
            return Err(FillError::TooLong);
        }
        total_chars = total_chars.saturating_add(q.chars().count());
        if total_chars > MAX_EXTRACTED_QUESTIONS_CHARS {
            return Err(FillError::TooLong);
        }
        out.push(q.to_owned());
    }
    if out.is_empty() {
        return Err(FillError::MissingStageOutput);
    }
    Ok(out)
}

/// Renders a wait's `question_fill`. When every `{stage.field}` in it is empty, the person would
/// get a question about nothing: that is a missing stage output.
pub fn fill_question(
    template: &str,
    inputs: &BTreeMap<String, ReportValue>,
    lookup_stage: &mut dyn FnMut(&str) -> LocalStageOutput,
) -> Result<String, FillError> {
    let (mut fields, mut empty) = (0, 0);
    let filled = render_with(template, MAX_FILLED_QUESTION_CHARS, &mut |source, field| {
        let value = resolve_placeholder(source, field, inputs, lookup_stage)?;
        if source != "input" {
            fields += 1;
            empty += usize::from(value.trim().is_empty());
        }
        Ok(value)
    })?;
    if fields > 0 && empty == fields {
        return Err(FillError::MissingStageOutput);
    }
    Ok(filled)
}

fn is_placeholder_ident(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn resolve_placeholder(
    source: &str,
    field: &str,
    inputs: &BTreeMap<String, ReportValue>,
    lookup_stage: &mut dyn FnMut(&str) -> LocalStageOutput,
) -> Result<String, FillError> {
    if source == "input" {
        let Some(v) = inputs.get(field) else {
            return Err(FillError::MissingStageOutput);
        };
        return Ok(format_report_value(v));
    }
    let text = match lookup_stage(source) {
        LocalStageOutput::Present(t) => t,
        LocalStageOutput::Missing => return Err(FillError::MissingStageOutput),
        LocalStageOutput::Truncated => return Err(FillError::TruncatedStageOutput),
    };
    let parsed = parse_stage_json(&text).ok_or(FillError::MissingStageOutput)?;
    let val = parsed.get(field).ok_or(FillError::MissingStageOutput)?;
    format_json_field(val).ok_or(FillError::MissingStageOutput)
}

fn format_report_value(v: &ReportValue) -> String {
    match v {
        ReportValue::Bool(b) => b.to_string(),
        ReportValue::Count(n) => n.to_string(),
        ReportValue::Text(s) => s.clone(),
    }
}

fn format_json_field(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) => Some(s.clone()),
        Value::Array(items) => {
            if items.iter().all(Value::is_string) {
                Some(
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", "),
                )
            } else {
                Some(v.to_string())
            }
        }
        Value::Object(_) => Some(v.to_string()),
    }
}

pub(crate) fn parse_stage_json(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        if v.is_object() {
            return Some(v);
        }
    }
    for marker in ["```json", "```JSON", "```"] {
        if let Some(start) = trimmed.find(marker) {
            let rest = &trimmed[start + marker.len()..];
            let rest = rest.strip_prefix('\r').unwrap_or(rest);
            let rest = rest.strip_prefix('\n').unwrap_or(rest);
            if let Some(end) = rest.find("```") {
                if let Ok(v) = serde_json::from_str::<Value>(rest[..end].trim()) {
                    if v.is_object() {
                        return Some(v);
                    }
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn render_fill_template_replaces_inputs_and_stage_fields_without_re_expansion() {
        let mut inputs = BTreeMap::new();
        inputs.insert("size".into(), ReportValue::Text("large".into()));
        inputs.insert("label".into(), ReportValue::Text("tamma:docs".into()));

        let mut lookup = |stage: &str| match stage {
            "plan" => LocalStageOutput::Present(
                r#"Summary:
```json
{"files": 4, "note": "literal {input.size} stays literal"}
```"#
                    .into(),
            ),
            "cut" => LocalStageOutput::Truncated,
            _ => LocalStageOutput::Missing,
        };

        let filled = render_fill_template(
            "Build {plan.files} files for {input.size}: {plan.note}",
            &inputs,
            &mut lookup,
            MAX_FILLED_BRIEF_CHARS,
        )
        .unwrap();
        assert_eq!(
            filled,
            "Build 4 files for large: literal {input.size} stays literal"
        );

        assert_eq!(
            render_fill_template("{missing.files}", &inputs, &mut lookup, 100),
            Err(FillError::MissingStageOutput)
        );
        assert_eq!(
            render_fill_template("{cut.files}", &inputs, &mut lookup, 100),
            Err(FillError::TruncatedStageOutput)
        );
        assert_eq!(
            render_fill_template(
                "Build {plan.files} files for {input.size}",
                &inputs,
                &mut lookup,
                10
            ),
            Err(FillError::TooLong)
        );

        let params = json!({"labels": ["tamma:base", {"fill": "{input.label}"}]});
        let filled_params = fill_json_params(&params, &inputs, &mut lookup, 128).unwrap();
        assert_eq!(
            filled_params,
            json!({"labels": ["tamma:base", "tamma:docs"]})
        );
    }

    #[test]
    fn extract_questions_from_dedupes_preserving_order() {
        let mut lookup = |stage: &str| match stage {
            "plan" => LocalStageOutput::Present(
                r#"{"questions": ["Deploy now?", "deploy now?", "Keep backups?"]}"#.into(),
            ),
            _ => LocalStageOutput::Missing,
        };
        let qs = extract_questions_from(
            &json!({"stage": "plan", "field": "questions", "dedupe": true}),
            &mut lookup,
        )
        .unwrap();
        assert_eq!(qs, vec!["Deploy now?", "Keep backups?"]);
    }

    #[test]
    fn a_list_the_person_cannot_be_shown_whole_is_missing() {
        for questions in [
            json!([]),
            json!(["Deploy now?", {"id": "q2"}]),
            json!(["Deploy now?", " "]),
            json!([{"text": ""}]),
        ] {
            let text = json!({"questions": questions}).to_string();
            assert_eq!(
                extract_questions_from(
                    &json!({"stage": "plan", "field": "questions"}),
                    &mut |_| LocalStageOutput::Present(text.clone()),
                ),
                Err(FillError::MissingStageOutput),
                "{text}"
            );
        }
    }

    #[test]
    fn a_question_about_nothing_is_missing_and_one_empty_part_is_not() {
        let fill = |template: &str| {
            fill_question(template, &BTreeMap::new(), &mut |_| {
                LocalStageOutput::Present(r#"{"plan": " ", "list": [], "risk": "low"}"#.into())
            })
        };
        assert_eq!(
            fill("Go ahead with {draft.plan}?"),
            Err(FillError::MissingStageOutput)
        );
        assert_eq!(
            fill("{draft.plan}{draft.list}"),
            Err(FillError::MissingStageOutput)
        );
        assert_eq!(
            fill("Risk: {draft.risk}. Open: {draft.list}").as_deref(),
            Ok("Risk: low. Open: ")
        );
        assert_eq!(fill("Go ahead?").as_deref(), Ok("Go ahead?"));
    }
}
