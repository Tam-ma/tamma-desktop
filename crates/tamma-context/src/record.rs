//! The record schema, the one B1 record kind (`turn_output`), and redaction.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tamma_core::redact::{
    is_sensitive_key, redact, redact_personal, strip_control_and_bidi, REDACTED,
};

use crate::names::{ContextRef, ThreadKey};

/// The record shape version, `v`.
pub const RECORD_VERSION: u32 = 1;

/// The kind of the B1 record, written by STREAMED step (c).
pub const TURN_OUTPUT: &str = "turn_output";

/// One stored record: one frame body. Any field without a value is `null`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub v: u32,
    pub seq: u64,
    pub at_ms: i64,
    pub kind: String,
    pub project_id: String,
    pub thread_key: ThreadKey,
    pub workflow_id: Option<String>,
    pub thread_id: Option<String>,
    pub stage_id: Option<String>,
    pub turn_id: Option<String>,
    pub attempt_id: Option<String>,
    pub call_id: Option<String>,
    pub provider_instance_id: Option<String>,
    pub model: Option<String>,
    pub native_session_id: Option<String>,
    pub data: Value,
}

/// A finished turn's output, as STREAMED step (c) hands it to B before appending its A event.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnOutput {
    /// `None` or `""` files the record under `_none`.
    pub project_id: Option<String>,
    pub thread_key: ThreadKey,
    pub workflow_id: Option<String>,
    pub thread_id: Option<String>,
    pub stage_id: Option<String>,
    pub turn_id: Option<String>,
    pub attempt_id: Option<String>,
    pub provider_instance_id: Option<String>,
    pub model: Option<String>,
    pub native_session_id: Option<String>,
    /// The project worktree: paths inside it are stored relative to it.
    pub worktree: Option<PathBuf>,
    /// The turn's result object. `text`, `input`, `result` and `error` of 4 KiB or more move to
    /// blobs.
    pub data: Value,
}

impl TurnOutput {
    /// An output with only the required parts; the ids default to `None`.
    pub fn new(project_id: Option<&str>, thread_key: ThreadKey, data: Value) -> Self {
        TurnOutput {
            project_id: project_id.map(str::to_owned),
            thread_key,
            workflow_id: None,
            thread_id: None,
            stage_id: None,
            turn_id: None,
            attempt_id: None,
            provider_instance_id: None,
            model: None,
            native_session_id: None,
            worktree: None,
            data,
        }
    }
}

/// What `submit` hands back: where the record landed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receipt {
    pub project_id: String,
    pub thread_key: ThreadKey,
    pub seq: u64,
}

impl Receipt {
    /// The `contextRef` the producer puts on its store A event.
    pub fn context_ref(&self) -> ContextRef {
        ContextRef {
            project_id: self.project_id.clone(),
            thread_key: self.thread_key.clone(),
            seq: self.seq,
        }
    }
}

/// Scrubs one string: worktree paths made relative, control and BiDi characters dropped, then
/// the credential shapes and personal details (home folders, contacts). Stripping comes first
/// so a token split by an invisible character cannot pass redaction and be rejoined after it.
fn scrub(text: &str, worktree: Option<&str>) -> String {
    let relative = match worktree {
        Some(root) => text
            .replace(&format!("{root}/"), "")
            .replace(&format!("{root}\\"), ""),
        None => text.to_owned(),
    };
    redact_personal(&redact(&strip_control_and_bidi(&relative))).into_owned()
}

fn sensitive(key: &str) -> bool {
    let clean = strip_control_and_bidi(key);
    let normalized: String = clean.chars().filter(|c| !c.is_whitespace()).collect();
    is_sensitive_key(key) || is_sensitive_key(&clean) || is_sensitive_key(&normalized)
}

/// Redacts every string leaf (and key) of `value`; values under credential-shaped keys become
/// `[REDACTED]`, the rule `scrub_history_json` uses.
pub(crate) fn redact_value(value: Value, worktree: Option<&str>) -> Value {
    match value {
        Value::String(s) => Value::String(scrub(&s, worktree)),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|v| redact_value(v, worktree))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| {
                    let v = if sensitive(&k) {
                        Value::String(REDACTED.to_owned())
                    } else {
                        redact_value(v, worktree)
                    };
                    (scrub(&k, worktree), v)
                })
                .collect::<Map<_, _>>(),
        ),
        other => other,
    }
}

/// Redacts a record's content: `data` and `native_session_id`.
pub(crate) fn redact_record(mut record: Record, worktree: Option<&str>) -> Record {
    record.data = redact_value(record.data, worktree);
    record.native_session_id = record.native_session_id.map(|id| scrub(&id, worktree));
    record
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn credential_keys_and_shapes_are_redacted_everywhere() {
        let token = ["gh", "p_", &"Z9y8X7w6".repeat(5)].concat();
        let value = json!({
            "text": format!("here {token} there"),
            "nested": [{"api_key": "plain-value", "note": token.clone()}],
            token.clone(): 1,
        });
        let out = redact_value(value, None).to_string();
        assert!(!out.contains(&token), "{out}");
        assert!(!out.contains("plain-value"), "{out}");
        assert!(out.contains(REDACTED));
    }

    #[test]
    fn a_token_split_by_an_invisible_character_is_still_redacted() {
        let body = "Z9y8X7w6".repeat(5);
        for split in ['\u{200E}', '\u{7}', '\u{202E}'] {
            let joined = ["gh", "p_", &body].concat();
            let hidden = format!("gh{split}p_{body}");
            let out = redact_value(json!({ "text": hidden }), None).to_string();
            assert!(!out.contains(&joined), "{out}");
            assert!(out.contains(REDACTED), "{out}");
        }
    }

    #[test]
    fn worktree_paths_become_relative_and_controls_go() {
        let out = redact_value(
            json!(["/repo/wt/src/main.rs", "C:\\wt\\a.rs", "x\u{202E}y\u{7}"]),
            Some("/repo/wt"),
        );
        assert_eq!(out[0], "src/main.rs");
        assert_eq!(out[2], "xy");
        let win = redact_value(json!("C:\\wt\\a.rs"), Some("C:\\wt"));
        assert_eq!(win, "a.rs");
    }

    #[test]
    fn native_session_ids_are_scrubbed() {
        let token = ["sk", "-", "ant", "-", "api03-", &"Q1w2E3r4".repeat(6)].concat();
        let record = Record {
            v: RECORD_VERSION,
            seq: 0,
            at_ms: 0,
            kind: TURN_OUTPUT.into(),
            project_id: "p".into(),
            thread_key: ThreadKey::thread("t"),
            workflow_id: None,
            thread_id: None,
            stage_id: None,
            turn_id: None,
            attempt_id: None,
            call_id: None,
            provider_instance_id: None,
            model: None,
            native_session_id: Some(token.clone()),
            data: json!({}),
        };
        let out = redact_record(record, None);
        assert!(!out.native_session_id.unwrap().contains(&token));
    }
}
