//! Unified JSON + files step results (Option B).
//!
//! Every model step returns one JSON object:
//! ```json
//! {
//!   "status": "done" | "needs_revision" | "blocked" | "failed",
//!   "summary": "short plain summary",
//!   "data": { ... },
//!   "files": [{ "name": "...", "path": "...", "content": "..." }]
//! }
//! ```
//!
//! - **Read-only steps** may return inline `files[].content`; Desktop writes each file under
//!   `<scratch_dir>/steps/<stage_id>/<attempt>/<safe_name>` (capped loudly at [`MAX_FILE_BYTES`]
//!   = 10 MiB) and replaces `content` with the written `path`.
//! - **Writable steps** return `files[].path`; Desktop canonicalizes each path and verifies it
//!   sits inside `worktree` or `scratch_dir`, exists as a regular file, and fits within 10 MiB.
//! - **No silent 64 KiB cut**: full canonical JSON is preserved. When serialized JSON exceeds
//!   [`MAX_INLINE_JSON_BYTES`] (64 KiB), Desktop writes the complete JSON to
//!   `<scratch_dir>/steps/<stage_id>/<attempt>/result.json` and records its path alongside the
//!   metadata so later stages can read the complete untruncated output.
//! - **HTTP API readers without file tools**: [`format_step_result_for_reader`] pastes referenced
//!   file contents inline when the reader cannot open local files directly.

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Loud per-file and total inline-content cap (10 MiB).
pub const MAX_FILE_BYTES: usize = 10 * 1024 * 1024;
/// Inline JSON threshold before spilling the complete JSON to `result.json` on disk (64 KiB).
pub const MAX_INLINE_JSON_BYTES: usize = 64 * 1024;
/// Maximum number of files a single step result may declare.
pub const MAX_STEP_FILES: usize = 64;

/// Closed status vocabulary of a unified step result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepResultStatus {
    Done,
    NeedsRevision,
    Blocked,
    Failed,
}

impl StepResultStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            StepResultStatus::Done => "done",
            StepResultStatus::NeedsRevision => "needs_revision",
            StepResultStatus::Blocked => "blocked",
            StepResultStatus::Failed => "failed",
        }
    }
}

/// Raw file entry parsed directly from a model reply before path validation / materialization.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct RawStepFile {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    content: Option<String>,
}

/// Normalized file reference kept in a [`StepResult`] after materialization and path validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepResultFile {
    pub name: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
}

/// Normalized unified JSON+files result of a completed step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepResult {
    pub status: StepResultStatus,
    pub summary: String,
    #[serde(default)]
    pub data: Map<String, Value>,
    #[serde(default)]
    pub files: Vec<StepResultFile>,
    /// Populated when the full canonical JSON exceeded [`MAX_INLINE_JSON_BYTES`] and was persisted
    /// untruncated to `<scratch_dir>/steps/<stage_id>/<attempt>/result.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_json_path: Option<String>,
    /// The reply's other top-level fields, as it gave them, for a step whose flow declares fields
    /// of its own ([`MaterializeContext::keep_extra`]): later steps read them from the saved
    /// result.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The top-level fields of the saved result that are this module's own.
pub const OWN_FIELDS: [&str; 6] = [
    "status",
    "summary",
    "data",
    "files",
    "full_json_path",
    "data_omitted_inline",
];

impl StepResult {
    /// Canonical `data.approved` boolean when present.
    pub fn approved(&self) -> Option<bool> {
        self.data.get("approved").and_then(Value::as_bool)
    }

    /// Canonical `data.issues` list (empty when absent or not an array).
    pub fn issues(&self) -> Vec<Value> {
        self.data
            .get("issues")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }

