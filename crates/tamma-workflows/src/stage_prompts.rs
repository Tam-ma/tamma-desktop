//! Engine 13 (`stage_prompts`) prompt assembly for Brain-driven and local steps.
//!
//! A step's `prompt.parts` arrive in wire order (`role`, `action`, `step`). Desktop validates the
//! parts against the step's `compiled_brief` byte for byte (including any gateway watermark),
//! walks them in wire order, applies project → user → Brain text overrides ONLY on `role` and
//! `action` parts, cuts those parts at the exact line `## Standalone input and reply`, renders
//! their `{{name}}` placeholders (failing loudly with [`PROMPT_TEMPLATE_INVALID`] on malformed
//! braces), and applies `brief_fill` ONLY on the `step` part without ever running template
//! rendering over filled step text.

use serde_json::{json, Map, Value};

/// Closed receipt reason when a stage prompt is invalid or a template fails to render.
pub const PROMPT_TEMPLATE_INVALID: &str = "prompt.template_invalid";

/// Exact heading line that begins standalone-only input/reply instructions in stored prompts.
/// Everything from this line onward is cut when assembling a step prompt.
pub const STANDALONE_HEADING: &str = "## Standalone input and reply";

/// Maximum number of parts in one `prompt.parts` list.
pub const MAX_PARTS: usize = 8;
/// Maximum UTF-8 byte length of a single part's `text`.
pub const MAX_PART_BYTES: usize = 64 * 1024;
/// Maximum combined UTF-8 byte length across all parts in one `prompt`.
pub const MAX_TOTAL_BYTES: usize = 128 * 1024;

/// What an input Desktop carries in its own step contract renders as.
pub const IN_CONTRACT: &str = "(provided in Tamma's step contract below)";

/// Inputs declared in stored cells that Desktop does not populate in prompt templates.
pub const NOT_IN_CONTRACT: &[&str] = &[
    "repository",
    "branch",
    "branchName",
    "attemptNumber",
    "contextIds",
];

/// Source classification of one part in `prompt.parts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptPartKind {
    Role,
    Action,
    Step,
}

/// Borrowed wire part passed into [`assemble_stage_prompt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptPartRef<'a> {
    Role {
        role: &'a str,
        text: &'a str,
    },
    Action {
        role: &'a str,
        action: &'a str,
        text: &'a str,
    },
    Step {
        text: &'a str,
    },
}

/// Why stage prompt validation or rendering failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StagePromptError {
    #[error("invalid stage prompt: {0}")]
    Invalid(String),
    #[error("prompt `{key}` does not render: {message}")]
    TemplateInvalid { key: String, message: String },
}

impl StagePromptError {
    /// Closed receipt reason for every stage prompt failure.
    pub fn receipt_reason(&self) -> &'static str {
        PROMPT_TEMPLATE_INVALID
    }
}

/// Looks up local Tamma-owned overrides (project first, then user) for a `role` or `action`
/// prompt part. Repository files are never read.
pub trait PromptOverrideLookup {
    /// Returns the winning override raw text (project → user) if one exists for `(kind, name)`.
    ///
    /// - For `PromptPartKind::Role`, `name` is the wire role (override key `roles/<role>/_system`).
    /// - For `PromptPartKind::Action`, `name` is the action name under `wire_role` (override key
    ///   `roles/<wire_role>/<action>`).
    fn lookup_override(
        &self,
        kind: PromptPartKind,
        name: &str,
        wire_role: &str,
    ) -> Option<String>;
}

/// No local overrides: always use the Brain-supplied part text.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoOverrides;

impl PromptOverrideLookup for NoOverrides {
    fn lookup_override(
        &self,
        _kind: PromptPartKind,
        _name: &str,
        _wire_role: &str,
    ) -> Option<String> {
        None
    }
}

