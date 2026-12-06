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

/// Characters that render as nothing, beyond the control and BiDi set: every format character
/// (general category Cf, Unicode 16: soft hyphen, Arabic and Syriac marks, zero-width spaces
/// and joiners, invisible operators, BOM, interlinear annotation, Kaithi, Egyptian hieroglyph,
/// shorthand-format and musical controls, tag characters), plus the grapheme joiner, Mongolian
/// selectors, Hangul fillers, the blank Braille pattern, variation selectors and the object
/// replacement character. Left in, one of them splits a token so redaction misses it.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{2800}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFFC}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}'
    )
}

/// Control, BiDi and other invisible characters removed; `\n` and `\t` kept.
fn strip_invisible(text: &str) -> String {
    strip_control_and_bidi(text)
        .chars()
        .filter(|c| !is_invisible(*c))
        .collect()
}

/// Paths under `root` made relative. Only a whole path is cut: the root must start the text or
/// follow a space or punctuation, so `/other/repo/wt/x` keeps its place when the root is
/// `/repo/wt`. An empty root changes nothing.
fn relativize(text: &str, root: &str) -> String {
    let root = root.trim_end_matches(['/', '\\']);
    if root.is_empty() {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (at, _) in text.match_indices(root) {
        let after = at + root.len();
        let starts = text[..at]
            .chars()
            .next_back()
            .is_none_or(|p| p.is_whitespace() || "\"'`([{<=:,;".contains(p));
        let separated = matches!(text.as_bytes().get(after), Some(b'/' | b'\\'));
        if at >= last && starts && separated {
            out.push_str(&text[last..at]);
            last = after + 1;
        }
    }
    out.push_str(&text[last..]);
    out
}

/// Scrubs one string: worktree paths made relative, invisible characters dropped, then the
/// credential shapes and personal details (home folders, contacts). Stripping comes first so a
/// token split by an invisible character cannot pass redaction and be rejoined after it.
fn scrub(text: &str, worktree: Option<&str>) -> String {
    let relative = match worktree {
        Some(root) => relativize(text, root),
        None => text.to_owned(),
    };
    redact_personal(&redact(&strip_invisible(&relative))).into_owned()
}

fn sensitive(key: &str) -> bool {
    let clean = strip_invisible(key);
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
        let splits = [
            '\u{7}',
            '\u{0600}',
            '\u{061C}',
            '\u{06DD}',
            '\u{070F}',
            '\u{0890}',
            '\u{08E2}',
            '\u{2800}',
            '\u{FFF9}',
            '\u{FFFB}',
            '\u{FFFC}',
            '\u{110BD}',
            '\u{110CD}',
            '\u{13430}',
            '\u{1343F}',
            '\u{00AD}',
            '\u{034F}',
            '\u{115F}',
            '\u{17B4}',
            '\u{180E}',
            '\u{200B}',
            '\u{200C}',
            '\u{200D}',
            '\u{200E}',
            '\u{2028}',
            '\u{202E}',
            '\u{2060}',
            '\u{2063}',
            '\u{3164}',
            '\u{FE0F}',
            '\u{FEFF}',
            '\u{FFA0}',
            '\u{1D173}',
            '\u{E0041}',
            '\u{E0100}',
        ];
        for split in splits {
            let joined = ["gh", "p_", &body].concat();
            let hidden = format!("gh{split}p_{body}");
            let out = redact_value(json!({ "text": hidden }), None).to_string();
            assert!(!out.contains(&joined), "{out}");
            assert!(out.contains(REDACTED), "{out}");
        }
    }

    #[test]
    fn a_credential_key_split_by_an_invisible_character_is_still_one() {
        for split in [
            '\u{200B}',
            '\u{2060}',
            '\u{FEFF}',
            '\u{00AD}',
            '\u{E0020}',
            '\u{070F}',
            '\u{FFFA}',
            '\u{13431}',
            '\u{2800}',
            '\u{FFFC}',
        ] {
            let key = format!("pass{split}word");
            let out = redact_value(json!({ key.clone(): "plain-value-123" }), None);
            assert!(!out.to_string().contains("plain-value-123"), "{out}");
            assert_eq!(out["password"], REDACTED);
        }
    }

    #[test]
    fn only_whole_worktree_paths_are_cut() {
        let wt = Some("/repo/wt/");
        assert_eq!(redact_value(json!("/repo/wt/src/a.rs"), wt), "src/a.rs");
        assert_eq!(
            redact_value(json!("see \"/repo/wt/b.rs\" and (/repo/wt/c.rs)"), wt),
            "see \"b.rs\" and (c.rs)"
        );
        // Not a path under the root: elsewhere, a longer name, or the root alone.
        for kept in ["/other/repo/wt/x", "/repo/wt2/x", "/repo/wt", "x/repo/wt/y"] {
            assert_eq!(redact_value(json!(kept), wt), kept);
        }
        // An empty root (or only separators) changes nothing.
        for root in ["", "/", "\\"] {
            assert_eq!(redact_value(json!("src/a.rs"), Some(root)), "src/a.rs");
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
