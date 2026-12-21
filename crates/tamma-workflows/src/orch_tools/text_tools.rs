//! One-shot text orchestrator tools:
//! `summarize-thread`, `explain-technical`, `review-prose`, `record-decision`.

use std::fs::OpenOptions;
use std::io::Write;
use std::sync::{LazyLock, Mutex};

use serde::Deserialize;
use serde_json::{json, Value};
use tamma_core::ErrorCode;

use super::schema::{
    coded_error, enum_prop, int_prop, object_schema, safe_project_dir, str_array_prop, str_prop,
    RefusalCode,
};
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::service::{new_id, Workflows};
use crate::tools::ToolCaller;

static DECISIONS_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

const MAX_TEXT_LEN: usize = 32_000;

// ---------------------------------------------------------------------------
// Argument structs (closed: deny_unknown_fields)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SummarizeThreadArgs {
    pub messages: Vec<String>,
    #[serde(default)]
    pub max_bullets: Option<u32>,
    #[serde(default)]
    pub focus: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExplainTechnicalArgs {
    pub subject: String,
    pub content: String,
    #[serde(default)]
    pub audience: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewProseArgs {
    pub text: String,
    #[serde(default)]
    pub style: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordDecisionArgs {
    pub title: String,
    pub context: String,
    pub decision: String,
    #[serde(default)]
    pub consequences: Option<Vec<String>>,
    #[serde(default)]
    pub alternatives: Option<Vec<String>>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
}

// ---------------------------------------------------------------------------
// JSON Schemas
// ---------------------------------------------------------------------------

pub fn summarize_thread_schema() -> Value {
    object_schema(
        &[
            (
                "messages",
                str_array_prop("Ordered thread messages to summarize (1-200)."),
            ),
            (
                "max_bullets",
                int_prop(1, 20, "Maximum summary bullets (default: 5)."),
            ),
            (
                "focus",
                str_prop("Optional topic or question to focus the summary on."),
            ),
        ],
        &["messages"],
    )
}

pub fn explain_technical_schema() -> Value {
    object_schema(
        &[
            ("subject", str_prop("Short technical topic or symbol name.")),
            (
                "content",
                str_prop("Code, architecture note, or technical excerpt to explain."),
            ),
            (
                "audience",
                enum_prop(
                    &["engineer", "stakeholder", "newcomer"],
                    "Target audience level (default: engineer).",
                ),
            ),
        ],
        &["subject", "content"],
    )
}

pub fn review_prose_schema() -> Value {
    object_schema(
        &[
            (
                "text",
                str_prop("Prose document or excerpt to review (1-32000 characters)."),
            ),
            (
                "style",
                enum_prop(
                    &["technical", "concise", "release-notes", "runbook"],
                    "Target prose style profile (default: technical).",
                ),
            ),
        ],
        &["text"],
    )
}

pub fn record_decision_schema() -> Value {
    object_schema(
        &[
            ("title", str_prop("Decision title (1-256 characters).")),
            ("context", str_prop("Problem context and constraints.")),
            ("decision", str_prop("The chosen decision.")),
            (
                "consequences",
                str_array_prop("Optional expected consequences or trade-offs."),
            ),
            (
                "alternatives",
                str_array_prop("Optional alternatives considered."),
            ),
            ("tags", str_array_prop("Optional tags for indexing.")),
        ],
        &["title", "context", "decision"],
    )
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

pub fn validate_summarize_thread(args: SummarizeThreadArgs) -> Result<SummarizeThreadArgs> {
    if args.messages.is_empty() || args.messages.len() > 200 {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            "`messages` must contain 1-200 items",
        ));
    }
    if let Some(b) = args.max_bullets {
        if !(1..=20).contains(&b) {
            return Err(coded_error(
                RefusalCode::InvalidArguments,
                ErrorCode::InvalidParams,
                "`max_bullets` must be 1-20",
            ));
        }
    }
    Ok(args)
}

pub fn validate_explain_technical(args: ExplainTechnicalArgs) -> Result<ExplainTechnicalArgs> {
    if args.subject.trim().is_empty() || args.subject.chars().count() > 256 {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            "`subject` must be 1-256 characters",
        ));
    }
    if args.content.trim().is_empty() || args.content.chars().count() > MAX_TEXT_LEN {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            format!("`content` must be 1-{MAX_TEXT_LEN} characters"),
        ));
    }
    if let Some(a) = args.audience.as_deref().map(str::trim) {
        if !matches!(a, "" | "engineer" | "stakeholder" | "newcomer") {
            return Err(coded_error(
                RefusalCode::InvalidArguments,
                ErrorCode::InvalidParams,
                "`audience` must be engineer, stakeholder, or newcomer",
            ));
        }
    }
    Ok(args)
}

pub fn validate_review_prose(args: ReviewProseArgs) -> Result<ReviewProseArgs> {
    if args.text.trim().is_empty() || args.text.chars().count() > MAX_TEXT_LEN {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            format!("`text` must be 1-{MAX_TEXT_LEN} characters"),
        ));
    }
    if let Some(s) = args.style.as_deref().map(str::trim) {
        if !matches!(
            s,
            "" | "technical" | "concise" | "release-notes" | "runbook"
        ) {
            return Err(coded_error(
                RefusalCode::InvalidArguments,
                ErrorCode::InvalidParams,
                "`style` must be technical, concise, release-notes, or runbook",
            ));
        }
    }
    Ok(args)
}

