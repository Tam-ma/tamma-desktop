//! Guarantee 1 (`old-or-unknown`): strict allowlist validation of `blocks.v1` flows, blocks,
//! server list entries, and open-run records.
//!
//! Never trusts the `piece` integer alone: recursively checks every kind, field, and tool against
//! the explicit piece-1 allowlist at every depth, rejecting unknown fields and later-piece
//! constructs before any step or AI starts.

use std::collections::HashSet;

use serde_json::Value;

use super::{FORM_NAME, FORM_VERSION, SUPPORTED_BLOCKS_V1_PIECE, UNSUPPORTED_MESSAGE};

/// Validation failure returned before any step, AI, or server report begins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError {
    pub code: &'static str,
    pub path: String,
    pub message: String,
}

impl ValidationError {
    pub fn new(code: &'static str, path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code,
            path: path.into(),
            message: message.into(),
        }
    }

    pub fn not_built_yet(path: impl Into<String>) -> Self {
        Self::new("not_built_yet", path, UNSUPPORTED_MESSAGE)
    }

    pub fn other_form_version(path: impl Into<String>) -> Self {
        Self::new("other_form_version", path, UNSUPPORTED_MESSAGE)
    }
}

/// Piece-1 allowed top-level flow keys.
const FLOW_ALLOWED_KEYS: &[&str] = &[
    "form",
    "form_version",
    "piece",
    "workflow_id",
    "title",
    "about",
    "outcomes",
    "says_done",
    "on_message",
    "on_failed",
    "settings",
    "inputs",
    "loops",
    "texts",
    "stages",
    "parts",
];

/// Piece-1 allowed block keys.
const BLOCK_ALLOWED_KEYS: &[&str] = &["stage_id", "title", "options", "routes", "state", "inside"];

/// Piece-1 allowed `inside` keys.
const INSIDE_ALLOWED_KEYS: &[&str] = &["stages", "loops", "on_message", "about"];

/// Piece-1 allowed `task` step keys.
const TASK_ALLOWED_KEYS: &[&str] = &[
    "stage_id",
    "kind",
    "title",
    "brief",
    "work",
    "allowed_tools",
    "role",
    "recommended_tier",
    "acceptance_checks",
    "reads",
    "done_when",
    "uses",
    "partly",
    "reads_state",
    "on_failed",
    "without_it",
    "check",
    "options",
    "routes",
];

/// Piece-1 allowed `look` step keys.
const LOOK_ALLOWED_KEYS: &[&str] = &[
    "stage_id",
    "kind",
    "title",
    "brief",
    "allowed_tools",
    "reads",
    "reads_state",
    "on_failed",
    "without_it",
    "check",
    "options",
    "routes",
];

/// Piece-1 allowed `record` step keys.
const RECORD_ALLOWED_KEYS: &[&str] = &[
    "stage_id",
    "kind",
    "title",
    "brief",
    "reads",
    "on_failed",
    "without_it",
    "options",
    "routes",
];

/// Piece-1 allowed `ask` (`who == "person"`) step keys.
const ASK_PERSON_ALLOWED_KEYS: &[&str] = &[
    "stage_id",
    "kind",
    "who",
    "title",
    "brief",
    "question",
    "no",
    "action_key",
    "takes_words",
    "reads",
    "options",
    "routes",
];

/// Piece-1 allowed `ask` (`who == "by_level"`) step keys.
const ASK_BY_LEVEL_ALLOWED_KEYS: &[&str] = &[
    "stage_id",
    "kind",
    "who",
    "title",
    "brief",
    "question",
    "no",
    "yes",
    "action_key",
    "takes_words",
    "reads",
    "options",
    "routes",
];

/// Piece-1 allowed `ask` (`who == "orchestrator"`) step keys.
const ASK_ORCHESTRATOR_ALLOWED_KEYS: &[&str] = &[
    "stage_id", "kind", "who", "title", "brief", "question", "handover", "means", "reads",
    "options", "routes",
];

/// Keys explicitly known to belong to piece 2 or piece 3 (reported as `not_built_yet` rather than
/// `unknown_field` so callers distinguish later-piece constructs from typos/unknowns).
const LATER_PIECE_STEP_KEYS: &[&str] = &[
    "actions",
    "action_keys",
    "of",
    "needs",
    "for_each",
    "join",
    "empty",
    "part",
    "opens",
    "progress",
    "main_moved",
    "reviewer",
    "waits_for",
    "entry_of",
    "lines",
    "list",
    "from",
    "for",
    "changed",
];

/// Closed list of `done_when` values supported by `blocks.v1`.
const DONE_WHEN_ALLOWED: &[&str] = &["document"];

/// Tools known to read public outside sources (piece 3 only).
const PUBLIC_TOOLS: &[&str] = &["web_search", "web_fetch", "search_web", "fetch_url"];

