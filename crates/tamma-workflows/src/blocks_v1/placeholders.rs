//! Flow text placeholder parsing and late substitution for `blocks.v1` (Tests A & G).
//!
//! Rules:
//! - WHERE a `{place}` stands is decided ONCE on the raw text as the flow wrote it, before any
//!   cleaning or filling.
//! - WHAT stands there is filled when the card is shown (e.g. `{who_checked}` after a check
//!   passes), and `safety::scan_and_clean` runs AFTER substitution.
//! - Braces that appear inside a filled value (e.g. a branch name or title containing `{x}`) or
//!   that are revealed by cleaning are NEVER re-parsed as placeholders.
//! - An unknown `{place}` that the flow itself wrote drops the sentence containing it.

use std::collections::BTreeMap;

use super::safety;
use crate::{Result, WorkflowError};

/// A single token parsed once from raw flow text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplatePart {
    Literal(String),
    Place(String),
}

/// A pre-parsed flow text template whose `{place}` positions are fixed before cleaning/filling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowTemplate {
    pub parts: Vec<TemplatePart>,
}

fn is_valid_place_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Parses `{place}` spans ONCE on raw flow text before any cleaning or filling (Tests A & G).
pub fn parse_flow_template(raw: &str) -> FlowTemplate {
    let mut parts = Vec::new();
    let mut lit = String::new();
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            if let Some(rel_end) = raw[i + 1..].find('}') {
                let candidate = &raw[i + 1..i + 1 + rel_end];
                if is_valid_place_name(candidate) {
                    if !lit.is_empty() {
                        parts.push(TemplatePart::Literal(std::mem::take(&mut lit)));
                    }
                    parts.push(TemplatePart::Place(candidate.to_owned()));
                    i += rel_end + 2;
                    continue;
                }
            }
        }
        let ch = raw[i..].chars().next().unwrap_or('\0');
        lit.push(ch);
        i += ch.len_utf8();
    }
    if !lit.is_empty() {
        parts.push(TemplatePart::Literal(lit));
    }
    FlowTemplate { parts }
}

/// Splits a template into sentence-level groups so an unknown `{place}` written by the flow drops
/// only its own sentence while preserving neighboring sentences (Test A).
/// Only treats `.` / `?` / `!` as sentence terminators when followed by whitespace or end of
/// string (or `\n`), so tokens like `v1.2` or `file.rs` are never split.
fn split_template_sentences(template: &FlowTemplate) -> Vec<Vec<TemplatePart>> {
    let mut sentences: Vec<Vec<TemplatePart>> = Vec::new();
    let mut current: Vec<TemplatePart> = Vec::new();
    for (part_idx, part) in template.parts.iter().enumerate() {
        let is_last_part = part_idx + 1 == template.parts.len();
        match part {
            TemplatePart::Place(name) => current.push(TemplatePart::Place(name.clone())),
            TemplatePart::Literal(text) => {
                let mut start = 0;
                for (idx, ch) in text.char_indices() {
                    let end = idx + ch.len_utf8();
                    let next_char = text[end..].chars().next();
                    let is_boundary = ch == '\n'
                        || (matches!(ch, '.' | '?' | '!')
                            && (next_char.is_some_and(char::is_whitespace)
                                || (next_char.is_none() && is_last_part)));
                    if is_boundary {
                        let seg = &text[start..end];
                        if !seg.is_empty() {
                            current.push(TemplatePart::Literal(seg.to_owned()));
                        }
                        sentences.push(std::mem::take(&mut current));
                        start = end;
                    }
                }
                if start < text.len() {
                    current.push(TemplatePart::Literal(text[start..].to_owned()));
                }
            }
        }
    }
    if !current.is_empty() {
        sentences.push(current);
    }
    sentences
}

/// Renders a pre-parsed [`FlowTemplate`] using live `values` at card-show time and cleans the
/// rendered result with `safety::scan_and_clean` AFTER substitution (Tests A & G).
///
/// - Any `{x}` inside a substituted value stays literal and is NEVER treated as an unknown place.
/// - Any unknown `{place}` from the raw template drops its sentence.
pub fn render_flow_template(
    template: &FlowTemplate,
    values: &BTreeMap<String, String>,
    private_values: &[String],
) -> Result<String> {
    let mut kept_sentences: Vec<String> = Vec::new();
    for sentence in split_template_sentences(template) {
        let mut has_unknown = false;
        let mut rendered = String::new();
        for part in sentence {
            match part {
                TemplatePart::Literal(s) => rendered.push_str(&s),
                TemplatePart::Place(name) => {
                    if let Some(val) = values.get(&name) {
                        rendered.push_str(val);
                    } else {
                        has_unknown = true;
                        break;
                    }
                }
            }
        }
        if !has_unknown {
            let trimmed = rendered.trim();
            if !trimmed.is_empty() {
                kept_sentences.push(trimmed.to_owned());
            }
        }
    }
    let joined = kept_sentences.join(" ");
    let cleaned = safety::scan_and_clean(&joined, private_values)
        .map_err(|e| WorkflowError::invalid(e.reason))?;
    Ok(cleaned.text)
}