pub fn validate_record_decision(args: RecordDecisionArgs) -> Result<RecordDecisionArgs> {
    if args.title.trim().is_empty() || args.title.chars().count() > 256 {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            "`title` must be 1-256 characters",
        ));
    }
    if args.context.trim().is_empty() || args.context.chars().count() > MAX_TEXT_LEN {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            format!("`context` must be 1-{MAX_TEXT_LEN} characters"),
        ));
    }
    if args.decision.trim().is_empty() || args.decision.chars().count() > MAX_TEXT_LEN {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            format!("`decision` must be 1-{MAX_TEXT_LEN} characters"),
        ));
    }
    Ok(args)
}

// ---------------------------------------------------------------------------
// Implementations
// ---------------------------------------------------------------------------

pub fn run_summarize_thread(args: SummarizeThreadArgs) -> Value {
    let max_bullets = args.max_bullets.unwrap_or(5) as usize;
    let focus_lower = args
        .focus
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let mut prioritized: Vec<String> = Vec::new();
    let mut rest: Vec<String> = Vec::new();
    for msg in &args.messages {
        let clean = tamma_core::redact::sanitize(msg.trim(), 240);
        if clean.is_empty() {
            continue;
        }
        if let Some(f) = &focus_lower {
            if clean.to_ascii_lowercase().contains(f) {
                prioritized.push(clean);
                continue;
            }
        }
        rest.push(clean);
    }
    let bullets: Vec<String> = prioritized
        .into_iter()
        .chain(rest)
        .take(max_bullets)
        .collect();
    json!({
        "message_count": args.messages.len(),
        "focus": args.focus,
        "bullets": bullets,
    })
}

pub fn run_explain_technical(args: ExplainTechnicalArgs) -> Value {
    let audience = args
        .audience
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("engineer");
    let lines: Vec<&str> = args
        .content
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let key_points: Vec<String> = lines
        .iter()
        .take(8)
        .map(|l| tamma_core::redact::sanitize(l, 200))
        .collect();
    json!({
        "subject": tamma_core::redact::sanitize(args.subject.trim(), 256),
        "audience": audience,
        "line_count": lines.len(),
        "key_points": key_points,
    })
}

pub fn run_review_prose(args: ReviewProseArgs) -> Value {
    let style = args
        .style
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("technical");
    let text = args.text.trim();
    let words: Vec<&str> = text.split_whitespace().collect();
    let sentences: Vec<&str> = text
        .split(['.', '!', '?'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let mut findings = Vec::new();

    for (idx, sent) in sentences.iter().enumerate() {
        let wc = sent.split_whitespace().count();
        if wc > 35 {
            findings.push(json!({
                "kind": "long_sentence",
                "sentence_index": idx,
                "word_count": wc,
                "suggestion": "Split sentences over 35 words for clearer technical reading.",
            }));
        }
    }
    for marker in ["TODO", "TBD", "FIXME", "WIP"] {
        if text.contains(marker) {
            findings.push(json!({
                "kind": "unresolved_placeholder",
                "marker": marker,
                "suggestion": format!("Replace `{marker}` placeholder before publishing."),
            }));
        }
    }
    for pair in words.windows(2) {
        if pair[0].eq_ignore_ascii_case(pair[1]) && pair[0].chars().all(char::is_alphabetic) {
            findings.push(json!({
                "kind": "duplicate_word",
                "word": pair[0],
                "suggestion": format!("Remove repeated word `{}`.", pair[0]),
            }));
        }
    }
    json!({
        "style": style,
        "stats": {
            "words": words.len(),
            "sentences": sentences.len(),
        },
        "findings": findings,
    })
}

pub fn run_record_decision(
    wf: &Workflows,
    caller: &ToolCaller,
    args: RecordDecisionArgs,
) -> Result<Value> {
    let project_id = caller.project_id();
    let root = wf
        .config()
        .state_root
        .as_deref()
        .unwrap_or(&wf.config().dir);
    let path = safe_project_dir(root, project_id)?.join("decisions.jsonl");
    let decision_id = format!("dec-{}", new_id());
    let record = json!({
        "decision_id": decision_id,
        "project_id": project_id,
        "title": tamma_core::redact::sanitize(args.title.trim(), 256),
        "context": tamma_core::redact::sanitize(args.context.trim(), MAX_TEXT_LEN),
        "decision": tamma_core::redact::sanitize(args.decision.trim(), MAX_TEXT_LEN),
        "consequences": args.consequences.unwrap_or_default(),
        "alternatives": args.alternatives.unwrap_or_default(),
        "tags": args.tags.unwrap_or_default(),
        "recorded_by": caller.principal(),
        "recorded_at": wf.now(),
    });
    let mut line = serde_json::to_string(&record)?;
    line.push('\n');
    {
        let _guard = DECISIONS_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                WorkflowError::coded(
                    ErrorCode::Internal,
                    RefusalCode::IoError.as_str(),
                    format!("failed to create project decisions directory: {e}"),
                )
            })?;
        }
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| {
                WorkflowError::coded(
                    ErrorCode::Internal,
                    RefusalCode::IoError.as_str(),
                    format!("failed to open decisions store: {e}"),
                )
            })?;
        f.write_all(line.as_bytes()).map_err(|e| {
            WorkflowError::coded(
                ErrorCode::Internal,
                RefusalCode::IoError.as_str(),
                format!("failed to append decision record: {e}"),
            )
        })?;
        let _ = f.sync_data();
    }
    wf.tx(|tx| {
        ev(
            "ORC.DECISION.RECORDED",
            json!({
                "projectId": project_id,
                "decisionId": record["decision_id"],
            }),
        )
        .tag("projectId", project_id)
        .emit(tx)
    })?;
    Ok(record)
}