/// Checks a raw JSON payload for odd values that not every database/program preserves:
/// numbers outside signed 32-bit integer range (`-2^31..2^31`), non-finite floats, strings with
/// NUL (`\0`), or raw JSON containing unpaired UTF-16 surrogates.
pub fn check_raw_json_odd_values(raw: &str) -> Result<Value, ValidationError> {
    if raw.as_bytes().contains(&0) {
        return Err(ValidationError::new(
            "wrong_type",
            "flow",
            "flow contains a zero byte",
        ));
    }
    let val: Value = serde_json::from_str(raw)
        .map_err(|_| ValidationError::new("wrong_type", "flow", "invalid JSON"))?;
    check_odd_values(&val, "flow")?;
    Ok(val)
}

/// Recursively checks a parsed JSON [`Value`] for 32-bit integer overflow, non-finite numbers,
/// or NUL bytes inside strings/keys.
pub fn check_odd_values(v: &Value, path: &str) -> Result<(), ValidationError> {
    match v {
        Value::Null | Value::Bool(_) => Ok(()),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                if !(i64::from(i32::MIN)..=i64::from(i32::MAX)).contains(&i) {
                    return Err(ValidationError::new(
                        "wrong_type",
                        path,
                        "number outside signed 32-bit integer range",
                    ));
                }
            } else if let Some(u) = n.as_u64() {
                if u > i32::MAX as u64 {
                    return Err(ValidationError::new(
                        "wrong_type",
                        path,
                        "number outside signed 32-bit integer range",
                    ));
                }
            } else if let Some(f) = n.as_f64() {
                if !f.is_finite() || f < f64::from(i32::MIN) || f >= 2_147_483_648.0 {
                    return Err(ValidationError::new(
                        "wrong_type",
                        path,
                        "number outside signed 32-bit range",
                    ));
                }
            }
            Ok(())
        }
        Value::String(s) => {
            if s.contains('\0') {
                return Err(ValidationError::new(
                    "wrong_type",
                    path,
                    "text contains a zero byte",
                ));
            }
            Ok(())
        }
        Value::Array(arr) => {
            for (idx, item) in arr.iter().enumerate() {
                check_odd_values(item, &format!("{path}[{idx}]"))?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for (k, val) in map {
                if k.contains('\0') {
                    return Err(ValidationError::new(
                        "wrong_type",
                        path,
                        "key contains a zero byte",
                    ));
                }
                check_odd_values(val, &format!("{path}.{k}"))?;
            }
            Ok(())
        }
    }
}

/// Checks whether the current build allows starting `spec` at all (enforcing
/// [`SUPPORTED_BLOCKS_V1_PIECE`]). While `SUPPORTED_BLOCKS_V1_PIECE == 0`, every `blocks.v1` flow
/// is refused with `not_built_yet` and [`UNSUPPORTED_MESSAGE`].
pub fn check_start_allowed(spec: &Value) -> Result<(), ValidationError> {
    validate_flow_for_piece(spec, SUPPORTED_BLOCKS_V1_PIECE)
}