    /// Canonical `data.targets` string list.
    pub fn targets(&self) -> Vec<String> {
        self.data
            .get("targets")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| match v {
                        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
                        Value::Null => None,
                        other => Some(other.to_string()),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Canonical `data.open_questions` list (strings or objects with a `question`/`text` field).
    pub fn open_questions(&self) -> Vec<String> {
        self.data
            .get("open_questions")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| {
                        v.as_str()
                            .or_else(|| v.get("question").and_then(Value::as_str))
                            .or_else(|| v.get("text").and_then(Value::as_str))
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Serializes this step result without silent truncation. If the full JSON exceeds
    /// [`MAX_INLINE_JSON_BYTES`], writes the complete JSON to
    /// `<scratch_dir>/steps/<stage_id>/<attempt>/result.json` and returns a compact pointer JSON
    /// carrying `status`, `summary`, `files`, and `full_json_path`.
    pub fn serialize_preserving_full(
        &mut self,
        scratch_dir: &Path,
        stage_id: &str,
        attempt: u32,
    ) -> Result<String, StepResultError> {
        let full = serde_json::to_string(self)
            .map_err(|e| StepResultError::Io(format!("serialize step result: {e}")))?;
        if full.len() <= MAX_INLINE_JSON_BYTES {
            // A corrected reply replaces the earlier one, and its file with it.
            remove_full_json(scratch_dir, stage_id, attempt)
                .map_err(|e| StepResultError::Io(format!("remove result.json: {e}")))?;
            return Ok(full);
        }
        let dir = step_artifact_dir(scratch_dir, stage_id, attempt)?;
        std::fs::create_dir_all(&dir)
            .map_err(|e| StepResultError::Io(format!("create step result dir: {e}")))?;
        let path = dir.join("result.json");
        std::fs::write(&path, full.as_bytes())
            .map_err(|e| StepResultError::Io(format!("write result.json: {e}")))?;
        let path_str = path.to_string_lossy().into_owned();
        self.full_json_path = Some(path_str.clone());
        let pointer = serde_json::json!({
            "status": self.status,
            "summary": self.summary,
            "files": self.files,
            "full_json_path": path_str,
            "data_omitted_inline": true,
        });
        serde_json::to_string(&pointer)
            .map_err(|e| StepResultError::Io(format!("serialize pointer result: {e}")))
    }

    /// Formats this step result for a downstream stage.
    ///
    /// - When `reader_has_file_tools` is `true`, returns the JSON (or loads `full_json_path` if
    ///   present and within `max_inline_bytes`, otherwise names `full_json_path` and file paths).
    /// - When `reader_has_file_tools` is `false` (e.g. an HTTP API model without file tools),
    ///   also reads each file in `self.files` (and `full_json_path` if needed) and pastes the
    ///   text inline so the reader has the complete data.
    pub fn format_for_reader(
        &self,
        reader_has_file_tools: bool,
        max_inline_bytes: usize,
    ) -> String {
        let mut out = if let Some(full_path) = &self.full_json_path {
            if !reader_has_file_tools {
                std::fs::read_to_string(full_path)
                    .unwrap_or_else(|_| serde_json::to_string_pretty(self).unwrap_or_default())
            } else {
                serde_json::to_string_pretty(self).unwrap_or_default()
            }
        } else {
            serde_json::to_string_pretty(self).unwrap_or_default()
        };

        if !reader_has_file_tools && !self.files.is_empty() {
            let mut pasted_bytes = out.len();
            for f in &self.files {
                if pasted_bytes >= max_inline_bytes {
                    out.push_str(&format!(
                        "\n\n[File `{}` at `{}` omitted: inline paste limit reached]",
                        f.name, f.path
                    ));
                    continue;
                }
                match std::fs::read(&f.path) {
                    Ok(bytes) => {
                        let remaining = max_inline_bytes.saturating_sub(pasted_bytes);
                        let body = match std::str::from_utf8(&bytes) {
                            Ok(text) => {
                                if text.len() <= remaining {
                                    text.to_owned()
                                } else {
                                    let mut end = remaining;
                                    while !text.is_char_boundary(end) {
                                        end -= 1;
                                    }
                                    format!("{}\n…[remaining bytes in {}]", &text[..end], f.path)
                                }
                            }
                            Err(_) => {
                                format!("[Binary file ({} bytes) at {}]", bytes.len(), f.path)
                            }
                        };
                        pasted_bytes = pasted_bytes.saturating_add(body.len());
                        out.push_str(&format!("\n\n### File: {}\n```\n{}\n```", f.name, body));
                    }
                    Err(e) => {
                        out.push_str(&format!(
                            "\n\n### File: {}\n[Unreadable at `{}`: {}]",
                            f.name, f.path, e
                        ));
                    }
                }
            }
        }
        out
    }
}

/// Errors returned when parsing or materializing a model step's JSON+files reply.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StepResultError {
    #[error("reply did not contain a valid JSON object: {0}")]
    InvalidJson(String),
    #[error("missing required field `{0}`")]
    MissingField(&'static str),
    #[error("invalid field `{field}`: {reason}")]
    InvalidField { field: &'static str, reason: String },
    #[error("file `{name}` exceeds the 10 MiB limit ({bytes} bytes)")]
    FileTooLarge { name: String, bytes: u64 },
    #[error("invalid file path `{path}`: {reason}")]
    InvalidFilePath { path: String, reason: String },
    #[error("I/O error while saving step result: {0}")]
    Io(String),
}

impl StepResultError {
    /// Builds a single-retry repair instruction for the model naming the exact problem.
    pub fn repair_prompt(&self) -> String {
        format!(
            "Your previous reply could not be accepted as a valid step result ({self}).\n\
             Reply with ONLY one valid JSON object matching:\n\
             {{\"status\": \"done\" | \"needs_revision\" | \"blocked\" | \"failed\", \
             \"summary\": \"short plain summary\", \"data\": {{}}, \"files\": []}}\n\
             Every required field (`status` and non-empty `summary`) must be present and valid."
        )
    }
}

/// Context needed to validate and materialize `files[]` from a step reply.
#[derive(Debug, Clone, Copy)]
pub struct MaterializeContext<'a> {
    pub read_only: bool,
    pub scratch_dir: &'a Path,
    pub worktree: Option<&'a Path>,
    pub stage_id: &'a str,
    pub attempt: u32,
    /// Whether the step's flow declares fields of its own (`output.report`, `output.local`): the
    /// saved result then keeps the reply's other top-level fields too.
    pub keep_extra: bool,
}

/// Extracts the JSON object from `raw`, tolerating prose before/after a fenced JSON block or a
/// balanced `{ ... }` object.
pub fn extract_json_object(raw: &str) -> Result<Value, StepResultError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(StepResultError::InvalidJson("empty reply".into()));
    }
    // 1. Direct JSON object.
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        if v.is_object() {
            return Ok(v);
        }
        return Err(StepResultError::InvalidJson(
            "top-level JSON value must be an object".into(),
        ));
    }
    // 2. Fenced ```json ... ``` or ``` ... ``` block (preferring the last valid JSON object).
    let mut fenced_candidate: Option<Value> = None;
    let mut scan = trimmed;
    while let Some(open) = scan.find("```") {
        let after = &scan[open + 3..];
        let after_lang = match after.find('\n') {
            Some(nl) => &after[nl + 1..],
            None => break,
        };
        let Some(close) = after_lang.find("```") else {
            break;
        };
        let block = after_lang[..close].trim();
        if let Ok(v) = serde_json::from_str::<Value>(block) {
            if v.is_object() {
                fenced_candidate = Some(v);
            }
        }
        scan = &after_lang[close + 3..];
    }
    if let Some(v) = fenced_candidate {
        return Ok(v);
    }
    // 3. Prose surrounding a balanced `{ ... }` JSON object: scan for valid JSON object slices.
    let bytes = trimmed.as_bytes();
    let mut last_valid: Option<Value> = None;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            let mut de = serde_json::Deserializer::from_str(&trimmed[i..]).into_iter::<Value>();
            if let Some(Ok(v)) = de.next() {
                if v.is_object() {
                    let consumed = de.byte_offset();
                    last_valid = Some(v);
                    i += consumed.max(1);
                    continue;
                }
            }
        }
        i += 1;
    }
    last_valid.ok_or_else(|| {
        StepResultError::InvalidJson("no parseable JSON object found in reply".into())
    })
}

