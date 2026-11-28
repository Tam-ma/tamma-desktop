//! Deterministic document rendering for publication (D8-4 / bidirectional publishing).
//!
//! The publication source is always an *accepted* local revision: either a typed D4 document
//! in the `accepted` state, or a file at a commit reachable from the repository's accepted
//! branch. The renderer is a pure function of that source, so equal revisions render to equal
//! bytes and echo detection can compare digests. Every rendering carries a provenance marker
//! (document id, type, schema version, revision hash, operation id) which also lets a lost
//! create response be recovered by finding the marker remotely instead of creating twice.

use serde_json::Value;
use sha2::{Digest, Sha256};

/// The canonical publication source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// Stable key of the source (`doc:<lineage>` or `repo:<repo_id>:<path>`).
    pub key: String,
    pub document_id: String,
    pub document_type: String,
    pub schema_version: u32,
    /// The accepted revision (document revision hash or commit OID).
    pub revision: String,
    pub title: String,
    /// Markdown body (already rendered for repository files).
    pub markdown: String,
    /// Repository permalink, when the source is a repository file.
    pub permalink: Option<String>,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Normalizes remote/local Markdown before hashing (line endings, trailing whitespace).
pub fn normalize(body: &str) -> String {
    let mut out: Vec<&str> = body.lines().map(str::trim_end).collect();
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    out.join("\n")
}

pub fn body_digest(body: &str) -> String {
    sha256_hex(normalize(body).as_bytes())
}

const MARKER_PREFIX: &str = "<!-- tamma:publication ";

/// Renders the publishable Markdown.
pub fn render(source: &Source, op_id: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "{MARKER_PREFIX}document_id={} type={} schema={} revision={} op={} -->\n\n",
        source.document_id, source.document_type, source.schema_version, source.revision, op_id
    ));
    out.push_str(source.markdown.trim_end());
    out.push_str("\n\n---\n");
    match &source.permalink {
        Some(p) => out.push_str(&format!(
            "_Published by Tamma from accepted revision `{}` ([source]({p}))._\n",
            short(&source.revision)
        )),
        None => out.push_str(&format!(
            "_Published by Tamma from accepted revision `{}`._\n",
            short(&source.revision)
        )),
    }
    out
}

fn short(rev: &str) -> &str {
    rev.get(..12).unwrap_or(rev)
}

/// A provenance field (`document_id`, `revision`, `op`, …) embedded in a rendered body.
pub fn marker_field(body: &str, field: &str) -> Option<String> {
    let line = body.lines().find(|l| l.starts_with(MARKER_PREFIX))?;
    let prefix = format!("{field}=");
    line.split_whitespace()
        .find_map(|t| t.strip_prefix(prefix.as_str()))
        .map(str::to_owned)
}

/// The operation id embedded in a rendered body, if any.
pub fn marker_op(body: &str) -> Option<String> {
    marker_field(body, "op")
}

/// Renders a typed document body (JSON) as Markdown: string fields verbatim, lists as
/// bullets, nested objects as fenced JSON — key order is the canonical (sorted) order.
pub fn render_typed(body: &Value) -> String {
    let mut out = String::new();
    if let Some(obj) = body.as_object() {
        for (k, v) in obj {
            out.push_str(&format!("## {}\n\n", humanize(k)));
            match v {
                Value::String(s) => out.push_str(s),
                Value::Array(items) => {
                    for item in items {
                        match item {
                            Value::String(s) => out.push_str(&format!("- {s}\n")),
                            other => out.push_str(&format!(
                                "- `{}`\n",
                                serde_json::to_string(other).unwrap_or_default()
                            )),
                        }
                    }
                }
                Value::Object(_) => out.push_str(&format!(
                    "```json\n{}\n```",
                    serde_json::to_string_pretty(v).unwrap_or_default()
                )),
                other => out.push_str(&other.to_string()),
            }
            out.push_str("\n\n");
        }
    } else {
        out.push_str(&body.to_string());
    }
    out
}

fn humanize(key: &str) -> String {
    let spaced = key.replace(['_', '-'], " ");
    let mut c = spaced.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn src() -> Source {
        Source {
            key: "repo:r:docs/design.md".into(),
            document_id: "docs/design.md".into(),
            document_type: "design".into(),
            schema_version: 1,
            revision: "0123456789abcdef0123".into(),
            title: "Design".into(),
            markdown: "# Design\n\nBody\n".into(),
            permalink: None,
        }
    }

    #[test]
    fn rendering_is_deterministic_and_marked() {
        let a = render(&src(), "op-1");
        assert_eq!(a, render(&src(), "op-1"));
        assert_eq!(marker_op(&a).as_deref(), Some("op-1"));
        assert_eq!(body_digest("a\r\nb  \n\n"), body_digest("a\nb"));
    }

    #[test]
    fn typed_bodies_render_in_canonical_order() {
        let md = render_typed(&json!({"summary": "S", "risks": ["r1"], "detail": {"x": 1}}));
        let d = md.find("## Detail").unwrap();
        let r = md.find("## Risks").unwrap();
        let s = md.find("## Summary").unwrap();
        assert!(d < r && r < s);
    }
}