/// Validates a `blocks.v1` flow against `supported_piece` using an explicit allowlist at every
/// depth. Never trusts the flow's declared `piece` integer alone.
pub fn validate_flow_for_piece(spec: &Value, supported_piece: u32) -> Result<(), ValidationError> {
    check_odd_values(spec, "flow")?;
    let obj = spec
        .as_object()
        .ok_or_else(|| ValidationError::new("wrong_type", "flow", "flow must be an object"))?;

    if obj.get("form").and_then(Value::as_str) != Some(FORM_NAME) {
        return Err(ValidationError::new(
            "wrong_form",
            "flow.form",
            UNSUPPORTED_MESSAGE,
        ));
    }
    if obj.get("form_version").and_then(Value::as_str) != Some(FORM_VERSION) {
        return Err(ValidationError::other_form_version("flow.form_version"));
    }

    if supported_piece == 0 {
        return Err(ValidationError::not_built_yet("flow"));
    }

    if let Some(piece_val) = obj.get("piece") {
        let Some(p) = piece_val.as_u64() else {
            return Err(ValidationError::new(
                "wrong_type",
                "flow.piece",
                "piece must be a positive integer",
            ));
        };
        if p == 0 || p > u64::from(supported_piece) {
            return Err(ValidationError::not_built_yet("flow.piece"));
        }
    }

    for k in obj.keys() {
        if !FLOW_ALLOWED_KEYS.contains(&k.as_str()) {
            return Err(ValidationError::new(
                "unknown_field",
                format!("flow.{k}"),
                format!("unknown field `{k}`"),
            ));
        }
    }

    // `on_message`: piece 1 allows only `"beside"`.
    match obj.get("on_message").and_then(Value::as_str) {
        Some("beside") => {}
        Some(_) => return Err(ValidationError::not_built_yet("flow.on_message")),
        None => {
            return Err(ValidationError::new(
                "no_way_for_a_message",
                "flow.on_message",
                "missing on_message",
            ))
        }
    }

    // `on_failed`: piece 1 allows absent or `"none"`.
    if let Some(v) = obj.get("on_failed") {
        if v.as_str() != Some("none") {
            return Err(ValidationError::not_built_yet("flow.on_failed"));
        }
    }

    // `parts`: piece 1 does not allow non-empty parts.
    if let Some(parts) = obj.get("parts") {
        let Some(m) = parts.as_object() else {
            return Err(ValidationError::new(
                "wrong_type",
                "flow.parts",
                "parts must be an object",
            ));
        };
        if !m.is_empty() {
            return Err(ValidationError::not_built_yet("flow.parts"));
        }
    }

    if let Some(wf_id) = obj.get("workflow_id") {
        if !wf_id.as_str().is_some_and(|s| !s.is_empty()) {
            return Err(ValidationError::new(
                "wrong_type",
                "flow.workflow_id",
                "workflow_id must be a non-empty string",
            ));
        }
    }

    if let Some(texts) = obj.get("texts") {
        let Some(tm) = texts.as_object() else {
            return Err(ValidationError::new(
                "wrong_type",
                "flow.texts",
                "texts must be an object",
            ));
        };
        for (tname, tdef) in tm {
            let Some(tdm) = tdef.as_object() else {
                return Err(ValidationError::new(
                    "wrong_type",
                    format!("flow.texts.{tname}"),
                    "text entry must be an object",
                ));
            };
            if let Some(sections) = tdm.get("sections") {
                let Some(arr) = sections.as_array() else {
                    return Err(ValidationError::new(
                        "wrong_type",
                        format!("flow.texts.{tname}.sections"),
                        "sections must be a list",
                    ));
                };
                if arr.is_empty()
                    || !arr
                        .iter()
                        .all(|s| s.as_str().is_some_and(|x| !x.trim().is_empty()))
                {
                    return Err(ValidationError::new(
                        "wrong_type",
                        format!("flow.texts.{tname}.sections"),
                        "sections must be a non-empty list of non-empty strings",
                    ));
                }
            }
        }
    }

    // `settings`: piece 1 forbids word settings (`type == "word"` or `from_project`) and enforces
    // strict allowlists on every setting definition.
    if let Some(settings) = obj.get("settings") {
        let Some(m) = settings.as_object() else {
            return Err(ValidationError::new(
                "bad_setting",
                "flow.settings",
                "settings must be an object",
            ));
        };
        for (name, def) in m {
            let s_at = format!("flow.settings.{name}");
            let Some(dm) = def.as_object() else {
                return Err(ValidationError::new(
                    "bad_setting",
                    &s_at,
                    "setting must be an object",
                ));
            };
            if dm.get("type").and_then(Value::as_str) == Some("word")
                || dm.contains_key("values")
                || dm.contains_key("from_project")
            {
                return Err(ValidationError::not_built_yet(s_at));
            }
            let is_list = dm.get("default").is_some_and(Value::is_array);
            let allowed: &[&str] = if is_list {
                &["default", "about"]
            } else {
                &["default", "about", "max"]
            };
            for k in dm.keys() {
                if !allowed.contains(&k.as_str()) {
                    return Err(ValidationError::new(
                        "unknown_field",
                        format!("{s_at}.{k}"),
                        format!("unknown setting field `{k}`"),
                    ));
                }
            }
            if !is_list {
                let Some(def_n) = dm.get("default").and_then(Value::as_i64) else {
                    return Err(ValidationError::new(
                        "bad_setting",
                        &s_at,
                        "numeric setting default must be a non-negative integer",
                    ));
                };
                if def_n < 0 {
                    return Err(ValidationError::new(
                        "bad_setting",
                        &s_at,
                        "numeric setting default must be >= 0",
                    ));
                }
                if let Some(max_val) = dm.get("max") {
                    let Some(max_n) = max_val.as_i64() else {
                        return Err(ValidationError::new(
                            "bad_setting",
                            format!("{s_at}.max"),
                            "numeric setting max must be an integer",
                        ));
                    };
                    if max_n < def_n {
                        return Err(ValidationError::new(
                            "bad_setting",
                            format!("{s_at}.max"),
                            "numeric setting max must be >= default",
                        ));
                    }
                }
            }
        }
    }

    // Top-level `loops` (outer counters): strict allowlist.
    if let Some(loops) = obj.get("loops") {
        validate_loops_for_piece(loops, "flow.loops", true)?;
    }

    // `stages`: piece 1 requires several blocks (> 1); a single block alone is piece 3.
    let stages = obj.get("stages").and_then(Value::as_array).ok_or_else(|| {
        ValidationError::new("nothing_inside", "flow.stages", "stages must be a list")
    })?;
    if stages.is_empty() {
        return Err(ValidationError::new(
            "nothing_inside",
            "flow.stages",
            "stages cannot be empty",
        ));
    }
    if stages.len() == 1 && supported_piece < 3 {
        return Err(ValidationError::not_built_yet("flow.stages"));
    }

    let mut block_ids = HashSet::new();
    for (idx, block) in stages.iter().enumerate() {
        let at = format!("flow.stages[{idx}]");
        validate_block_for_piece(block, &at, supported_piece)?;
        if let Some(id) = block.get("stage_id").and_then(Value::as_str) {
            if !block_ids.insert(id.to_owned()) {
                return Err(ValidationError::new(
                    "name_twice",
                    at,
                    format!("duplicate block stage_id `{id}`"),
                ));
            }
        }
    }

    Ok(())
}