/// Whether `name` matches `[a-z0-9_-]{1,64}`.
pub fn is_valid_part_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Cuts a stored role or action prompt at the exact line [`STANDALONE_HEADING`].
///
/// Only a line whose content (ignoring a trailing `\r`) equals `## Standalone input and reply`
/// triggers the cut; inline mentions or deeper headings (`### ...`) are kept intact.
pub fn cut_standalone_section(text: &str) -> String {
    let mut kept = Vec::new();
    for line in text.lines() {
        if line.trim_end_matches('\r') == STANDALONE_HEADING {
            break;
        }
        kept.push(line);
    }
    kept.join("\n").trim().to_owned()
}

/// Strips optional YAML `---` front matter from a stored prompt.
pub fn strip_front_matter(raw: &str) -> &str {
    let Some(rest) = raw.strip_prefix("---") else {
        return raw;
    };
    let Some(end) = rest.find("\n---") else {
        return raw;
    };
    let after = &rest[end + 4..];
    after.strip_prefix('\n').unwrap_or(after)
}

/// Finds all `{{ name }}` spans in `template`. Fails on unterminated or malformed braces.
fn placeholder_spans(template: &str) -> Result<Vec<(std::ops::Range<usize>, &str)>, String> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(rel) = template[from..].find("{{") {
        let start = from + rel;
        let inner = start + 2;
        let close = template[inner..]
            .find("}}")
            .ok_or_else(|| "unterminated `{{` placeholder".to_owned())?;
        let name = template[inner..inner + close].trim();
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.')
        {
            return Err(format!("invalid placeholder `{{{{{name}}}}}`"));
        }
        let end = inner + close + 2;
        out.push((start..end, name));
        from = end;
    }
    Ok(out)
}

/// Neutralises `[ /name ]` block closers inside rendered template values.
pub fn neutralise_block_closers(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut last = 0;
    for (at, _) in value.match_indices('[') {
        if at < last {
            continue;
        }
        if let Some((slash, end)) = block_closer_at(value.as_bytes(), at) {
            out.push_str(&value[last..slash]);
            out.push('\\');
            out.push_str(&value[slash..end]);
            last = end;
        }
    }
    out.push_str(&value[last..]);
    out
}

fn block_closer_at(b: &[u8], at: usize) -> Option<(usize, usize)> {
    let blank = |i: usize| {
        let mut i = i;
        while matches!(b.get(i), Some(b' ' | b'\t')) {
            i += 1;
        }
        i
    };
    let slash = blank(at + 1);
    if b.get(slash) != Some(&b'/') {
        return None;
    }
    let name = blank(slash + 1);
    let mut name_end = name;
    while b
        .get(name_end)
        .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'-')
    {
        name_end += 1;
    }
    if name_end == name {
        return None;
    }
    let close = blank(name_end);
    (b.get(close) == Some(&b']')).then_some((slash, close + 1))
}

/// Renders one role or action template (front matter stripped) with Desktop's standard
/// variables. Fails loudly on malformed `{{...}}` placeholders.
pub fn render_prompt_template(raw: &str, wire_role: &str) -> Result<String, String> {
    let template = strip_front_matter(raw);
    let spans = placeholder_spans(template)?;
    let mut sent = Map::new();
    sent.insert("role".into(), json!(wire_role.replace('_', " ")));
    sent.insert(
        "conventions".into(),
        json!("Follow the repository's own conventions (AGENTS.md, CLAUDE.md and existing code)."),
    );
    for (_, name) in &spans {
        if !NOT_IN_CONTRACT.contains(name) {
            sent.entry((*name).to_owned())
                .or_insert_with(|| json!(IN_CONTRACT));
        }
    }
    let mut out = String::with_capacity(template.len());
    let mut last = 0;
    for (range, name) in spans {
        out.push_str(&template[last..range.start]);
        let val = match sent.get(name) {
            Some(Value::String(s)) => neutralise_block_closers(s),
            Some(Value::Null) | None => String::new(),
            Some(other) => neutralise_block_closers(&other.to_string()),
        };
        out.push_str(&val);
        last = range.end;
    }
    out.push_str(&template[last..]);
    Ok(out)
}