/// Parses, validates, and materializes a model reply into a canonical [`StepResult`].
pub fn parse_and_materialize(
    raw: &str,
    ctx: &MaterializeContext<'_>,
) -> Result<StepResult, StepResultError> {
    let val = extract_json_object(raw)?;
    let obj = val
        .as_object()
        .ok_or_else(|| StepResultError::InvalidJson("expected JSON object".into()))?;

    let status_val = obj
        .get("status")
        .ok_or(StepResultError::MissingField("status"))?;
    let status: StepResultStatus =
        serde_json::from_value(status_val.clone()).map_err(|_| StepResultError::InvalidField {
            field: "status",
            reason: "expected one of `done`, `needs_revision`, `blocked`, `failed`".into(),
        })?;

    let summary = obj
        .get("summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .ok_or(StepResultError::MissingField("summary"))?;
    if summary.is_empty() {
        return Err(StepResultError::InvalidField {
            field: "summary",
            reason: "must be a non-empty string".into(),
        });
    }

    let data = match obj.get("data") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        Some(_) => {
            return Err(StepResultError::InvalidField {
                field: "data",
                reason: "must be a JSON object".into(),
            })
        }
    };

    let raw_files: Vec<RawStepFile> = match obj.get("files") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => {
            if arr.len() > MAX_STEP_FILES {
                return Err(StepResultError::InvalidField {
                    field: "files",
                    reason: format!("at most {MAX_STEP_FILES} files allowed"),
                });
            }
            let mut parsed = Vec::with_capacity(arr.len());
            for item in arr {
                let f: RawStepFile = serde_json::from_value(item.clone()).map_err(|e| {
                    StepResultError::InvalidField {
                        field: "files",
                        reason: e.to_string(),
                    }
                })?;
                parsed.push(f);
            }
            parsed
        }
        Some(_) => {
            return Err(StepResultError::InvalidField {
                field: "files",
                reason: "must be a JSON array".into(),
            })
        }
    };

    let mut files = Vec::with_capacity(raw_files.len());
    let mut total_inline_bytes: usize = 0;

    for (idx, rf) in raw_files.into_iter().enumerate() {
        if ctx.read_only {
            // Read-only steps provide inline `content`; Desktop writes under scratch and replaces
            // `content` with the written `path`. If `path` is supplied without `content`, it must
            // already exist inside `scratch_dir` (never outside).
            if let Some(content) = rf.content {
                let rel_name = sanitize_rel_file_name(
                    rf.name
                        .as_deref()
                        .or(rf.path.as_deref())
                        .unwrap_or(&format!("file-{idx}.txt")),
                )?;
                let len = content.len();
                total_inline_bytes = total_inline_bytes.saturating_add(len);
                if len > MAX_FILE_BYTES || total_inline_bytes > MAX_FILE_BYTES {
                    return Err(StepResultError::FileTooLarge {
                        name: rel_name.to_string_lossy().into_owned(),
                        bytes: len.max(total_inline_bytes) as u64,
                    });
                }
                let base_dir = step_artifact_dir(ctx.scratch_dir, ctx.stage_id, ctx.attempt)?;
                let dest = base_dir.join(&rel_name);
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| StepResultError::Io(format!("create file parent dir: {e}")))?;
                }
                std::fs::write(&dest, content.as_bytes())
                    .map_err(|e| StepResultError::Io(format!("write step file: {e}")))?;
                let canon = std::fs::canonicalize(&dest)
                    .map_err(|e| StepResultError::Io(format!("canonicalize written file: {e}")))?;
                files.push(StepResultFile {
                    name: rel_name.to_string_lossy().into_owned(),
                    path: canon.to_string_lossy().into_owned(),
                    bytes: Some(len as u64),
                });
            } else if let Some(path_str) = rf.path {
                let canon = verify_existing_file_in_roots(
                    &path_str,
                    ctx.scratch_dir,
                    None,
                    &mut Vec::new(),
                )?;
                let meta = std::fs::metadata(&canon)
                    .map_err(|e| StepResultError::Io(format!("stat step file: {e}")))?;
                if meta.len() > MAX_FILE_BYTES as u64 {
                    return Err(StepResultError::FileTooLarge {
                        name: path_str,
                        bytes: meta.len(),
                    });
                }
                let name = rf.name.unwrap_or_else(|| {
                    canon
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| format!("file-{idx}"))
                });
                files.push(StepResultFile {
                    name,
                    path: canon.to_string_lossy().into_owned(),
                    bytes: Some(meta.len()),
                });
            } else {
                return Err(StepResultError::InvalidField {
                    field: "files",
                    reason: "read-only step file entry must provide `content`".into(),
                });
            }
        } else if let Some(path_str) = rf.path {
            let mut roots = Vec::new();
            let canon = verify_existing_file_in_roots(
                &path_str,
                ctx.scratch_dir,
                ctx.worktree,
                &mut roots,
            )?;
            let meta = std::fs::metadata(&canon)
                .map_err(|e| StepResultError::Io(format!("stat step file: {e}")))?;
            if meta.len() > MAX_FILE_BYTES as u64 {
                return Err(StepResultError::FileTooLarge {
                    name: path_str,
                    bytes: meta.len(),
                });
            }
            let name = rf.name.unwrap_or_else(|| {
                canon
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| format!("file-{idx}"))
            });
            files.push(StepResultFile {
                name,
                path: canon.to_string_lossy().into_owned(),
                bytes: Some(meta.len()),
            });
        } else if let Some(content) = rf.content {
            let rel_name =
                sanitize_rel_file_name(rf.name.as_deref().unwrap_or(&format!("file-{idx}.txt")))?;
            let len = content.len();
            total_inline_bytes = total_inline_bytes.saturating_add(len);
            if len > MAX_FILE_BYTES || total_inline_bytes > MAX_FILE_BYTES {
                return Err(StepResultError::FileTooLarge {
                    name: rel_name.to_string_lossy().into_owned(),
                    bytes: len.max(total_inline_bytes) as u64,
                });
            }
            let base_dir = step_artifact_dir(ctx.scratch_dir, ctx.stage_id, ctx.attempt)?;
            let dest = base_dir.join(&rel_name);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| StepResultError::Io(format!("create file parent dir: {e}")))?;
            }
            std::fs::write(&dest, content.as_bytes())
                .map_err(|e| StepResultError::Io(format!("write step file: {e}")))?;
            let canon = std::fs::canonicalize(&dest)
                .map_err(|e| StepResultError::Io(format!("canonicalize written file: {e}")))?;
            files.push(StepResultFile {
                name: rel_name.to_string_lossy().into_owned(),
                path: canon.to_string_lossy().into_owned(),
                bytes: Some(len as u64),
            });
        } else {
            return Err(StepResultError::InvalidField {
                field: "files",
                reason: "file entry must provide `path` or `content`".into(),
            });
        }
    }

    let extra = obj
        .iter()
        .filter(|(name, _)| ctx.keep_extra && !OWN_FIELDS.contains(&name.as_str()))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();

    Ok(StepResult {
        status,
        summary: summary.to_owned(),
        data,
        files,
        full_json_path: None,
        extra,
    })
}