/// Validates a single block against the explicit piece-1 allowlist at every depth.
pub fn validate_block_for_piece(
    block: &Value,
    at: &str,
    supported_piece: u32,
) -> Result<(), ValidationError> {
    check_odd_values(block, at)?;
    if supported_piece == 0 {
        return Err(ValidationError::not_built_yet(at));
    }
    let obj = block
        .as_object()
        .ok_or_else(|| ValidationError::new("wrong_type", at, "block must be an object"))?;

    for k in obj.keys() {
        if !BLOCK_ALLOWED_KEYS.contains(&k.as_str()) {
            return Err(ValidationError::new(
                "unknown_field",
                format!("{at}.{k}"),
                format!("unknown block field `{k}`"),
            ));
        }
    }

    if !obj
        .get("stage_id")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        return Err(ValidationError::new(
            "wrong_type",
            format!("{at}.stage_id"),
            "block stage_id must be a non-empty string",
        ));
    }
    let block_opts = obj
        .get("options")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ValidationError::new(
                "wrong_type",
                format!("{at}.options"),
                "block options must be a non-empty list",
            )
        })?;
    if block_opts.is_empty()
        || !block_opts
            .iter()
            .all(|o| o.as_str().is_some_and(|s| !s.is_empty()))
    {
        return Err(ValidationError::new(
            "wrong_type",
            format!("{at}.options"),
            "block options must be a non-empty list of strings",
        ));
    }

    // `state`: piece 1 forbids `action`-filled fields and `id` fields, and enforces strict
    // allowlists on every state field definition.
    let state = obj.get("state").and_then(Value::as_object).ok_or_else(|| {
        ValidationError::new("state_missing", format!("{at}.state"), "missing state")
    })?;
    for (field_name, field_def) in state {
        let f_at = format!("{at}.state.{field_name}");
        let fm = field_def.as_object().ok_or_else(|| {
            ValidationError::new("wrong_type", &f_at, "state field must be an object")
        })?;
        if fm.contains_key("action") {
            return Err(ValidationError::not_built_yet(f_at));
        }
        let field_type = fm.get("type").and_then(Value::as_str).ok_or_else(|| {
            ValidationError::new("type_not_allowed", &f_at, "missing or invalid state type")
        })?;
        if field_type == "id" {
            return Err(ValidationError::not_built_yet(f_at));
        }
        let allowed: &[&str] = match field_type {
            "bool" => &["type", "default", "used_by", "why"],
            "number" => &["type", "min", "max", "default", "used_by", "why"],
            "word" => &["type", "values", "default", "used_by", "why"],
            _ => {
                return Err(ValidationError::new(
                    "type_not_allowed",
                    &f_at,
                    format!("unsupported state type `{field_type}`"),
                ));
            }
        };
        for k in fm.keys() {
            if !allowed.contains(&k.as_str()) {
                return Err(ValidationError::new(
                    "unknown_field",
                    format!("{f_at}.{k}"),
                    format!("unknown state field `{k}`"),
                ));
            }
        }
    }

    // `routes`: validate way trees.
    let routes = obj
        .get("routes")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            ValidationError::new("missing_field", format!("{at}.routes"), "missing routes")
        })?;
    for (rk, rv) in routes {
        validate_way_for_piece(rv, &format!("{at}.routes.{rk}"), true, 0)?;
    }

    // `inside`: validate inner map.
    let inside = obj
        .get("inside")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            ValidationError::new("nothing_inside", format!("{at}.inside"), "missing inside")
        })?;
    for k in inside.keys() {
        if !INSIDE_ALLOWED_KEYS.contains(&k.as_str()) {
            return Err(ValidationError::new(
                "unknown_field",
                format!("{at}.inside.{k}"),
                format!("unknown inside field `{k}`"),
            ));
        }
    }
    if let Some(om) = inside.get("on_message") {
        if om.as_str() != Some("beside") {
            return Err(ValidationError::not_built_yet(format!(
                "{at}.inside.on_message"
            )));
        }
    }
    if let Some(loops) = inside.get("loops") {
        validate_loops_for_piece(loops, &format!("{at}.inside.loops"), false)?;
    }

    let inner_stages = inside
        .get("stages")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ValidationError::new(
                "nothing_inside",
                format!("{at}.inside.stages"),
                "inside.stages must be a non-empty list",
            )
        })?;
    if inner_stages.is_empty() {
        return Err(ValidationError::new(
            "nothing_inside",
            format!("{at}.inside.stages"),
            "inside.stages cannot be empty",
        ));
    }

    let mut step_ids = HashSet::new();
    for (idx, step) in inner_stages.iter().enumerate() {
        let s_at = format!("{at}.inside.stages[{idx}]");
        validate_step_for_piece(step, &s_at)?;
        let sid = step
            .get("stage_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ValidationError::new(
                    "wrong_type",
                    format!("{s_at}.stage_id"),
                    "step stage_id must be a non-empty string",
                )
            })?;
        if !step_ids.insert(sid.to_owned()) {
            return Err(ValidationError::new(
                "name_twice",
                s_at,
                format!("duplicate step stage_id `{sid}`"),
            ));
        }
    }

    Ok(())
}