/// Validates `parts` against `compiled_brief` (exact byte-for-byte equality on the `step` part,
/// including any gateway watermark) and assembles the prompt in wire order.
///
/// - `role` and `action` parts: project override → user override → Brain part text, cut at the
///   exact line `## Standalone input and reply`, then rendered with [`render_prompt_template`].
/// - `step` part: `filled_step` (if `brief_fill` was applied to the step) or `part.text`, never
///   overridden and never passed through `render_prompt_template`.
pub fn assemble_stage_prompt(
    parts: &[PromptPartRef<'_>],
    compiled_brief: &str,
    filled_step: Option<&str>,
    default_wire_role: &str,
    overrides: &dyn PromptOverrideLookup,
) -> Result<String, StagePromptError> {
    if parts.is_empty() || parts.len() > MAX_PARTS {
        return Err(StagePromptError::Invalid(format!(
            "prompt.parts must hold 1..={MAX_PARTS} parts (got {})",
            parts.len()
        )));
    }
    let mut total_bytes: usize = 0;
    let mut step_count: usize = 0;
    for part in parts {
        match *part {
            PromptPartRef::Role { role, text } => {
                if !is_valid_part_name(role) {
                    return Err(StagePromptError::Invalid(format!(
                        "invalid prompt role name `{role}`"
                    )));
                }
                if text.is_empty() || text.len() > MAX_PART_BYTES {
                    return Err(StagePromptError::Invalid(format!(
                        "prompt part `{role}` length {} outside 1..={MAX_PART_BYTES}",
                        text.len()
                    )));
                }
                total_bytes = total_bytes.saturating_add(text.len());
            }
            PromptPartRef::Action { role, action, text } => {
                if !is_valid_part_name(role) || !is_valid_part_name(action) {
                    return Err(StagePromptError::Invalid(format!(
                        "invalid prompt action `{role}/{action}`"
                    )));
                }
                if text.is_empty() || text.len() > MAX_PART_BYTES {
                    return Err(StagePromptError::Invalid(format!(
                        "prompt part `{role}/{action}` length {} outside 1..={MAX_PART_BYTES}",
                        text.len()
                    )));
                }
                total_bytes = total_bytes.saturating_add(text.len());
            }
            PromptPartRef::Step { text } => {
                if text.is_empty() || text.len() > MAX_PART_BYTES {
                    return Err(StagePromptError::Invalid(format!(
                        "prompt step length {} outside 1..={MAX_PART_BYTES}",
                        text.len()
                    )));
                }
                total_bytes = total_bytes.saturating_add(text.len());
                step_count += 1;
                if text != compiled_brief {
                    return Err(StagePromptError::Invalid(
                        "prompt step part text does not match compiled_brief byte for byte".into(),
                    ));
                }
            }
        }
        if total_bytes > MAX_TOTAL_BYTES {
            return Err(StagePromptError::Invalid(format!(
                "prompt.parts total length exceeds {MAX_TOTAL_BYTES} bytes"
            )));
        }
    }
    if step_count != 1 {
        return Err(StagePromptError::Invalid(format!(
            "prompt.parts must contain exactly one step part (got {step_count})"
        )));
    }

    let _ = default_wire_role;
    let mut sections = Vec::with_capacity(parts.len());
    for part in parts {
        match *part {
            PromptPartRef::Role { role, text } => {
                let raw = overrides
                    .lookup_override(PromptPartKind::Role, role, role)
                    .unwrap_or_else(|| text.to_owned());
                let cut = cut_standalone_section(&raw);
                let rendered = render_prompt_template(&cut, role).map_err(|message| {
                    StagePromptError::TemplateInvalid {
                        key: format!("roles/{role}/_system"),
                        message,
                    }
                })?;
                let trimmed = rendered.trim();
                if !trimmed.is_empty() {
                    sections.push(trimmed.to_owned());
                }
            }
            PromptPartRef::Action { role, action, text } => {
                let raw = overrides
                    .lookup_override(PromptPartKind::Action, action, role)
                    .unwrap_or_else(|| text.to_owned());
                let cut = cut_standalone_section(&raw);
                let rendered = render_prompt_template(&cut, role).map_err(|message| {
                    StagePromptError::TemplateInvalid {
                        key: format!("roles/{role}/{action}"),
                        message,
                    }
                })?;
                let trimmed = rendered.trim();
                if !trimmed.is_empty() {
                    sections.push(trimmed.to_owned());
                }
            }
            PromptPartRef::Step { text } => {
                // Never run render_template over step or brief_fill text: user/stage data may
                // legitimately contain `{{...}}` braces.
                let step_text = filled_step.unwrap_or(text);
                if !step_text.trim().is_empty() {
                    sections.push(step_text.to_owned());
                }
            }
        }
    }
    Ok(sections.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct MapOverrides(HashMap<(PromptPartKind, String, String), String>);

    impl PromptOverrideLookup for MapOverrides {
        fn lookup_override(
            &self,
            kind: PromptPartKind,
            name: &str,
            wire_role: &str,
        ) -> Option<String> {
            self.0
                .get(&(kind, name.to_owned(), wire_role.to_owned()))
                .cloned()
        }
    }

    #[test]
    fn assembles_parts_in_wire_order_cuts_standalone_and_preserves_watermark() {
        let brief = "Model the threats to the sample change.\n\n<!-- tamma-wm:abc123 -->";
        let parts = [
            PromptPartRef::Role {
                role: "security",
                text: "You are a {{role}}.\n\n## Standalone input and reply\nPaste JSON here.",
            },
            PromptPartRef::Action {
                role: "security",
                action: "threat-model",
                text: "Identify threats. {{conventions}}\n\n## Standalone input and reply\nIgnore me.",
            },
            PromptPartRef::Step { text: brief },
        ];
        let out = assemble_stage_prompt(&parts, brief, None, "security", &NoOverrides).unwrap();
        assert!(out.starts_with("You are a security.\n\nIdentify threats."));
        assert!(out.ends_with(brief));
        assert!(!out.contains("Paste JSON here."));
        assert!(!out.contains("Ignore me."));
        assert!(!out.contains(STANDALONE_HEADING));
    }

    #[test]
    fn brief_mismatch_fails_closed_even_on_watermark_difference() {
        let brief = "Model the threats.\n<!-- wm:1 -->";
        let parts = [PromptPartRef::Step {
            text: "Model the threats.",
        }];
        let err = assemble_stage_prompt(&parts, brief, None, "developer", &NoOverrides)
            .unwrap_err();
        assert_eq!(err.receipt_reason(), PROMPT_TEMPLATE_INVALID);
    }

    #[test]
    fn overrides_apply_only_to_role_and_action_and_filled_step_never_renders_braces() {
        let brief = "Implement {{placeholder}} for the caller.";
        let filled = "Implement {{unclosed_from_stage_data for the caller.";
        let mut map = HashMap::new();
        map.insert(
            (
                PromptPartKind::Action,
                "implement-feature".into(),
                "developer".into(),
            ),
            "Project custom action for {{role}}.\n## Standalone input and reply\nCut this.".into(),
        );
        let overrides = MapOverrides(map);
        let parts = [
            PromptPartRef::Role {
                role: "developer",
                text: "Brain role text.",
            },
            PromptPartRef::Action {
                role: "developer",
                action: "implement-feature",
                text: "Brain action text.",
            },
            PromptPartRef::Step { text: brief },
        ];
        let out =
            assemble_stage_prompt(&parts, brief, Some(filled), "developer", &overrides).unwrap();
        assert!(out.contains("Brain role text."));
        assert!(out.contains("Project custom action for developer."));
        assert!(!out.contains("Brain action text."));
        assert!(!out.contains("Cut this."));
        assert!(out.contains(filled));
    }

    #[test]
    fn malformed_placeholder_in_role_or_action_returns_template_invalid() {
        let brief = "Do work.";
        let parts = [
            PromptPartRef::Action {
                role: "developer",
                action: "broken",
                text: "Hello {{unterminated",
            },
            PromptPartRef::Step { text: brief },
        ];
        let err = assemble_stage_prompt(&parts, brief, None, "developer", &NoOverrides)
            .unwrap_err();
        assert_eq!(err.receipt_reason(), PROMPT_TEMPLATE_INVALID);
        assert!(matches!(err, StagePromptError::TemplateInvalid { .. }));
    }
}