/// Removes the file of a full result this step saved earlier, when there is one.
pub(crate) fn remove_full_json(
    scratch_dir: &Path,
    stage_id: &str,
    attempt: u32,
) -> std::io::Result<()> {
    let Ok(dir) = step_artifact_dir(scratch_dir, stage_id, attempt) else {
        return Ok(());
    };
    match std::fs::remove_file(dir.join("result.json")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn step_artifact_dir(
    scratch_dir: &Path,
    stage_id: &str,
    attempt: u32,
) -> Result<PathBuf, StepResultError> {
    let safe_stage: String = stage_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if safe_stage.is_empty() || safe_stage == "." || safe_stage == ".." {
        return Err(StepResultError::InvalidFilePath {
            path: stage_id.to_owned(),
            reason: "invalid stage id for artifact path".into(),
        });
    }
    Ok(scratch_dir
        .join("steps")
        .join(safe_stage)
        .join(attempt.to_string()))
}

fn sanitize_rel_file_name(raw: &str) -> Result<PathBuf, StepResultError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(StepResultError::InvalidFilePath {
            path: raw.to_owned(),
            reason: "empty or contains NUL byte".into(),
        });
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        return Err(StepResultError::InvalidFilePath {
            path: raw.to_owned(),
            reason: "inline file name must be relative".into(),
        });
    }
    let mut clean = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(StepResultError::InvalidFilePath {
                    path: raw.to_owned(),
                    reason: "path traversal is not allowed".into(),
                });
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(StepResultError::InvalidFilePath {
            path: raw.to_owned(),
            reason: "no filename component".into(),
        });
    }
    Ok(clean)
}