/// Checks the `box_that_asks` form rule on an opened block (before executing any step in it):
/// a block that asks, reads words, has `partly` or `check`, or any block opened after such a
/// block in the same run, must have at most one result besides `"stopped"`, no `state` fields,
/// and no inner counter bound to `state`. A block that asks may never be opened again with a
/// different `number`.
pub fn check_box_that_asks(
    block: &Value,
    block_number: u64,
    prior_asking_block_opened: bool,
    seen_asking_block_numbers: &HashSet<(String, u64)>,
) -> Result<bool, ValidationError> {
    let stage_id = block
        .get("stage_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let asks = block_asks_or_reads_words(block);

    if asks
        && seen_asking_block_numbers
            .iter()
            .any(|(id, num)| id == stage_id && *num != block_number)
    {
        return Err(ValidationError::new(
            "box_that_asks",
            stage_id,
            "an asking block cannot be opened again with a different number",
        ));
    }

    if asks || prior_asking_block_opened {
        let non_stopped_options = block
            .get("options")
            .and_then(Value::as_array)
            .map(|opts| {
                opts.iter()
                    .filter(|o| o.as_str() != Some("stopped"))
                    .count()
            })
            .unwrap_or(0);
        if non_stopped_options > 1 {
            return Err(ValidationError::new(
                "box_that_asks",
                stage_id,
                "an asking block (or any block after one) may have at most one result besides stopped",
            ));
        }
        let has_state = block
            .get("state")
            .and_then(Value::as_object)
            .is_some_and(|s| !s.is_empty());
        if has_state {
            return Err(ValidationError::new(
                "box_that_asks",
                stage_id,
                "an asking block (or any block after one) may not carry state fields",
            ));
        }
        let has_state_counter = block
            .get("inside")
            .and_then(|i| i.get("loops"))
            .and_then(Value::as_object)
            .is_some_and(|loops| {
                loops
                    .values()
                    .any(|c| c.as_object().is_some_and(|cm| cm.contains_key("state")))
            });
        if has_state_counter {
            return Err(ValidationError::new(
                "box_that_asks",
                stage_id,
                "an asking block (or any block after one) may not carry a counter kept in state",
            ));
        }
    }

    Ok(asks)
}

fn block_asks_or_reads_words(block: &Value) -> bool {
    let Some(stages) = block
        .get("inside")
        .and_then(|i| i.get("stages"))
        .and_then(Value::as_array)
    else {
        return false;
    };
    stages.iter().any(|s| {
        let kind = s.get("kind").and_then(Value::as_str);
        if kind == Some("ask") {
            return true;
        }
        if s.get("partly")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
        {
            return true;
        }
        if s.get("check").is_some() {
            return true;
        }
        false
    })
}

fn validate_step_for_piece(step: &Value, at: &str) -> Result<(), ValidationError> {
    let obj = step
        .as_object()
        .ok_or_else(|| ValidationError::new("wrong_type", at, "step must be an object"))?;

    if obj.contains_key("part") {
        return Err(ValidationError::not_built_yet(at));
    }

    let kind = obj
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| ValidationError::new("unknown_kind", at, "missing step kind"))?;

    let allowed_keys: &[&str] = match kind {
        "task" => TASK_ALLOWED_KEYS,
        "look" => LOOK_ALLOWED_KEYS,
        "record" => RECORD_ALLOWED_KEYS,
        "ask" => match obj.get("who").and_then(Value::as_str) {
            Some("person") => ASK_PERSON_ALLOWED_KEYS,
            Some("by_level") => ASK_BY_LEVEL_ALLOWED_KEYS,
            Some("orchestrator") => ASK_ORCHESTRATOR_ALLOWED_KEYS,
            _ => {
                return Err(ValidationError::new(
                    "who_missing",
                    format!("{at}.who"),
                    "missing or unknown ask.who",
                ))
            }
        },
        "do" | "action" | "next" | "news" => return Err(ValidationError::not_built_yet(at)),
        _ => {
            return Err(ValidationError::new(
                "unknown_kind",
                format!("{at}.kind"),
                format!("unknown step kind `{kind}`"),
            ))
        }
    };

    for k in obj.keys() {
        if !allowed_keys.contains(&k.as_str()) {
            if LATER_PIECE_STEP_KEYS.contains(&k.as_str()) {
                return Err(ValidationError::not_built_yet(format!("{at}.{k}")));
            }
            return Err(ValidationError::new(
                "unknown_field",
                format!("{at}.{k}"),
                format!("unknown step field `{k}`"),
            ));
        }
    }

    if let Some(on_failed) = obj.get("on_failed") {
        if on_failed.as_str() != Some("none") {
            return Err(ValidationError::not_built_yet(format!("{at}.on_failed")));
        }
    }

    if let Some(work) = obj.get("work") {
        let Some(w) = work.as_str().filter(|s| !s.is_empty()) else {
            return Err(ValidationError::new(
                "wrong_type",
                format!("{at}.work"),
                "step work must be a non-empty string",
            ));
        };
        if w == "read_message" {
            return Err(ValidationError::not_built_yet(format!("{at}.work")));
        }
    }

    if let Some(partly) = obj.get("partly") {
        let Some(arr) = partly.as_array() else {
            return Err(ValidationError::new(
                "wrong_type",
                format!("{at}.partly"),
                "partly must be a list",
            ));
        };
        if !arr
            .iter()
            .all(|v| v.as_str().is_some_and(|s| !s.is_empty()))
        {
            return Err(ValidationError::new(
                "wrong_type",
                format!("{at}.partly"),
                "partly entries must be non-empty strings",
            ));
        }
    }

    if let Some(ak) = obj.get("action_key") {
        if !ak
            .as_str()
            .is_some_and(|s| !s.is_empty() && s.chars().count() <= 64)
        {
            return Err(ValidationError::new(
                "wrong_type",
                format!("{at}.action_key"),
                "action_key must be a 1..=64 character string",
            ));
        }
    }

    if let Some(done_when) = obj.get("done_when") {
        let Some(word) = done_when.as_str() else {
            return Err(ValidationError::new(
                "wrong_type",
                format!("{at}.done_when"),
                "done_when must be a word",
            ));
        };
        if !DONE_WHEN_ALLOWED.contains(&word) {
            return Err(ValidationError::new(
                "bad_done_when",
                format!("{at}.done_when"),
                format!("unknown done_when `{word}`"),
            ));
        }
    }

    if let Some(tools) = obj.get("allowed_tools") {
        let Some(list) = tools.as_array() else {
            // Map of tools per work part is piece 3.
            return Err(ValidationError::not_built_yet(format!(
                "{at}.allowed_tools"
            )));
        };
        for t in list {
            let Some(name) = t.as_str() else {
                return Err(ValidationError::new(
                    "wrong_type",
                    format!("{at}.allowed_tools"),
                    "tool name must be a string",
                ));
            };
            if PUBLIC_TOOLS.contains(&name) {
                return Err(ValidationError::not_built_yet(format!(
                    "{at}.allowed_tools"
                )));
            }
        }
    }

    let opts = obj
        .get("options")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ValidationError::new(
                "wrong_type",
                format!("{at}.options"),
                "step options must be a non-empty list",
            )
        })?;
    if opts.is_empty()
        || !opts
            .iter()
            .all(|o| o.as_str().is_some_and(|s| !s.is_empty()))
    {
        return Err(ValidationError::new(
            "wrong_type",
            format!("{at}.options"),
            "step options must be a non-empty list of strings",
        ));
    }
    if opts.iter().any(|o| o.as_str() == Some("change_wanted")) {
        return Err(ValidationError::not_built_yet(format!("{at}.options")));
    }

    let routes = obj
        .get("routes")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            ValidationError::new(
                "missing_field",
                format!("{at}.routes"),
                "missing step routes",
            )
        })?;
    for (rk, rv) in routes {
        validate_way_for_piece(rv, &format!("{at}.routes.{rk}"), false, 0)?;
    }
    if let Some(without_it) = obj.get("without_it") {
        validate_way_for_piece(without_it, &format!("{at}.without_it"), false, 0)?;
    }

    Ok(())
}

fn validate_loops_for_piece(loops: &Value, at: &str, outer: bool) -> Result<(), ValidationError> {
    let Some(map) = loops.as_object() else {
        return Err(ValidationError::new(
            "wrong_type",
            at,
            "loops must be an object",
        ));
    };
    let allowed_loop_keys: &[&str] = if outer { &["max"] } else { &["max", "state"] };
    for (lname, ldef) in map {
        let l_at = format!("{at}.{lname}");
        let Some(lm) = ldef.as_object() else {
            return Err(ValidationError::new(
                "wrong_type",
                &l_at,
                "loop definition must be an object",
            ));
        };
        for k in lm.keys() {
            if !allowed_loop_keys.contains(&k.as_str()) {
                return Err(ValidationError::new(
                    "unknown_field",
                    format!("{l_at}.{k}"),
                    format!("unknown loop field `{k}`"),
                ));
            }
        }
        let max_val = lm.get("max").ok_or_else(|| {
            ValidationError::new("missing_field", format!("{l_at}.max"), "missing loop max")
        })?;
        let Some(mm) = max_val.as_object() else {
            return Err(ValidationError::new(
                "wrong_type",
                format!("{l_at}.max"),
                "loop max must be an object",
            ));
        };
        if mm.contains_key("list") {
            return Err(ValidationError::not_built_yet(format!("{l_at}.max")));
        }
        for k in mm.keys() {
            if k != "setting" {
                return Err(ValidationError::new(
                    "unknown_field",
                    format!("{l_at}.max.{k}"),
                    format!("unknown loop max field `{k}`"),
                ));
            }
        }
        if !mm.contains_key("setting") {
            return Err(ValidationError::new(
                "missing_field",
                format!("{l_at}.max.setting"),
                "loop max must name a setting",
            ));
        }
    }
    Ok(())
}