fn verify_existing_file_in_roots(
    raw_path: &str,
    scratch_dir: &Path,
    worktree: Option<&Path>,
    allowed_roots: &mut Vec<PathBuf>,
) -> Result<PathBuf, StepResultError> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(StepResultError::InvalidFilePath {
            path: raw_path.to_owned(),
            reason: "empty or contains NUL byte".into(),
        });
    }
    if let Ok(c) = std::fs::canonicalize(scratch_dir) {
        allowed_roots.push(c);
    }
    if let Some(wt) = worktree {
        if let Ok(c) = std::fs::canonicalize(wt) {
            allowed_roots.push(c);
        }
    }
    if allowed_roots.is_empty() {
        return Err(StepResultError::InvalidFilePath {
            path: raw_path.to_owned(),
            reason: "no valid workspace or scratch root exists".into(),
        });
    }
    let candidate_path = Path::new(trimmed);
    let candidates: Vec<PathBuf> = if candidate_path.is_absolute() {
        vec![candidate_path.to_path_buf()]
    } else {
        let mut c = Vec::new();
        if let Some(wt) = worktree {
            c.push(wt.join(candidate_path));
        }
        c.push(scratch_dir.join(candidate_path));
        c
    };
    for cand in candidates {
        if let Ok(canon) = std::fs::canonicalize(&cand) {
            let inside = allowed_roots.iter().any(|root| canon.starts_with(root));
            if !inside {
                return Err(StepResultError::InvalidFilePath {
                    path: raw_path.to_owned(),
                    reason: "path resolves outside the worktree and scratch directory".into(),
                });
            }
            if !canon.is_file() {
                return Err(StepResultError::InvalidFilePath {
                    path: raw_path.to_owned(),
                    reason: "path is not a regular file".into(),
                });
            }
            return Ok(canon);
        }
    }
    Err(StepResultError::InvalidFilePath {
        path: raw_path.to_owned(),
        reason: "file does not exist inside worktree or scratch directory".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_json_surrounded_by_prose() {
        let dir = tempfile::tempdir().unwrap();
        let raw = "Sure, here is the result:\n{\"status\":\"done\",\"summary\":\"Checked diff\",\"data\":{\"approved\":true,\"issues\":[]},\"files\":[]}\nHope that helps!";
        let res = parse_and_materialize(
            raw,
            &MaterializeContext {
                read_only: true,
                scratch_dir: dir.path(),
                worktree: None,
                stage_id: "review",
                attempt: 1,
                keep_extra: false,
            },
        )
        .unwrap();
        assert_eq!(res.status, StepResultStatus::Done);
        assert_eq!(res.approved(), Some(true));
        assert!(res.issues().is_empty());
    }

    #[test]
    fn a_flows_own_top_level_fields_stay_in_the_saved_result() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = MaterializeContext {
            read_only: true,
            scratch_dir: dir.path(),
            worktree: None,
            stage_id: "plan",
            attempt: 1,
            keep_extra: true,
        };
        let raw = r#"{"status": "done", "summary": "Planned", "for_approval": "Item 1",
                      "full_json_path": "/elsewhere", "data_omitted_inline": true}"#;
        let saved = parse_and_materialize(raw, &ctx)
            .unwrap()
            .serialize_preserving_full(dir.path(), "plan", 1)
            .unwrap();
        let saved: Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(saved["for_approval"], "Item 1");
        assert!(
            saved.get("full_json_path").is_none() && saved.get("data_omitted_inline").is_none(),
            "a reply never sets this module's own fields: {saved}"
        );

        // A step whose flow declares no field keeps this module's own only.
        let ctx = MaterializeContext {
            keep_extra: false,
            ..ctx
        };
        assert!(parse_and_materialize(raw, &ctx).unwrap().extra.is_empty());
    }

    #[test]
    fn broken_json_and_missing_required_field_produce_repair_prompts() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = MaterializeContext {
            read_only: true,
            scratch_dir: dir.path(),
            worktree: None,
            stage_id: "plan",
            attempt: 1,
            keep_extra: false,
        };
        let broken = parse_and_materialize("{not valid json", &ctx).unwrap_err();
        assert!(matches!(broken, StepResultError::InvalidJson(_)));
        assert!(broken.repair_prompt().contains("valid JSON object"));

        let missing = parse_and_materialize(r#"{"status":"done"}"#, &ctx).unwrap_err();
        assert_eq!(missing, StepResultError::MissingField("summary"));
        assert!(missing.repair_prompt().contains("summary"));
    }

    #[test]
    fn read_only_inline_file_is_written_under_scratch_and_replaced_with_path() {
        let dir = tempfile::tempdir().unwrap();
        let raw = r##"{"status":"done","summary":"Wrote report","data":{"targets":["a","b"]},"files":[{"name":"report.md","content":"# Report\nAll clear."}]}"##;
        let res = parse_and_materialize(
            raw,
            &MaterializeContext {
                read_only: true,
                scratch_dir: dir.path(),
                worktree: None,
                stage_id: "audit",
                attempt: 2,
                keep_extra: false,
            },
        )
        .unwrap();
        assert_eq!(res.files.len(), 1);
        assert_eq!(res.files[0].name, "report.md");
        let saved = std::fs::read_to_string(&res.files[0].path).unwrap();
        assert_eq!(saved, "# Report\nAll clear.");
        assert_eq!(res.targets(), vec!["a", "b"]);

        // HTTP API reader without file tools gets file text pasted inline.
        let pasted = res.format_for_reader(false, 64 * 1024);
        assert!(pasted.contains("### File: report.md"));
        assert!(pasted.contains("# Report\nAll clear."));
    }

    #[test]
    fn writable_file_path_rejects_escape_and_oversized_inline_fails_loudly() {
        let scratch = tempfile::tempdir().unwrap();
        let worktree = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let secret_file = outside.path().join("outside.txt");
        std::fs::write(&secret_file, "nope").unwrap();

        let escape_raw = serde_json::json!({
            "status": "done",
            "summary": "tried escape",
            "files": [{"path": secret_file.to_string_lossy()}]
        })
        .to_string();
        let err = parse_and_materialize(
            &escape_raw,
            &MaterializeContext {
                read_only: false,
                scratch_dir: scratch.path(),
                worktree: Some(worktree.path()),
                stage_id: "build",
                attempt: 1,
                keep_extra: false,
            },
        )
        .unwrap_err();
        assert!(matches!(err, StepResultError::InvalidFilePath { .. }));

        let big = "x".repeat(MAX_FILE_BYTES + 1);
        let big_raw = serde_json::json!({
            "status": "done",
            "summary": "too big",
            "files": [{"name": "huge.txt", "content": big}]
        })
        .to_string();
        let err = parse_and_materialize(
            &big_raw,
            &MaterializeContext {
                read_only: true,
                scratch_dir: scratch.path(),
                worktree: None,
                stage_id: "audit",
                attempt: 1,
                keep_extra: false,
            },
        )
        .unwrap_err();
        assert!(matches!(err, StepResultError::FileTooLarge { .. }));
    }

    #[test]
    fn large_json_spills_to_result_json_without_silent_truncation() {
        let dir = tempfile::tempdir().unwrap();
        let payload = "a".repeat(MAX_INLINE_JSON_BYTES + 4096);
        let mut data = Map::new();
        data.insert("big".into(), Value::String(payload.clone()));
        let mut res = StepResult {
            status: StepResultStatus::Done,
            summary: "large result".into(),
            data,
            files: Vec::new(),
            full_json_path: None,
            extra: Map::new(),
        };
        let serialized = res
            .serialize_preserving_full(dir.path(), "plan", 1)
            .unwrap();
        assert!(serialized.len() < MAX_INLINE_JSON_BYTES);
        let path = res.full_json_path.as_ref().expect("full_json_path set");
        let full_disk: Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(full_disk["data"]["big"].as_str(), Some(payload.as_str()));
    }
}