fn validate_way_for_piece(
    way: &Value,
    at: &str,
    outer: bool,
    depth: usize,
) -> Result<(), ValidationError> {
    if depth > 40 {
        return Err(ValidationError::new("bad_way", at, "way nesting too deep"));
    }
    if way.as_str() == Some("next") {
        return Ok(());
    }
    let Some(obj) = way.as_object() else {
        return Err(ValidationError::new(
            "bad_way",
            at,
            "way must be 'next' or an object",
        ));
    };

    if let Some(cond) = obj.get("if") {
        for k in obj.keys() {
            if !matches!(k.as_str(), "if" | "then" | "else") {
                return Err(ValidationError::new(
                    "unknown_field",
                    format!("{at}.{k}"),
                    format!("unknown conditional route field `{k}`"),
                ));
            }
        }
        let Some(cm) = cond.as_object() else {
            return Err(ValidationError::new(
                "bad_test",
                format!("{at}.if"),
                "invalid if test",
            ));
        };
        if cm.contains_key("any") || cm.contains_key("setting") {
            return Err(ValidationError::not_built_yet(format!("{at}.if")));
        }
        let valid_cond = cm.len() == 2
            && cm
                .get("field")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
            && (cm.get("is").is_some_and(|v| {
                v.is_boolean() || v.as_i64().is_some() || v.as_str().is_some_and(|s| !s.is_empty())
            }) || cm.get("at_least").and_then(Value::as_i64).is_some());
        if !valid_cond {
            return Err(ValidationError::new(
                "bad_test",
                format!("{at}.if"),
                "if test must specify field name with valid `is` or `at_least` operand",
            ));
        }
        let then_w = obj.get("then").ok_or_else(|| {
            ValidationError::new("missing_field", format!("{at}.then"), "missing `then`")
        })?;
        let else_w = obj.get("else").ok_or_else(|| {
            ValidationError::new("missing_field", format!("{at}.else"), "missing `else`")
        })?;
        validate_way_for_piece(then_w, &format!("{at}.then"), outer, depth + 1)?;
        validate_way_for_piece(else_w, &format!("{at}.else"), outer, depth + 1)?;
        return Ok(());
    }

    let has_goto = obj.contains_key("goto");
    let has_end = obj.contains_key("end");
    if has_goto == has_end {
        return Err(ValidationError::new(
            "bad_way",
            at,
            "route object must specify exactly one of `goto` or `end`",
        ));
    }

    for k in obj.keys() {
        let allowed = match k.as_str() {
            "goto" | "end" | "loop" | "else" | "reset" => true,
            "set" | "outside" => !outer,
            "because" => !outer && has_end,
            _ => false,
        };
        if !allowed {
            return Err(ValidationError::new(
                "unknown_field",
                format!("{at}.{k}"),
                format!("unknown route field `{k}`"),
            ));
        }
    }

    if has_end && obj.contains_key("loop") {
        return Err(ValidationError::not_built_yet(at));
    }
    if obj.contains_key("loop") && !obj.contains_key("else") {
        return Err(ValidationError::new(
            "loop_without_else",
            at,
            "loop route must include `else`",
        ));
    }
    if obj.contains_key("else") && !obj.contains_key("loop") {
        return Err(ValidationError::new(
            "bad_way",
            at,
            "`else` requires a `loop` limit or an `if` test",
        ));
    }

    for str_key in ["goto", "end", "loop", "because"] {
        if let Some(val) = obj.get(str_key) {
            if !val.as_str().is_some_and(|s| !s.is_empty()) {
                return Err(ValidationError::new(
                    "wrong_type",
                    format!("{at}.{str_key}"),
                    format!("route field `{str_key}` must be a non-empty string"),
                ));
            }
        }
    }

    if let Some(reset_val) = obj.get("reset") {
        let Some(arr) = reset_val.as_array() else {
            return Err(ValidationError::new(
                "wrong_type",
                format!("{at}.reset"),
                "reset must be a list of counter names",
            ));
        };
        if arr.is_empty()
            || !arr
                .iter()
                .all(|v| v.as_str().is_some_and(|s| !s.is_empty()))
        {
            return Err(ValidationError::new(
                "wrong_type",
                format!("{at}.reset"),
                "reset entries must be non-empty strings",
            ));
        }
    }

    if let Some(set_map) = obj.get("set") {
        let Some(sm_all) = set_map.as_object() else {
            return Err(ValidationError::new(
                "wrong_type",
                format!("{at}.set"),
                "set must be an object",
            ));
        };
        for (sk, sv) in sm_all {
            if let Some(sm) = sv.as_object() {
                if sm.contains_key("run") || sm.contains_key("count") {
                    return Err(ValidationError::not_built_yet(format!("{at}.set.{sk}")));
                }
                if sm.len() != 1
                    || !sm
                        .get("input")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty())
                {
                    return Err(ValidationError::new(
                        "bad_value",
                        format!("{at}.set.{sk}"),
                        "invalid state value expression",
                    ));
                }
            } else if !(sv.is_boolean()
                || sv.as_i64().is_some()
                || sv.as_str().is_some_and(|s| !s.is_empty()))
            {
                return Err(ValidationError::new(
                    "bad_value",
                    format!("{at}.set.{sk}"),
                    "state value must be bool, integer, non-empty string, or input reference",
                ));
            }
        }
    }

    if let Some(else_w) = obj.get("else") {
        validate_way_for_piece(else_w, &format!("{at}.else"), outer, depth + 1)?;
    }
    if let Some(outside_w) = obj.get("outside") {
        validate_way_for_piece(outside_w, &format!("{at}.outside"), outer, depth + 1)?;
    }
    Ok(())
}

/// Interpretation of a server `open_runs` list response (r14–r18).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenRunsParse {
    /// Server response omitted the `runs` field (never interpreted as "none open").
    MissingRunsField,
    /// Parsed list of open run entries, including damaged entries that carry only `run_id`.
    Entries(Vec<OpenRunEntry>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenRunEntry {
    Normal {
        run_id: String,
        form_version: Option<String>,
        piece: Option<u32>,
    },
    /// Damaged open-run entry carrying only `run_id`: ask `where`, and if that fails show it
    /// with "End the run" only.
    Unreadable { run_id: String },
}

/// Parses the server's open-runs response without ever treating a missing `runs` field as empty.
pub fn parse_open_runs(resp: &Value) -> Result<OpenRunsParse, ValidationError> {
    let Some(obj) = resp.as_object() else {
        return Err(ValidationError::new(
            "wrong_type",
            "open_runs",
            "response must be an object",
        ));
    };
    let Some(runs_val) = obj.get("runs") else {
        return Ok(OpenRunsParse::MissingRunsField);
    };
    let Some(arr) = runs_val.as_array() else {
        return Err(ValidationError::new(
            "wrong_type",
            "open_runs.runs",
            "runs must be an array",
        ));
    };
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let Some(im) = item.as_object() else {
            return Err(ValidationError::new(
                "wrong_type",
                format!("open_runs.runs[{idx}]"),
                "entry must be an object",
            ));
        };
        let Some(run_id) = im
            .get("run_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return Err(ValidationError::new(
                "missing_field",
                format!("open_runs.runs[{idx}].run_id"),
                "missing run_id",
            ));
        };
        if im.len() == 1 {
            out.push(OpenRunEntry::Unreadable {
                run_id: run_id.to_owned(),
            });
        } else {
            out.push(OpenRunEntry::Normal {
                run_id: run_id.to_owned(),
                form_version: im
                    .get("form_version")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                piece: im
                    .get("piece")
                    .and_then(Value::as_u64)
                    .and_then(|p| u32::try_from(p).ok()),
            });
        }
    }
    Ok(OpenRunsParse::Entries(out))
}

/// Interpretation of server error responses on `start`, `report`, `where`, and `end` (r14–r18).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerErrorAction {
    /// HTTP 426 on `start` or `report`: keep any saved report on disk and retry after app update.
    KeepForAppUpdate,
    /// `unknown_run`: means "cannot be found", NEVER "ended"; keep run state as-is.
    KeepRunAsIsCannotConfirmEnded,
    /// Ordinary server refusal.
    Refused,
}

/// Classifies a server error code/status for `blocks.v1` calls.
pub fn classify_server_error(
    endpoint: &str,
    http_status: u16,
    code: Option<&str>,
) -> ServerErrorAction {
    if http_status == 426 && matches!(endpoint, "start" | "report") {
        return ServerErrorAction::KeepForAppUpdate;
    }
    if code == Some("unknown_run") {
        return ServerErrorAction::KeepRunAsIsCannotConfirmEnded;
    }
    ServerErrorAction::Refused
}
