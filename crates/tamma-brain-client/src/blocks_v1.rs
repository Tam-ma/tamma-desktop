//! HTTP client for `blocks.v1` (`/v1/runs/{start,report,where,end}`) and per-connection server
//! capability probing for old-server compatibility.
//!
//! Rules enforced here:
//! - Built via [`crate::client::build_http`] and [`crate::client::validate_brain_url`] (10 s
//!   connect timeout, 60 s request timeout, no redirects, HTTPS required for non-loopback unless
//!   explicitly opted in).
//! - Server capabilities are queried fresh per connection (never cached forever) because the
//!   server can be rolled back to an older version while a run is open.
//! - `POST /v1/workflows/active` via [`BlocksV1Client::active_runs_fresh`] probes capabilities
//!   fresh on every call and sends BOTH `blocks_v1` in `x-tamma-client-capabilities` AND
//!   `"blocks_v1": true` + `"computer"` in the body ONLY when `supported_piece >= 1` AND the
//!   server currently advertises `blocks_v1`; otherwise omits BOTH so older servers that reject
//!   unknown fields with HTTP 400 continue working normally.
//! - Missing `runs` in `/v1/workflows/active` (e.g. after subscription end or HTTP 426) is NEVER
//!   treated as an empty list (`ActiveRunsListed::runs` is `Option<Vec<Value>>`).
//! - HTTP `401` -> `ReauthRequired`; `403 ENTITLEMENT.TAMMA_AI_REQUIRED` -> `SubscriptionRequired`;
//!   `408`, `429`, `5xx`, redirects, transport errors, and any `(status, code)` pair not listed in
//!   the contract's wrong-message table -> `RetryAskAgain { retry_after_ms }`.
//! - `POST /v1/runs/start`:
//!   - `no_block_version` -> `FallBackToOldWay` (caller MUST also verify via
//!     [`can_fall_back_to_old_way`] that the flow's catalog entry has no `form_version`).
//!   - HTTP 404 without an error code -> `FallBackToOldWay` ONLY when `was_ever_sent == false`;
//!     after a lost answer (`was_ever_sent == true`) it returns `RetryAskAgain`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::client::{build_http, validate_brain_url, HttpSettings};
use crate::error::{BrainClientError, BrainResult};
use crate::protocol::{ActiveRunsRequest, CLIENT_CAPABILITIES_HEADER, DPOP_HEADER};

/// Wire paths for `blocks.v1` runs.
pub mod runs_paths {
    pub const START: &str = "/v1/runs/start";
    pub const REPORT: &str = "/v1/runs/report";
    pub const WHERE: &str = "/v1/runs/where";
    pub const END: &str = "/v1/runs/end";
    pub const CAPABILITIES: &str = "/v1/capabilities";
    pub const ACTIVE: &str = "/v1/workflows/active";
}

/// Server's current `blocks_v1` support, read fresh on each connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerBlocksSupport {
    Supported,
    NotSupported,
    Unreadable,
}

/// Per-request DPoP proof generator bound to `(http_method, path)`.
pub type DpopSigner = Arc<dyn Fn(&str, &str) -> String + Send + Sync>;

/// Boxed future returning fresh `(bearer_token, dpop_proof)` headers for one HTTP call.
pub type AuthHeadersFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Option<(String, String)>> + Send + 'a>>;

/// Dynamic per-request auth provider returning fresh `(bearer_token, dpop_proof)` on each HTTP
/// call (U7). Returning `None` signals that the person is signed out (`ReauthRequired`, waiting,
/// never ending the run).
pub trait DynamicRequestAuth: Send + Sync {
    fn auth_headers<'a>(&'a self, method: &'a str, path: &'a str) -> AuthHeadersFuture<'a>;
    /// Per-send live identity + token fetch in one step (BB9): when `expected_account` is `Some`,
    /// implementations must read the live signed-in identity, verify it matches `expected_account`,
    /// and take the token of that exact identity; no identity or mismatch returns `None` (no send).
    fn auth_headers_for_account<'a>(
        &'a self,
        method: &'a str,
        path: &'a str,
        _expected_account: Option<&'a str>,
    ) -> AuthHeadersFuture<'a> {
        self.auth_headers(method, path)
    }
    /// Reads the live signed-in identity directly from the auth store (no remembered cache).
    fn signed_in_identity(&self) -> Option<String> {
        None
    }
    /// Attempts a single silent seat renewal after a 401 response, returning `true` when the
    /// caller should retry the request once with fresh headers (X9).
    fn on_unauthorized<'a>(
        &'a self,
        _failed_bearer: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
        Box::pin(async { false })
    }
}

/// Optional seat `Bearer` token and per-request `(method, path)`-bound DPoP signer matching the
/// Brain gateway's authentication contract.
#[derive(Clone, Default)]
pub struct RequestAuth {
    pub bearer_token: Option<String>,
    pub dpop_signer: Option<DpopSigner>,
    pub dynamic_auth: Option<Arc<dyn DynamicRequestAuth>>,
}

impl std::fmt::Debug for RequestAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RequestAuth")
            .field("has_bearer", &self.bearer_token.is_some())
            .field("has_dpop_signer", &self.dpop_signer.is_some())
            .field("has_dynamic_auth", &self.dynamic_auth.is_some())
            .finish()
    }
}

/// Request body for `POST /v1/runs/start`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunsStartRequest {
    pub run_id: String,
    pub computer: String,
    pub flow: String,
    pub inputs: Value,
}

/// Request body for `POST /v1/runs/report`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunsReportRequest {
    pub computer: String,
    pub run_id: String,
    pub flow: String,
    pub version: String,
    pub block: String,
    pub number: u64,
    pub result: String,
    pub state: Value,
}

/// Request body for `POST /v1/runs/where`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunsWhereRequest {
    pub run_id: String,
}

/// Request body for `POST /v1/runs/end`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunsEndRequest {
    pub run_id: String,
}

/// Error body returned by `/v1/runs/*` (`{"code": "..."}`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RunsErrorBody {
    pub code: String,
}

/// Parsed response from `POST /v1/workflows/active`.
///
/// Both `runs` and `blocks_v1_runs` are `Option`: a missing `runs` field (e.g. after subscription
/// end or on an old app version) is `None`, NEVER `Some(vec![])`, so no old run is ever treated
/// as gone because the field was omitted.
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveRunsListed {
    pub runs: Option<Vec<Value>>,
    pub blocks_v1_runs: Option<Vec<Value>>,
    pub raw: Value,
}

/// Outcome of `POST /v1/runs/start`.
#[derive(Debug, Clone, PartialEq)]
pub enum RunsStartOutcome {
    /// Server handed out the first block (or returned the existing open block on repeated start).
    Block(Value),
    /// Repeated start found that this run has already ended (e.g. `ended: "cancelled"` per
    /// `repeated-start.json`).
    Ended(Value),
    /// Server answered HTTP 200 with a JSON body that does not match the exact contract field set
    /// (missing field, `null`, wrong type, extra field, or mixed kinds) -> "something the app
    /// doesn't know".
    UnknownAnswerShape,
    /// Server answered `no_block_version` (or HTTP 404 without a code on first send): caller may
    /// start the old way ONLY if [`can_fall_back_to_old_way`] returns `true` (flow's catalog
    /// entry has no `form_version`).
    FallBackToOldWay,
    /// Transient, rate-limited (`408`/`429`/`5xx`), redirect, timeout, or unknown `(status, code)`
    /// pair: keep the message and ask again later; NEVER fall back to the old way.
    RetryAskAgain { retry_after_ms: Option<u64> },
    /// HTTP 401: sign in again, then send the same message.
    ReauthRequired,
    /// HTTP 403 `ENTITLEMENT.TAMMA_AI_REQUIRED`: subscription ended; keep the start and send the
    /// same one after the person pays again.
    SubscriptionRequired,
    /// HTTP 426: app version too old.
    UpgradeRequired426,
    /// Known contract refusal `(status, code)` from `wrong-messages.json`.
    Refused { status: u16, code: String },
}

/// Outcome of `POST /v1/runs/report`, `where`, or `end`.
#[derive(Debug, Clone, PartialEq)]
pub enum RunsCallOutcome {
    Ok(Value),
    /// Server answered HTTP 200 with a JSON body that does not match the exact contract field set
    /// -> "something the app doesn't know".
    UnknownAnswerShape,
    UpgradeRequired426,
    ReauthRequired,
    SubscriptionRequired,
    UnknownRun,
    /// Server answered `not_this_step` or `already_answered`: app must ask `where` next.
    AskWhere {
        code: String,
    },
    RetryAskAgain {
        retry_after_ms: Option<u64>,
    },
    Refused {
        status: u16,
        code: String,
    },
}

/// Which `blocks.v1` endpoint produced an HTTP 200 answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Runs200Endpoint {
    Start,
    Report,
    Where,
    End,
    OpenRunsList,
}

/// Strictly validated HTTP 200 answer parsed in one place by exact field set.
#[derive(Debug, Clone, PartialEq)]
pub enum Runs200Answer {
    Block(Value),
    Ended(Value),
    EndAck { run_id: String, ended: String },
    OpenRunsList { runs: Vec<Value>, more: bool },
}

const BLOCK_200_KEYS: &[&str] = &[
    "run_id",
    "flow",
    "version",
    "number",
    "block",
    "form_version",
    "piece",
    "definition",
    "app_parts",
    "ends_as_done",
    "parts",
    "settings",
    "texts",
    "state",
    "at_limit",
];

const ENDED_200_KEYS: &[&str] = &["run_id", "flow", "version", "number", "ended", "state"];
const END_ACK_200_KEYS: &[&str] = &["run_id", "ended"];
const OPEN_RUNS_200_KEYS: &[&str] = &["blocks_v1_runs", "more"];
const OPEN_RUN_ITEM_KEYS: &[&str] = &["run_id", "flow", "version", "block", "on_this_computer"];

fn exact_keys(obj: &serde_json::Map<String, Value>, expected: &[&str]) -> bool {
    obj.len() == expected.len() && expected.iter().all(|k| obj.contains_key(*k))
}

fn is_non_empty_str(v: &Value) -> bool {
    v.as_str().is_some_and(|s| !s.is_empty())
}

fn is_string_array(v: &Value) -> bool {
    v.as_array().is_some_and(|a| a.iter().all(Value::is_string))
}

fn is_valid_block_200(obj: &serde_json::Map<String, Value>) -> bool {
    if !exact_keys(obj, BLOCK_200_KEYS) {
        return false;
    }
    is_non_empty_str(&obj["run_id"])
        && is_non_empty_str(&obj["flow"])
        && is_non_empty_str(&obj["version"])
        && obj["number"].as_u64().is_some_and(|n| n >= 1)
        && is_non_empty_str(&obj["block"])
        && is_non_empty_str(&obj["form_version"])
        && obj["piece"].as_u64().is_some_and(|p| p >= 1)
        && obj["definition"].is_object()
        && obj["app_parts"].is_object()
        && is_string_array(&obj["ends_as_done"])
        && obj["parts"].is_object()
        && obj["settings"].is_object()
        && obj["texts"].is_object()
        && obj["state"].is_object()
        && is_string_array(&obj["at_limit"])
}

fn is_valid_ended_200(obj: &serde_json::Map<String, Value>) -> bool {
    if !exact_keys(obj, ENDED_200_KEYS) {
        return false;
    }
    is_non_empty_str(&obj["run_id"])
        && is_non_empty_str(&obj["flow"])
        && is_non_empty_str(&obj["version"])
        && obj["number"].as_u64().is_some()
        && is_non_empty_str(&obj["ended"])
        && obj["state"].is_object()
}

fn is_valid_end_ack_200(obj: &serde_json::Map<String, Value>) -> bool {
    exact_keys(obj, END_ACK_200_KEYS)
        && is_non_empty_str(&obj["run_id"])
        && is_non_empty_str(&obj["ended"])
}

fn is_valid_open_run_item(item: &Value) -> bool {
    let Some(obj) = item.as_object() else {
        return false;
    };
    if exact_keys(obj, &["run_id"]) {
        // Damaged run entry per `open-runs.json` ("In the list with run_id only").
        return is_non_empty_str(&obj["run_id"]);
    }
    exact_keys(obj, OPEN_RUN_ITEM_KEYS)
        && is_non_empty_str(&obj["run_id"])
        && is_non_empty_str(&obj["flow"])
        && is_non_empty_str(&obj["version"])
        && is_non_empty_str(&obj["block"])
        && obj["on_this_computer"].is_boolean()
}

/// Parses every `blocks.v1` HTTP 200 answer in ONE place by its exact set of field names.
///
/// `null` is never treated as missing, any extra field (such as `ended: null` on a block) is
/// rejected, and mixed shapes are rejected. Any failure returns `Err("unknown_answer_shape")`.
pub fn parse_blocks_v1_200_answer(
    endpoint: Runs200Endpoint,
    raw: &Value,
) -> std::result::Result<Runs200Answer, &'static str> {
    let Some(obj) = raw.as_object() else {
        return Err("unknown_answer_shape");
    };
    match endpoint {
        Runs200Endpoint::Start | Runs200Endpoint::Report | Runs200Endpoint::Where => {
            if is_valid_block_200(obj) {
                Ok(Runs200Answer::Block(raw.clone()))
            } else if is_valid_ended_200(obj) {
                Ok(Runs200Answer::Ended(raw.clone()))
            } else {
                Err("unknown_answer_shape")
            }
        }
        Runs200Endpoint::End => {
            if is_valid_end_ack_200(obj) {
                Ok(Runs200Answer::EndAck {
                    run_id: obj["run_id"].as_str().unwrap_or_default().to_owned(),
                    ended: obj["ended"].as_str().unwrap_or_default().to_owned(),
                })
            } else {
                Err("unknown_answer_shape")
            }
        }
        Runs200Endpoint::OpenRunsList => {
            if !exact_keys(obj, OPEN_RUNS_200_KEYS) {
                return Err("unknown_answer_shape");
            }
            let Some(runs) = obj["blocks_v1_runs"].as_array() else {
                return Err("unknown_answer_shape");
            };
            let Some(more) = obj["more"].as_bool() else {
                return Err("unknown_answer_shape");
            };
            if !runs.iter().all(is_valid_open_run_item) {
                return Err("unknown_answer_shape");
            }
            Ok(Runs200Answer::OpenRunsList {
                runs: runs.clone(),
                more,
            })
        }
    }
}

/// Computes a canonical SHA-256 hex fingerprint of a raw server JSON value BEFORE cleaning or
/// numbering so later comparisons never store private values and never drift due to cleaning.
pub fn raw_server_fingerprint(value: &Value) -> String {
    fn write_canonical(v: &Value, out: &mut String) {
        match v {
            Value::Null => out.push_str("null"),
            Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Value::Number(n) => out.push_str(&n.to_string()),
            Value::String(s) => {
                if let Ok(encoded) = serde_json::to_string(s) {
                    out.push_str(&encoded);
                }
            }
            Value::Array(arr) => {
                out.push('[');
                for (i, item) in arr.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_canonical(item, out);
                }
                out.push(']');
            }
            Value::Object(map) => {
                out.push('{');
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                for (i, k) in keys.into_iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    if let Ok(encoded) = serde_json::to_string(k) {
                        out.push_str(&encoded);
                    }
                    out.push(':');
                    write_canonical(&map[k], out);
                }
                out.push('}');
            }
        }
    }
    let mut canonical = String::new();
    write_canonical(value, &mut canonical);
    let mut hasher = Sha256::new();
    hasher.update(canonical.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Maximum total steps allowed in a `blocks.v1` flow (`MOST` in `knows.py`, Test J).
pub const MAX_FLOW_STEPS: usize = 3_000;

/// Minimal structural summary of one block seen in a run, used by [`check_flow_picture`] /
/// `can_be_finished` (ported from `knows.py` + frozen-13 Test J tightenings).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PictureBlock {
    pub stage_id: String,
    pub stage_count: usize,
    /// True if any route leaf of this block is the `"next"` keyword (distinct from `{"goto": "next"}`).
    pub next_open: bool,
    /// Explicit `{"goto": "<name>"}` targets of this block's outer routes.
    pub goto_targets: BTreeSet<String>,
    /// Declared state fields of this block: `field_name -> used_by` block names.
    pub state_fields: BTreeMap<String, BTreeSet<String>>,
    /// True if this block asks a person (in piece 1, nothing after a question may declare fields
    /// or lead back to an earlier block).
    pub asks: bool,
    /// All `reads` references across this block's `inside` and `parts` stages.
    pub reads_refs: BTreeSet<String>,
    /// Stage IDs declared in this block's `inside.stages`.
    pub inside_stage_ids: BTreeSet<String>,
}

/// Accumulated structural picture of blocks seen so far in a run (Tests B, H, I, J A–I).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowPicture {
    pub first: Option<String>,
    /// Known `next` edges (`from_block -> to_block`).
    pub next_edges: BTreeMap<String, String>,
    pub blocks: BTreeMap<String, PictureBlock>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum OpenSlot {
    Named(String),
    After(String),
}

fn collect_route_goto_and_next(v: &Value, next_open: &mut bool, gotos: &mut BTreeSet<String>) {
    if v.as_str() == Some("next") {
        *next_open = true;
        return;
    }
    let Some(obj) = v.as_object() else {
        return;
    };
    if let Some(g) = obj.get("goto").and_then(Value::as_str) {
        gotos.insert(g.to_owned());
    }
    if let Some(t) = obj.get("then") {
        collect_route_goto_and_next(t, next_open, gotos);
    }
    if let Some(e) = obj.get("else") {
        collect_route_goto_and_next(e, next_open, gotos);
    }
}

/// Extracts a [`PictureBlock`] from a wire block JSON object.
pub fn picture_block_from_wire(block: &Value) -> Option<PictureBlock> {
    let stage_id = block.get("block").and_then(Value::as_str)?.to_owned();
    let def = block.get("definition")?;
    let inside_stages = def
        .pointer("/inside/stages")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let stage_count = inside_stages.len();
    let mut inside_stage_ids = BTreeSet::new();
    let mut reads_refs = BTreeSet::new();
    let mut asks = false;

    let mut inspect_stages = |stages: &[Value], record_inside: bool| {
        for s in stages {
            if record_inside {
                if let Some(id) = s.get("stage_id").and_then(Value::as_str) {
                    inside_stage_ids.insert(id.to_owned());
                }
            }
            if s.get("kind").and_then(Value::as_str) == Some("ask")
                && matches!(
                    s.get("who").and_then(Value::as_str),
                    Some("person" | "by_level" | "orchestrator")
                )
            {
                asks = true;
            }
            if s.get("progress").is_none() {
                if let Some(reads) = s.get("reads").and_then(Value::as_array) {
                    for r in reads.iter().filter_map(Value::as_str) {
                        reads_refs.insert(r.to_owned());
                    }
                }
            }
        }
    };
    inspect_stages(inside_stages, true);
    if let Some(parts) = block.get("parts").and_then(Value::as_object) {
        for part in parts.values() {
            if let Some(stages) = part.get("stages").and_then(Value::as_array) {
                inspect_stages(stages, false);
            }
        }
    }

    let mut next_open = false;
    let mut goto_targets = BTreeSet::new();
    if let Some(routes) = def.get("routes").and_then(Value::as_object) {
        for w in routes.values() {
            collect_route_goto_and_next(w, &mut next_open, &mut goto_targets);
        }
    }

    let mut state_fields = BTreeMap::new();
    if let Some(st_decls) = def.get("state").and_then(Value::as_object) {
        for (fname, decl) in st_decls {
            let used_by: BTreeSet<String> = decl
                .get("used_by")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            state_fields.insert(fname.clone(), used_by);
        }
    }

    Some(PictureBlock {
        stage_id,
        stage_count,
        next_open,
        goto_targets,
        state_fields,
        asks,
        reads_refs,
        inside_stage_ids,
    })
}

/// Checks whether `picture` can still be finished into a valid flow within `MAX_FLOW_STEPS`
/// (ported from `knows.py::can_be_finished` + frozen-13 Test J A–I tightenings).
pub fn check_flow_picture(
    picture: &FlowPicture,
    all_state_fields: &BTreeSet<String>,
    piece: u32,
) -> std::result::Result<(), String> {
    let blocks = &picture.blocks;
    if blocks.is_empty() {
        return Ok(());
    }

    // J-F: validate `reads` references to known blocks regardless of step count.
    let mut reads_unseen_blocks: BTreeSet<String> = BTreeSet::new();
    for b in blocks.values() {
        for r in &b.reads_refs {
            if let Some((target_block, target_stage)) = r.split_once('/') {
                if let Some(tb) = blocks.get(target_block) {
                    if !tb.inside_stage_ids.contains(target_stage) {
                        return Err(format!(
                            "stage reads unknown step `{r}` in known block `{target_block}`"
                        ));
                    }
                } else {
                    reads_unseen_blocks.insert(target_block.to_owned());
                }
            }
        }
    }

    // Build `leads`: for each known block `b`, both known successors and open slots.
    let mut known_succs: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    let mut direct_opens: BTreeMap<&str, BTreeSet<OpenSlot>> = BTreeMap::new();
    for (bname, b) in blocks {
        let mut succs = BTreeSet::new();
        let mut opens = BTreeSet::new();
        for g in &b.goto_targets {
            if let Some((k, _)) = blocks.get_key_value(g) {
                succs.insert(k.as_str());
            } else {
                opens.insert(OpenSlot::Named(g.clone()));
            }
        }
        if b.next_open {
            if let Some(nxt) = picture.next_edges.get(bname) {
                if let Some((k, _)) = blocks.get_key_value(nxt) {
                    succs.insert(k.as_str());
                } else {
                    opens.insert(OpenSlot::Named(nxt.clone()));
                }
            } else {
                opens.insert(OpenSlot::After(bname.clone()));
            }
        }
        known_succs.insert(bname.as_str(), succs);
        direct_opens.insert(bname.as_str(), opens);
    }

    // `later(b)`: all known blocks reachable from `b` via `known_succs`.
    let later = |start: &str| -> BTreeSet<String> {
        let mut seen = BTreeSet::new();
        let mut todo = vec![start];
        while let Some(cur) = todo.pop() {
            if let Some(nexts) = known_succs.get(cur) {
                for &n in nexts {
                    if seen.insert(n.to_owned()) {
                        todo.push(n);
                    }
                }
            }
        }
        seen
    };

    let opens_of = |bs: &BTreeSet<String>| -> BTreeSet<OpenSlot> {
        let mut out = BTreeSet::new();
        for b in bs {
            if let Some(os) = direct_opens.get(b.as_str()) {
                out.extend(os.iter().cloned());
            }
        }
        out
    };

    let all_block_names: BTreeSet<String> = blocks.keys().cloned().collect();
    let all_open = opens_of(&all_block_names);

    let mut known_fields: BTreeMap<String, (&str, &BTreeSet<String>)> = BTreeMap::new();
    for (bname, b) in blocks {
        for (fname, used_by) in &b.state_fields {
            known_fields.insert(fname.clone(), (bname.as_str(), used_by));
        }
    }

    let mut of_owner: BTreeMap<&str, BTreeSet<OpenSlot>> = BTreeMap::new();
    for &(owner, _) in known_fields.values() {
        of_owner.entry(owner).or_insert_with(|| {
            let mut reach = later(owner);
            reach.insert(owner.to_owned());
            opens_of(&reach)
        });
    }

    // Waiting `(owner, user)` pairs where `user` is not yet reachable from `owner` via seen blocks.
    let mut wait: Vec<(&str, &str)> = Vec::new();
    for &(owner, used_by) in known_fields.values() {
        let mut reach = later(owner);
        reach.insert(owner.to_owned());
        for u in used_by {
            if !reach.contains(u.as_str()) {
                wait.push((owner, u.as_str()));
            }
        }
    }

    // `late`: open slots forced to come after a question in piece 1 (fixed-point propagation).
    let mut late: BTreeSet<OpenSlot> = BTreeSet::new();
    if piece == 1 {
        for (bname, b) in blocks {
            if b.asks {
                let mut reach = later(bname);
                reach.insert(bname.clone());
                late.extend(opens_of(&reach));
            }
        }
        loop {
            let mut added = false;
            for &(owner, user) in &wait {
                if !blocks.contains_key(user) {
                    let slot = OpenSlot::Named(user.to_owned());
                    let owner_opens = &of_owner[owner];
                    if !owner_opens.contains(&slot)
                        && owner_opens.is_subset(&late)
                        && late.insert(slot)
                    {
                        added = true;
                    }
                }
            }
            if !added {
                break;
            }
        }
    }

    // Tests B, H, J-H: every waiting `(owner, user)` must have a viable open branch.
    for &(owner, user) in &wait {
        let owner_opens = &of_owner[owner];
        if owner_opens.is_empty() {
            return Err(format!(
                "owner `{owner}` cannot reach field user `{user}` over any open block"
            ));
        }
        if blocks.contains_key(user) && owner_opens.is_subset(&late) {
            return Err(format!(
                "owner `{owner}` can only reach known field user `{user}` after a question"
            ));
        }
    }

    // Unseen state fields must have a free open block (not forced after a question in piece 1).
    let has_unseen_fields = all_state_fields
        .iter()
        .any(|f| !known_fields.contains_key(f));
    if has_unseen_fields {
        if all_open.is_empty() {
            return Err("unseen state field has no open block".to_owned());
        }
        if piece == 1 && all_open.is_subset(&late) {
            return Err("unseen state field can only stand in a block after a question".to_owned());
        }
    }

    // J A–G: 3,000-step limit checked together with `can_be_finished`.
    let total_steps: usize = blocks.values().map(|b| b.stage_count).sum();
    let mut names: BTreeSet<String> = all_open
        .iter()
        .filter_map(|s| match s {
            OpenSlot::Named(n) => Some(n.clone()),
            OpenSlot::After(_) => None,
        })
        .collect();
    for &(_, user) in &wait {
        if !blocks.contains_key(user) {
            names.insert(user.to_owned());
        }
    }
    // J-D: a block known only from `reads` counts toward required unseen blocks too.
    names.extend(reads_unseen_blocks);

    let after_slots: BTreeSet<String> = all_open
        .iter()
        .filter_map(|s| match s {
            OpenSlot::After(b) => Some(b.clone()),
            OpenSlot::Named(_) => None,
        })
        .collect();
    let next_targets: BTreeSet<&str> = picture.next_edges.values().map(String::as_str).collect();
    let known_followable: BTreeSet<&str> = blocks
        .keys()
        .map(String::as_str)
        .filter(|&b| picture.first.as_deref() != Some(b) && !next_targets.contains(b))
        .collect();
    // J-A & J-E: a block is NEVER its own `next` follower.
    let usable_known = if known_followable.is_empty()
        || after_slots.is_empty()
        || (known_followable.len() == 1
            && after_slots.len() == 1
            && known_followable
                .contains(after_slots.iter().next().map(String::as_str).unwrap_or("")))
    {
        0
    } else {
        known_followable.len().min(after_slots.len())
    };
    let extra_after = after_slots.len().saturating_sub(usable_known);
    let mut min_new_blocks = names.len().max(extra_after);

    // J-G: if an unseen field needs a free block (not in `late`) and every named unseen block is
    // already in `late`, at least one additional free unseen block is needed.
    if has_unseen_fields && piece == 1 {
        let any_free_named = names
            .iter()
            .any(|n| !late.contains(&OpenSlot::Named(n.clone())));
        if !any_free_named {
            min_new_blocks = min_new_blocks.max(names.len().saturating_add(1));
        }
    }

    if total_steps.saturating_add(min_new_blocks) > MAX_FLOW_STEPS {
        return Err(format!(
            "flow picture requires at least {} steps (limit {MAX_FLOW_STEPS})",
            total_steps.saturating_add(min_new_blocks)
        ));
    }

    Ok(())
}

/// What this computer already knows about the run when judging a valid-form HTTP 200 answer.
#[derive(Debug, Clone, Default)]
pub struct LocalRunExpectation {
    /// Result word of the report just sent (e.g. `"done"`, `"stopped"`), if this answer is a reply
    /// to `POST /v1/runs/report`.
    pub reported_result: Option<String>,
    /// The `routes` object of the block whose result was just reported.
    pub reported_block_routes: Option<serde_json::Map<String, Value>>,
    /// Names of inputs supplied when the run started; no key in `state` may collide with these.
    pub run_input_names: BTreeSet<String>,
    /// Known input values supplied when the run started (for exact `if` branch evaluation).
    pub run_inputs: serde_json::Map<String, Value>,
    /// Known state field values at the time of the report (for exact `if` branch evaluation).
    pub reported_state: serde_json::Map<String, Value>,
    /// Outer loop counters that this computer already observed in `at_limit`.
    pub exhausted_outer_counters: BTreeSet<String>,
    /// Optional set of outer loop counters known to belong to the returned block (when empty,
    /// inferred from the returned block's `definition` / `settings`).
    pub known_outer_counters_in_block: BTreeSet<String>,
    /// Name of the block whose result was just reported (for `next_edges` tracking in `picture`).
    pub reported_block_name: Option<String>,
    /// Accumulated structural picture of blocks seen so far (`can_be_finished`, Tests B/H/I/J).
    pub picture: FlowPicture,
}

/// Result of comparing a valid-form HTTP 200 server answer against what this computer already
/// knows of the run. A contradiction NEVER ends the run automatically: the app uses nothing of
/// the answer, begins nothing new, keeps saved work + saved report, and shows the
/// `where_block_mismatch` card ("Look again" / "End the run").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnswerConsistencyOutcome {
    Consistent,
    ContradictionShowMismatchCard { reason: String },
}

/// Outcome of the real checked send loop (`send_report_checked` / `start_run_checked` /
/// `where_is_run_checked`), where EVERY 200 answer passes through `parse_blocks_v1_200_answer`,
/// `raw_server_fingerprint`, `check_server_answer_against_local_record`, and
/// `update_exhausted_outer_counters`, and `409 not_this_step` / `already_answered` automatically
/// queries `POST /v1/runs/where`.
#[derive(Debug, Clone, PartialEq)]
pub enum CheckedServerOutcome {
    /// Strict 200 parse and semantic consistency check both passed.
    Accepted {
        answer: Runs200Answer,
        raw_fingerprint: String,
    },
    /// Report received `409 not_this_step` or `409 already_answered` -> queried `POST /v1/runs/where`
    /// and received a consistent answer from `where`.
    RecoveredFromWhere {
        code: String,
        answer: Runs200Answer,
        raw_fingerprint: String,
    },
    /// Valid-form 200 answer contradicted local run knowledge: use nothing of the answer, keep
    /// saved work + saved report, and show the `where_block_mismatch` card (never auto-end).
    MismatchCard {
        reason: String,
        raw_fingerprint: String,
    },
    /// Transport retry, refusal, unknown run, 426, 401, 403, or unknown 200 shape.
    Call(RunsCallOutcome),
}

/// Error/non-accepted outcome from [`BlocksV1Client::start_run_checked`].
#[derive(Debug, Clone, PartialEq)]
pub enum RunsStartCheckedErr {
    MismatchCard {
        reason: String,
        raw_fingerprint: String,
    },
    Start(RunsStartOutcome),
}

#[derive(Default)]
struct RouteReach {
    allows_any_next_block: bool,
    goto_blocks: BTreeSet<String>,
    end_words: BTreeSet<String>,
    resets: BTreeSet<String>,
}

/// Evaluates a route `if` condition against `reported_state` and `run_inputs` using the server's
/// exact semantics (`is` uses exact JSON equality so `1` is NOT `true`; `at_least` compares
/// JSON numbers only, never booleans). Returns `None` when the referenced value is missing so
/// both branches stay possible.
fn eval_route_if_known(
    cond: &Value,
    reported_state: &serde_json::Map<String, Value>,
    run_inputs: &serde_json::Map<String, Value>,
) -> Option<bool> {
    let field = cond.get("field").and_then(Value::as_str)?;
    let val = reported_state
        .get(field)
        .or_else(|| run_inputs.get(field))?;
    if let Some(expected) = cond.get("is") {
        return Some(val == expected);
    }
    if let Some(at_least) = cond.get("at_least").and_then(Value::as_f64) {
        if val.is_boolean() {
            return Some(false);
        }
        return Some(val.as_f64().is_some_and(|n| n >= at_least));
    }
    None
}

fn collect_route_reach(
    val: &Value,
    exhausted_counters: &BTreeSet<String>,
    reported_state: &serde_json::Map<String, Value>,
    run_inputs: &serde_json::Map<String, Value>,
    out: &mut RouteReach,
    depth: u8,
) {
    if depth > 16 {
        return;
    }
    match val {
        Value::String(s) if s == "next" => {
            out.allows_any_next_block = true;
        }
        Value::String(s) => {
            out.goto_blocks.insert(s.clone());
        }
        Value::Object(obj) => {
            if let Some(cond) = obj.get("if") {
                match eval_route_if_known(cond, reported_state, run_inputs) {
                    Some(true) => {
                        if let Some(then_v) = obj.get("then") {
                            collect_route_reach(
                                then_v,
                                exhausted_counters,
                                reported_state,
                                run_inputs,
                                out,
                                depth + 1,
                            );
                        }
                    }
                    Some(false) => {
                        if let Some(else_v) = obj.get("else") {
                            collect_route_reach(
                                else_v,
                                exhausted_counters,
                                reported_state,
                                run_inputs,
                                out,
                                depth + 1,
                            );
                        }
                    }
                    None => {
                        if let Some(then_v) = obj.get("then") {
                            collect_route_reach(
                                then_v,
                                exhausted_counters,
                                reported_state,
                                run_inputs,
                                out,
                                depth + 1,
                            );
                        }
                        if let Some(else_v) = obj.get("else") {
                            collect_route_reach(
                                else_v,
                                exhausted_counters,
                                reported_state,
                                run_inputs,
                                out,
                                depth + 1,
                            );
                        }
                    }
                }
                return;
            }
            if let Some(then_v) = obj.get("then") {
                collect_route_reach(
                    then_v,
                    exhausted_counters,
                    reported_state,
                    run_inputs,
                    out,
                    depth + 1,
                );
                if let Some(else_v) = obj.get("else") {
                    collect_route_reach(
                        else_v,
                        exhausted_counters,
                        reported_state,
                        run_inputs,
                        out,
                        depth + 1,
                    );
                }
                return;
            }
            if let Some(loop_name) = obj.get("loop").and_then(Value::as_str) {
                if exhausted_counters.contains(loop_name) {
                    // Counter is already at limit: ONLY `else` is reachable; `reset`/`goto`/`end`
                    // on this exhausted loop node are unreachable.
                    if let Some(else_v) = obj.get("else") {
                        collect_route_reach(
                            else_v,
                            exhausted_counters,
                            reported_state,
                            run_inputs,
                            out,
                            depth + 1,
                        );
                    }
                    return;
                }
            }
            if let Some(resets) = obj.get("reset").and_then(Value::as_array) {
                for r in resets.iter().filter_map(Value::as_str) {
                    out.resets.insert(r.to_owned());
                }
            }
            if let Some(goto) = obj.get("goto").and_then(Value::as_str) {
                out.goto_blocks.insert(goto.to_owned());
            }
            if let Some(end) = obj.get("end").and_then(Value::as_str) {
                out.end_words.insert(end.to_owned());
            }
            if let Some(else_v) = obj.get("else") {
                collect_route_reach(
                    else_v,
                    exhausted_counters,
                    reported_state,
                    run_inputs,
                    out,
                    depth + 1,
                );
            }
        }
        _ => {}
    }
}

/// Collects every outer counter name appearing in `definition["routes"]` of `block`.
fn collect_block_route_counters(val: &Value, out: &mut BTreeSet<String>, depth: u8) {
    if depth > 16 {
        return;
    }
    let Some(obj) = val.as_object() else {
        return;
    };
    if let Some(loop_name) = obj.get("loop").and_then(Value::as_str) {
        out.insert(loop_name.to_owned());
    }
    if let Some(then_v) = obj.get("then") {
        collect_block_route_counters(then_v, out, depth + 1);
    }
    if let Some(else_v) = obj.get("else") {
        collect_block_route_counters(else_v, out, depth + 1);
    }
}

/// Updates `local.exhausted_outer_counters` after an accepted server answer:
/// 1. Removes every counter that ANY possible way of the reported result could have reset
///    (including behind an `if` whose branch isn't known), so a reset counter is never left stuck
///    in `exhausted_outer_counters` across intermediate blocks that don't name it.
/// 2. For every outer counter named in `new_block["definition"]["routes"]`, sets its membership
///    in `local.exhausted_outer_counters` to match `new_block["at_limit"]` exactly.
pub fn update_exhausted_outer_counters(
    local: &mut LocalRunExpectation,
    reported_result: Option<&str>,
    reported_block_routes: Option<&serde_json::Map<String, Value>>,
    new_block: Option<&Value>,
) {
    let mut via_next = false;
    if let (Some(res_word), Some(routes)) = (reported_result, reported_block_routes) {
        if let Some(route_val) = routes.get(res_word) {
            let mut possible_reach = RouteReach::default();
            collect_route_reach(
                route_val,
                &local.exhausted_outer_counters,
                &local.reported_state,
                &local.run_inputs,
                &mut possible_reach,
                0,
            );
            via_next = possible_reach.allows_any_next_block;
            for c in possible_reach.resets {
                local.exhausted_outer_counters.remove(&c);
            }
        }
    }
    if let Some(b) = new_block {
        let mut block_counters = BTreeSet::new();
        if let Some(routes) = b.pointer("/definition/routes").and_then(Value::as_object) {
            for r in routes.values() {
                collect_block_route_counters(r, &mut block_counters, 0);
            }
        }
        let at_limit: BTreeSet<&str> = b
            .get("at_limit")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        for c in block_counters {
            if at_limit.contains(c.as_str()) {
                local.exhausted_outer_counters.insert(c);
            } else {
                local.exhausted_outer_counters.remove(&c);
            }
        }
        if let Some(pb) = picture_block_from_wire(b) {
            if local.picture.first.is_none() {
                local.picture.first = Some(pb.stage_id.clone());
            }
            if via_next {
                if let Some(ref prev_block) = local.reported_block_name {
                    local
                        .picture
                        .next_edges
                        .insert(prev_block.clone(), pb.stage_id.clone());
                }
            }
            local.reported_block_name = Some(pb.stage_id.clone());
            local.picture.blocks.insert(pb.stage_id.clone(), pb);
        }
    }
}

fn stage_may_write(stage: &serde_json::Map<String, Value>) -> bool {
    stage.get("kind").and_then(Value::as_str) == Some("task")
        && !stage.contains_key("check")
        && matches!(
            stage.get("work").and_then(Value::as_str),
            Some("write_text" | "change_files")
        )
}

fn map_missing_partly(map: &Value) -> Option<String> {
    let stages = map.get("stages").and_then(Value::as_array)?;
    for s in stages {
        let Some(obj) = s.as_object() else {
            continue;
        };
        if stage_may_write(obj) {
            let has_partly_array = obj.get("partly").is_some_and(Value::is_array);
            if !has_partly_array {
                let sid = obj
                    .get("stage_id")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                return Some(sid.to_owned());
            }
        }
    }
    None
}

fn route_mentions_loop(val: &Value, counter: &str, depth: u8) -> bool {
    if depth > 16 {
        return false;
    }
    let Some(obj) = val.as_object() else {
        return false;
    };
    if obj.get("loop").and_then(Value::as_str) == Some(counter) {
        return true;
    }
    obj.get("then")
        .is_some_and(|v| route_mentions_loop(v, counter, depth + 1))
        || obj
            .get("else")
            .is_some_and(|v| route_mentions_loop(v, counter, depth + 1))
}

/// Mirrors `server.py:at_limit`: outer counters of a block are the `loop` names appearing inside
/// `definition["routes"]`.
fn block_mentions_counter(block: &Value, counter: &str) -> bool {
    block
        .pointer("/definition/routes")
        .and_then(Value::as_object)
        .is_some_and(|routes| routes.values().any(|w| route_mentions_loop(w, counter, 0)))
}

/// Checks a strictly parsed HTTP 200 answer against what this computer already knows about the
/// run (the 4 semantic checks beside `parse_blocks_v1_200_answer`):
/// 1. After a report, the answer must follow a reachable route of the reported result (`stopped`
///    only allows `Ended` with `"stopped"` or `"cancelled"`; `goto` restricts the next block;
///    `next` leaves the block name open; `Ended` requires `"cancelled"` or a reachable `end`).
/// 2. No key in `state` is an input of the run.
/// 3. Every `task` stage that may write (`write_text` or `change_files`, non-check) declares
///    `partly` as an array.
/// 4. Every used-up outer counter stays in `at_limit` unless a reachable route named it in `reset`
///    or the block's own `definition.routes` does not reference that counter.
pub fn check_server_answer_against_local_record(
    answer: &Runs200Answer,
    local: &LocalRunExpectation,
) -> AnswerConsistencyOutcome {
    let mut reach = RouteReach::default();
    if let Some(ref res_word) = local.reported_result {
        if res_word == "stopped" {
            match answer {
                Runs200Answer::Ended(v)
                    if matches!(
                        v.get("ended").and_then(Value::as_str),
                        Some("stopped" | "cancelled")
                    ) => {}
                _ => {
                    return AnswerConsistencyOutcome::ContradictionShowMismatchCard {
                        reason:
                            "after reporting `stopped`, server must end as `stopped` or `cancelled`"
                                .to_owned(),
                    };
                }
            }
        } else if let Some(route_val) = local
            .reported_block_routes
            .as_ref()
            .and_then(|routes| routes.get(res_word))
        {
            collect_route_reach(
                route_val,
                &local.exhausted_outer_counters,
                &local.reported_state,
                &local.run_inputs,
                &mut reach,
                0,
            );
            match answer {
                Runs200Answer::Ended(v) => {
                    let ended_word = v.get("ended").and_then(Value::as_str).unwrap_or("");
                    if ended_word != "cancelled" && !reach.end_words.contains(ended_word) {
                        return AnswerConsistencyOutcome::ContradictionShowMismatchCard {
                            reason: format!("reported `{res_word}` cannot end with `{ended_word}`"),
                        };
                    }
                }
                Runs200Answer::Block(b) => {
                    let blk_name = b.get("block").and_then(Value::as_str).unwrap_or("");
                    if !reach.allows_any_next_block && !reach.goto_blocks.contains(blk_name) {
                        return AnswerConsistencyOutcome::ContradictionShowMismatchCard {
                            reason: format!(
                                "reported `{res_word}` cannot move to block `{blk_name}`"
                            ),
                        };
                    }
                }
                _ => {}
            }
        } else {
            // Fail closed when a non-stopped report has no matching route on the reported block;
            // only `ended: "cancelled"` is still permitted (and still subject to Check 2 below).
            let is_cancelled = matches!(
                answer,
                Runs200Answer::Ended(v)
                    if v.get("ended").and_then(Value::as_str) == Some("cancelled")
            );
            if !is_cancelled {
                return AnswerConsistencyOutcome::ContradictionShowMismatchCard {
                    reason: format!(
                        "reported `{res_word}` has no known route on the reported block"
                    ),
                };
            }
        }
    }

    // Check 2: no key in `state` is an input of the run, and in piece 1 no state field is `null`
    // (Test C: only an `id` field in piece 2+ may be null).
    let state_obj = match answer {
        Runs200Answer::Block(v) | Runs200Answer::Ended(v) => {
            v.get("state").and_then(Value::as_object)
        }
        _ => None,
    };
    let answer_piece = match answer {
        Runs200Answer::Block(v) | Runs200Answer::Ended(v) => {
            v.get("piece").and_then(Value::as_u64).unwrap_or(1) as u32
        }
        _ => 1,
    };
    if let Some(st) = state_obj {
        for (key, val) in st {
            if local.run_input_names.contains(key) {
                return AnswerConsistencyOutcome::ContradictionShowMismatchCard {
                    reason: format!("state key `{key}` collides with a run input name"),
                };
            }
            if answer_piece == 1 && val.is_null() {
                return AnswerConsistencyOutcome::ContradictionShowMismatchCard {
                    reason: format!("state field `{key}` is null in piece 1"),
                };
            }
        }
    }

    // Checks 3, 4 & 5 apply to returned blocks.
    if let Runs200Answer::Block(b) = answer {
        // Test J: words for a button the question doesn't have are refused at once, even while
        // other blocks are still open.
        if let Some(texts) = b.get("texts").and_then(Value::as_object) {
            for (q, t) in texts {
                let opts: BTreeSet<&str> = t
                    .get("options")
                    .and_then(Value::as_object)
                    .map(|m| m.keys().map(String::as_str).collect())
                    .or_else(|| {
                        t.get("options")
                            .and_then(Value::as_array)
                            .map(|a| a.iter().filter_map(Value::as_str).collect())
                    })
                    .unwrap_or_default();
                let words_keys: Vec<&str> = t
                    .get("words")
                    .and_then(Value::as_object)
                    .map(|m| m.keys().map(String::as_str).collect())
                    .or_else(|| {
                        t.get("words")
                            .and_then(Value::as_array)
                            .map(|a| a.iter().filter_map(Value::as_str).collect())
                    })
                    .unwrap_or_default();
                for w in words_keys {
                    if !opts.contains(w) {
                        return AnswerConsistencyOutcome::ContradictionShowMismatchCard {
                            reason: format!(
                                "question `{q}` has words for button `{w}` not in options"
                            ),
                        };
                    }
                }
            }
        }

        // Ported `can_be_finished` + 3,000-step limit check (Tests B, H, I, J A–I), including
        // the newly observed `next` edge from `local.reported_block_name` -> `pb.stage_id` (J-E).
        if let Some(pb) = picture_block_from_wire(b) {
            let mut candidate_pic = local.picture.clone();
            if candidate_pic.first.is_none() {
                candidate_pic.first = Some(pb.stage_id.clone());
            }
            if reach.allows_any_next_block {
                if let Some(ref prev_block) = local.reported_block_name {
                    candidate_pic
                        .next_edges
                        .insert(prev_block.clone(), pb.stage_id.clone());
                }
            }
            candidate_pic.blocks.insert(pb.stage_id.clone(), pb);
            let all_fields: BTreeSet<String> = state_obj
                .map(|m| m.keys().cloned().collect())
                .unwrap_or_default();
            if let Err(reason) = check_flow_picture(&candidate_pic, &all_fields, answer_piece) {
                return AnswerConsistencyOutcome::ContradictionShowMismatchCard { reason };
            }
        }
        if let Some(inside) = b.pointer("/definition/inside") {
            if let Some(sid) = map_missing_partly(inside) {
                return AnswerConsistencyOutcome::ContradictionShowMismatchCard {
                    reason: format!("writing task stage `{sid}` is missing `partly`"),
                };
            }
        }
        if let Some(parts) = b.get("parts").and_then(Value::as_object) {
            for (part_name, part_map) in parts {
                if let Some(sid) = map_missing_partly(part_map) {
                    return AnswerConsistencyOutcome::ContradictionShowMismatchCard {
                        reason: format!(
                            "writing task stage `{part_name}/{sid}` is missing `partly`"
                        ),
                    };
                }
            }
        }

        let at_limit: BTreeSet<&str> = b
            .get("at_limit")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        for counter in &local.exhausted_outer_counters {
            if reach.resets.contains(counter) {
                continue;
            }
            let block_has_counter = local.known_outer_counters_in_block.contains(counter)
                || block_mentions_counter(b, counter);
            if block_has_counter && !at_limit.contains(counter.as_str()) {
                return AnswerConsistencyOutcome::ContradictionShowMismatchCard {
                    reason: format!(
                        "exhausted outer counter `{counter}` missing from `at_limit` without reset"
                    ),
                };
            }
        }
    }

    AnswerConsistencyOutcome::Consistent
}

/// Caller-side guard required by CONTRACT §10 before acting on [`RunsStartOutcome::FallBackToOldWay`]:
/// falling back to the old start path is permitted ONLY when the flow's catalog entry has NO
/// `form_version`.
pub const fn can_fall_back_to_old_way(
    outcome: &RunsStartOutcome,
    catalog_entry_has_form_version: bool,
) -> bool {
    matches!(outcome, RunsStartOutcome::FallBackToOldWay) && !catalog_entry_has_form_version
}

/// Returns `true` ONLY for known `(status, code)` refusal pairs from `wrong-messages.json`.
fn is_known_refusal_pair(status: u16, code: &str) -> bool {
    matches!(
        (status, code),
        (400, "unknown_field" | "invalid_state" | "invalid_result")
            | (404, "no_block_version")
            | (
                409,
                "other_computer"
                    | "not_built_yet"
                    | "run_id_taken"
                    | "withdrawn"
                    | "other_form_version"
                    | "other_way"
                    | "not_this_step"
                    | "already_answered"
            )
    )
}

/// Parses a numeric `Retry-After` HTTP header (seconds) into milliseconds.
fn parse_retry_after_ms(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let raw = headers.get("retry-after")?.to_str().ok()?.trim();
    raw.parse::<u64>()
        .ok()
        .map(|secs| secs.saturating_mul(1000))
}

/// Strips `blocks_v1` from a comma-separated capability header list.
fn strip_blocks_v1_capability(caps: &str) -> String {
    caps.split(',')
        .map(str::trim)
        .filter(|tok| !tok.is_empty() && *tok != "blocks_v1")
        .collect::<Vec<_>>()
        .join(",")
}

/// Ensures `blocks_v1` is present in a comma-separated capability header list.
fn with_blocks_v1_capability(caps: Option<&str>) -> String {
    let mut parts: Vec<&str> = caps
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|tok| !tok.is_empty())
        .collect();
    if !parts.contains(&"blocks_v1") {
        parts.push("blocks_v1");
    }
    parts.join(",")
}

/// Hardened HTTP client for `blocks.v1` endpoints and capabilities-gated `/v1/workflows/active`.
#[derive(Debug, Clone)]
pub struct BlocksV1Client {
    base_url: String,
    http: reqwest::Client,
    client_capabilities_header: Option<String>,
    supported_piece: u32,
    auth: RequestAuth,
}

impl BlocksV1Client {
    /// Creates a client using [`HttpSettings::default()`] (10 s connect, 60 s request, no
    /// redirects, HTTPS required for non-loopback).
    pub fn new(
        base_url: impl Into<String>,
        client_capabilities_header: Option<String>,
        supported_piece: u32,
    ) -> BrainResult<Self> {
        Self::with_http_settings(
            base_url,
            client_capabilities_header,
            supported_piece,
            &HttpSettings::default(),
        )
    }

    /// Creates a client with explicit [`HttpSettings`] (e.g. shorter timeout in tests).
    pub fn with_http_settings(
        base_url: impl Into<String>,
        client_capabilities_header: Option<String>,
        supported_piece: u32,
        settings: &HttpSettings,
    ) -> BrainResult<Self> {
        let normalized = base_url.into().trim_end_matches('/').to_owned();
        validate_brain_url(&normalized, settings.allow_insecure_http)?;
        let http = build_http(settings)?;
        Ok(Self {
            base_url: normalized,
            http,
            client_capabilities_header,
            supported_piece,
            auth: RequestAuth::default(),
        })
    }

    /// Attaches seat bearer token and per-request `(method, path)`-bound DPoP signer.
    #[must_use]
    pub fn with_auth(mut self, auth: RequestAuth) -> Self {
        self.auth = auth;
        self
    }

    /// Returns whether a live `dynamic_auth` provider is attached.
    pub fn has_dynamic_auth(&self) -> bool {
        self.auth.dynamic_auth.is_some()
    }

    /// Reads the live signed-in identity from the attached `dynamic_auth` provider, if any (BB9).
    pub fn live_signed_in_identity(&self) -> Option<String> {
        self.auth
            .dynamic_auth
            .as_ref()
            .and_then(|d| d.signed_in_identity())
    }

    /// Applies capability and fresh per-request auth headers (U7). Returns `Err(())` when a
    /// `dynamic_auth` provider is attached and reports that the person is signed out.
    async fn apply_headers(
        &self,
        mut req: reqwest::RequestBuilder,
        method: &str,
        path: &str,
        advertise_blocks_v1: bool,
        require_dynamic_auth: bool,
        expected_seat: Option<&str>,
    ) -> Result<(reqwest::RequestBuilder, Option<String>), ()> {
        if advertise_blocks_v1 {
            let caps = with_blocks_v1_capability(self.client_capabilities_header.as_deref());
            if !caps.is_empty() {
                req = req.header(CLIENT_CAPABILITIES_HEADER, caps);
            }
        } else if let Some(caps) = &self.client_capabilities_header {
            let stripped = strip_blocks_v1_capability(caps);
            if !stripped.is_empty() {
                req = req.header(CLIENT_CAPABILITIES_HEADER, stripped);
            }
        }
        let mut used_bearer: Option<String> = None;
        if let Some(dyn_auth) = &self.auth.dynamic_auth {
            match dyn_auth
                .auth_headers_for_account(method, path, expected_seat)
                .await
            {
                Some((bearer, dpop)) => {
                    req = req.header("authorization", format!("Bearer {bearer}"));
                    req = req.header(DPOP_HEADER, dpop);
                    used_bearer = Some(bearer);
                }
                None if require_dynamic_auth => return Err(()),
                None => {}
            }
        } else {
            if let Some(bearer) = &self.auth.bearer_token {
                req = req.header("authorization", format!("Bearer {bearer}"));
            }
            if let Some(signer) = &self.auth.dpop_signer {
                req = req.header(DPOP_HEADER, signer(method, path));
            }
        }
        Ok((req, used_bearer))
    }

    /// Probes the server's capabilities fresh on this connection (never cached).
    /// Returns [`ServerBlocksSupport::Unreadable`] if the endpoint fails, redirects, times out,
    /// or returns invalid JSON.
    pub async fn probe_server_capabilities(&self) -> ServerBlocksSupport {
        let url = format!("{}{}", self.base_url, runs_paths::CAPABILITIES);
        let Ok((req, _)) = self
            .apply_headers(
                self.http.get(&url),
                "GET",
                runs_paths::CAPABILITIES,
                self.supported_piece >= 1,
                false,
                None,
            )
            .await
        else {
            return ServerBlocksSupport::Unreadable;
        };
        let resp = match req.send().await {
            Ok(r) => r,
            Err(_) => return ServerBlocksSupport::Unreadable,
        };
        if !resp.status().is_success() {
            return if resp.status().as_u16() == 404 {
                ServerBlocksSupport::NotSupported
            } else {
                ServerBlocksSupport::Unreadable
            };
        }
        let body: Value = match resp.json().await {
            Ok(v) => v,
            Err(_) => return ServerBlocksSupport::Unreadable,
        };
        let Some(arr) = body.get("capabilities").and_then(Value::as_array) else {
            return ServerBlocksSupport::Unreadable;
        };
        if arr.iter().any(|v| v.as_str() == Some("blocks_v1")) {
            ServerBlocksSupport::Supported
        } else {
            ServerBlocksSupport::NotSupported
        }
    }

    /// Probes capabilities fresh on this connection and then calls `POST /v1/workflows/active`.
    /// Sends BOTH `blocks_v1` in `x-tamma-client-capabilities` AND `"blocks_v1": true` +
    /// `"computer"` in the body ONLY when `supported_piece >= 1` AND the server advertises
    /// `blocks_v1`. Preserves missing `runs` as `None` (never an empty list).
    pub async fn active_runs_fresh(
        &self,
        base: &ActiveRunsRequest,
        computer_id: &str,
    ) -> BrainResult<(ServerBlocksSupport, ActiveRunsListed)> {
        let support = self.probe_server_capabilities().await;
        let listed = self.active_runs_gated(base, support, computer_id).await?;
        Ok((support, listed))
    }

    /// Calls `POST /v1/workflows/active`, gating BOTH header and body fields on
    /// `self.supported_piece >= 1 && server_support == ServerBlocksSupport::Supported`.
    pub async fn active_runs_gated(
        &self,
        base: &ActiveRunsRequest,
        server_support: ServerBlocksSupport,
        computer_id: &str,
    ) -> BrainResult<ActiveRunsListed> {
        let send_blocks =
            self.supported_piece >= 1 && server_support == ServerBlocksSupport::Supported;
        let mut map = serde_json::Map::new();
        if let Some(d) = &base.device_id {
            map.insert("device_id".into(), Value::String(d.clone()));
        }
        if let Some(t) = &base.thread_id {
            map.insert("thread_id".into(), Value::String(t.clone()));
        }
        if let Some(p) = &base.project_id {
            map.insert("project_id".into(), Value::String(p.clone()));
        }
        if send_blocks {
            map.insert("blocks_v1".into(), Value::Bool(true));
            map.insert("computer".into(), Value::String(computer_id.to_owned()));
        }
        let url = format!("{}{}", self.base_url, runs_paths::ACTIVE);
        let (req, _) = self
            .apply_headers(
                self.http.post(&url).json(&Value::Object(map)),
                "POST",
                runs_paths::ACTIVE,
                send_blocks,
                true,
                None,
            )
            .await
            .map_err(|()| BrainClientError::Api {
                status: 401,
                code: None,
                message: "sign in required".to_owned(),
                retry_after_ms: None,
            })?;
        let resp = req
            .send()
            .await
            .map_err(|e| BrainClientError::Transport(e.to_string()))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(BrainClientError::Api {
                status: status.as_u16(),
                code: None,
                message: resp.text().await.unwrap_or_default(),
                retry_after_ms: None,
            });
        }
        let raw: Value = resp
            .json()
            .await
            .map_err(|e| BrainClientError::Protocol(e.to_string()))?;
        let Some(raw_obj) = raw.as_object() else {
            return Err(BrainClientError::Protocol(
                "unknown_answer_shape in active runs response".to_owned(),
            ));
        };
        let has_blocks_fields =
            raw_obj.contains_key("blocks_v1_runs") || raw_obj.contains_key("more");
        let runs = match raw_obj.get("runs") {
            Some(v) => match v.as_array() {
                Some(arr) => Some(arr.clone()),
                None => {
                    return Err(BrainClientError::Protocol(
                        "unknown_answer_shape: `runs` must be an array".to_owned(),
                    ));
                }
            },
            None => None,
        };
        let blocks_v1_runs = if has_blocks_fields {
            // Reject any unknown top-level key (e.g. `ended: null`) while preserving recognized
            // legacy `ActiveRunsResponse` fields (`protocol_version`, `runs`).
            let has_unknown_key = raw_obj.keys().any(|k| {
                !matches!(
                    k.as_str(),
                    "protocol_version" | "runs" | "blocks_v1_runs" | "more"
                )
            });
            let bad_proto_ver = raw_obj
                .get("protocol_version")
                .is_some_and(|v| !is_non_empty_str(v));
            if has_unknown_key || bad_proto_ver {
                return Err(BrainClientError::Protocol(
                    "unknown_answer_shape in blocks_v1 open runs list".to_owned(),
                ));
            }
            let mut list_only = serde_json::Map::new();
            if let Some(v) = raw_obj.get("blocks_v1_runs") {
                list_only.insert("blocks_v1_runs".into(), v.clone());
            }
            if let Some(v) = raw_obj.get("more") {
                list_only.insert("more".into(), v.clone());
            }
            match parse_blocks_v1_200_answer(
                Runs200Endpoint::OpenRunsList,
                &Value::Object(list_only),
            ) {
                Ok(Runs200Answer::OpenRunsList { runs, .. }) => Some(runs),
                _ => {
                    return Err(BrainClientError::Protocol(
                        "unknown_answer_shape in blocks_v1 open runs list".to_owned(),
                    ));
                }
            }
        } else {
            None
        };
        Ok(ActiveRunsListed {
            runs,
            blocks_v1_runs,
            raw,
        })
    }

    /// Calls `POST /v1/runs/start`.
    pub async fn start_run(&self, req: &RunsStartRequest, was_ever_sent: bool) -> RunsStartOutcome {
        self.start_run_for_seat(req, was_ever_sent, None).await
    }

    /// Calls `POST /v1/runs/start`, binding per-request `dynamic_auth` to `expected_seat` (BB9).
    pub async fn start_run_for_seat(
        &self,
        req: &RunsStartRequest,
        was_ever_sent: bool,
        expected_seat: Option<&str>,
    ) -> RunsStartOutcome {
        let url = format!("{}{}", self.base_url, runs_paths::START);
        let resp = {
            let Ok((http_req, used_bearer)) = self
                .apply_headers(
                    self.http.post(&url).json(req),
                    "POST",
                    runs_paths::START,
                    self.supported_piece >= 1,
                    true,
                    expected_seat,
                )
                .await
            else {
                return RunsStartOutcome::ReauthRequired;
            };
            let first_resp = match http_req.send().await {
                Ok(r) => r,
                Err(_) => {
                    return RunsStartOutcome::RetryAskAgain {
                        retry_after_ms: None,
                    }
                }
            };
            // X9: on HTTP 401, attempt a single silent seat renewal via `on_unauthorized` and
            // retry ONCE with fresh headers before returning `ReauthRequired`.
            if first_resp.status().as_u16() == 401 {
                if let (Some(dyn_auth), Some(failed_bearer)) =
                    (self.auth.dynamic_auth.as_ref(), used_bearer.as_deref())
                {
                    if dyn_auth.on_unauthorized(failed_bearer).await {
                        let Ok((retry_req, _)) = self
                            .apply_headers(
                                self.http.post(&url).json(req),
                                "POST",
                                runs_paths::START,
                                self.supported_piece >= 1,
                                true,
                                expected_seat,
                            )
                            .await
                        else {
                            return RunsStartOutcome::ReauthRequired;
                        };
                        match retry_req.send().await {
                            Ok(r) => r,
                            Err(_) => {
                                return RunsStartOutcome::RetryAskAgain {
                                    retry_after_ms: None,
                                }
                            }
                        }
                    } else {
                        first_resp
                    }
                } else {
                    first_resp
                }
            } else {
                first_resp
            }
        };
        let status = resp.status().as_u16();
        let retry_after_ms = parse_retry_after_ms(resp.headers());
        if (200..300).contains(&status) {
            return match resp.json::<Value>().await {
                Ok(v) => match parse_blocks_v1_200_answer(Runs200Endpoint::Start, &v) {
                    Ok(Runs200Answer::Block(b)) => RunsStartOutcome::Block(b),
                    Ok(Runs200Answer::Ended(e)) => RunsStartOutcome::Ended(e),
                    _ => RunsStartOutcome::UnknownAnswerShape,
                },
                Err(_) => RunsStartOutcome::RetryAskAgain {
                    retry_after_ms: None,
                },
            };
        }
        if status == 401 {
            return RunsStartOutcome::ReauthRequired;
        }
        if status == 426 {
            return RunsStartOutcome::UpgradeRequired426;
        }
        if matches!(status, 300..=399 | 408 | 429 | 500..=599) {
            return RunsStartOutcome::RetryAskAgain { retry_after_ms };
        }
        // Read the full response body first so a transport/timeout failure during body read
        // NEVER gets mistaken for a missing error code (and never triggers legacy fallback).
        let Ok(bytes) = resp.bytes().await else {
            return RunsStartOutcome::RetryAskAgain { retry_after_ms };
        };
        let code = serde_json::from_slice::<RunsErrorBody>(&bytes)
            .ok()
            .map(|e| e.code)
            .filter(|c| !c.is_empty());
        match (status, code.as_deref()) {
            (403, Some("ENTITLEMENT.TAMMA_AI_REQUIRED")) => RunsStartOutcome::SubscriptionRequired,
            (404, Some("no_block_version")) => RunsStartOutcome::FallBackToOldWay,
            (404, None) if !was_ever_sent => RunsStartOutcome::FallBackToOldWay,
            (404, None) => RunsStartOutcome::RetryAskAgain {
                retry_after_ms: None,
            },
            (st, Some(c)) if is_known_refusal_pair(st, c) => RunsStartOutcome::Refused {
                status: st,
                code: c.to_owned(),
            },
            _ => RunsStartOutcome::RetryAskAgain { retry_after_ms },
        }
    }

    async fn post_run_endpoint<T: Serialize>(
        &self,
        path: &str,
        endpoint: Runs200Endpoint,
        body: &T,
        expected_seat: Option<&str>,
    ) -> RunsCallOutcome {
        let url = format!("{}{}", self.base_url, path);
        let resp = {
            let Ok((http_req, used_bearer)) = self
                .apply_headers(
                    self.http.post(&url).json(body),
                    "POST",
                    path,
                    self.supported_piece >= 1,
                    true,
                    expected_seat,
                )
                .await
            else {
                return RunsCallOutcome::ReauthRequired;
            };
            let first_resp = match http_req.send().await {
                Ok(r) => r,
                Err(_) => {
                    return RunsCallOutcome::RetryAskAgain {
                        retry_after_ms: None,
                    }
                }
            };
            // X9: on HTTP 401, attempt a single silent seat renewal via `on_unauthorized` and
            // retry ONCE with fresh headers before returning `ReauthRequired`.
            if first_resp.status().as_u16() == 401 {
                if let (Some(dyn_auth), Some(failed_bearer)) =
                    (self.auth.dynamic_auth.as_ref(), used_bearer.as_deref())
                {
                    if dyn_auth.on_unauthorized(failed_bearer).await {
                        let Ok((retry_req, _)) = self
                            .apply_headers(
                                self.http.post(&url).json(body),
                                "POST",
                                path,
                                self.supported_piece >= 1,
                                true,
                                expected_seat,
                            )
                            .await
                        else {
                            return RunsCallOutcome::ReauthRequired;
                        };
                        match retry_req.send().await {
                            Ok(r) => r,
                            Err(_) => {
                                return RunsCallOutcome::RetryAskAgain {
                                    retry_after_ms: None,
                                }
                            }
                        }
                    } else {
                        first_resp
                    }
                } else {
                    first_resp
                }
            } else {
                first_resp
            }
        };
        let status = resp.status().as_u16();
        let retry_after_ms = parse_retry_after_ms(resp.headers());
        if (200..300).contains(&status) {
            return match resp.json::<Value>().await {
                Ok(v) => match parse_blocks_v1_200_answer(endpoint, &v) {
                    Ok(_) => RunsCallOutcome::Ok(v),
                    Err(_) => RunsCallOutcome::UnknownAnswerShape,
                },
                Err(_) => RunsCallOutcome::RetryAskAgain {
                    retry_after_ms: None,
                },
            };
        }
        if status == 401 {
            return RunsCallOutcome::ReauthRequired;
        }
        if status == 426 {
            return RunsCallOutcome::UpgradeRequired426;
        }
        if matches!(status, 300..=399 | 408 | 429 | 500..=599) {
            return RunsCallOutcome::RetryAskAgain { retry_after_ms };
        }
        let Ok(bytes) = resp.bytes().await else {
            return RunsCallOutcome::RetryAskAgain { retry_after_ms };
        };
        let code = serde_json::from_slice::<RunsErrorBody>(&bytes)
            .ok()
            .map(|e| e.code)
            .filter(|c| !c.is_empty());
        match (status, code.as_deref()) {
            (403, Some("ENTITLEMENT.TAMMA_AI_REQUIRED")) => RunsCallOutcome::SubscriptionRequired,
            (404, Some("unknown_run")) => RunsCallOutcome::UnknownRun,
            (409, Some(c @ ("not_this_step" | "already_answered"))) => {
                RunsCallOutcome::AskWhere { code: c.to_owned() }
            }
            (st, Some(c)) if is_known_refusal_pair(st, c) => RunsCallOutcome::Refused {
                status: st,
                code: c.to_owned(),
            },
            _ => RunsCallOutcome::RetryAskAgain { retry_after_ms },
        }
    }

    /// Calls `POST /v1/runs/report`.
    pub async fn report_block(&self, req: &RunsReportRequest) -> RunsCallOutcome {
        self.report_block_for_seat(req, None).await
    }

    /// Calls `POST /v1/runs/report`, binding per-request `dynamic_auth` to `expected_seat` (BB9).
    pub async fn report_block_for_seat(
        &self,
        req: &RunsReportRequest,
        expected_seat: Option<&str>,
    ) -> RunsCallOutcome {
        self.post_run_endpoint(
            runs_paths::REPORT,
            Runs200Endpoint::Report,
            req,
            expected_seat,
        )
        .await
    }

    /// Calls `POST /v1/runs/where`.
    pub async fn where_is_run(&self, req: &RunsWhereRequest) -> RunsCallOutcome {
        self.where_is_run_for_seat(req, None).await
    }

    /// Calls `POST /v1/runs/where`, binding per-request `dynamic_auth` to `expected_seat` (BB9).
    pub async fn where_is_run_for_seat(
        &self,
        req: &RunsWhereRequest,
        expected_seat: Option<&str>,
    ) -> RunsCallOutcome {
        self.post_run_endpoint(
            runs_paths::WHERE,
            Runs200Endpoint::Where,
            req,
            expected_seat,
        )
        .await
    }

    /// Calls `POST /v1/runs/start` through the single checked 200-answer gate
    /// (`raw_server_fingerprint` + `check_server_answer_against_local_record` +
    /// `update_exhausted_outer_counters`).
    pub async fn start_run_checked(
        &self,
        req: &RunsStartRequest,
        was_ever_sent: bool,
        local: &mut LocalRunExpectation,
    ) -> std::result::Result<(Runs200Answer, String), RunsStartCheckedErr> {
        self.start_run_checked_for_seat(req, was_ever_sent, local, None)
            .await
    }

    /// Variant of [`Self::start_run_checked`] binding per-request `dynamic_auth` to `expected_seat` (BB9).
    pub async fn start_run_checked_for_seat(
        &self,
        req: &RunsStartRequest,
        was_ever_sent: bool,
        local: &mut LocalRunExpectation,
        expected_seat: Option<&str>,
    ) -> std::result::Result<(Runs200Answer, String), RunsStartCheckedErr> {
        let mut check_local = local.clone();
        check_local.reported_result = None;
        if let Some(obj) = req.inputs.as_object() {
            check_local.run_inputs = obj.clone();
            check_local.run_input_names = obj.keys().cloned().collect();
        }
        match self
            .start_run_for_seat(req, was_ever_sent, expected_seat)
            .await
        {
            RunsStartOutcome::Block(raw_val) => {
                let raw_fingerprint = raw_server_fingerprint(&raw_val);
                let parsed = Runs200Answer::Block(raw_val);
                match check_server_answer_against_local_record(&parsed, &check_local) {
                    AnswerConsistencyOutcome::ContradictionShowMismatchCard { reason } => {
                        Err(RunsStartCheckedErr::MismatchCard {
                            reason,
                            raw_fingerprint,
                        })
                    }
                    AnswerConsistencyOutcome::Consistent => {
                        local.run_inputs = check_local.run_inputs;
                        local.run_input_names = check_local.run_input_names;
                        if let Runs200Answer::Block(ref b) = parsed {
                            update_exhausted_outer_counters(local, None, None, Some(b));
                        }
                        Ok((parsed, raw_fingerprint))
                    }
                }
            }
            RunsStartOutcome::Ended(raw_val) => {
                let raw_fingerprint = raw_server_fingerprint(&raw_val);
                let parsed = Runs200Answer::Ended(raw_val);
                match check_server_answer_against_local_record(&parsed, &check_local) {
                    AnswerConsistencyOutcome::ContradictionShowMismatchCard { reason } => {
                        Err(RunsStartCheckedErr::MismatchCard {
                            reason,
                            raw_fingerprint,
                        })
                    }
                    AnswerConsistencyOutcome::Consistent => {
                        local.run_inputs = check_local.run_inputs;
                        local.run_input_names = check_local.run_input_names;
                        Ok((parsed, raw_fingerprint))
                    }
                }
            }
            other => Err(RunsStartCheckedErr::Start(other)),
        }
    }

    /// Calls `POST /v1/runs/report` through the single checked send loop:
    /// 1. Computes `raw_server_fingerprint` on every raw 200 answer before any cleaning.
    /// 2. Parses strictly via `parse_blocks_v1_200_answer` and checks semantic consistency via
    ///    `check_server_answer_against_local_record` (contradiction -> `MismatchCard`, never
    ///    auto-ending).
    /// 3. Updates `local.exhausted_outer_counters` on accepted answers via
    ///    `update_exhausted_outer_counters`.
    /// 4. On `409 not_this_step` or `409 already_answered` (`AskWhere`), automatically queries
    ///    `POST /v1/runs/where` and runs the same strict parse + fingerprint + semantic check.
    pub async fn send_report_checked(
        &self,
        req: &RunsReportRequest,
        local: &mut LocalRunExpectation,
    ) -> CheckedServerOutcome {
        self.send_report_checked_guarded(req, local, || true).await
    }

    /// Variant of [`Self::send_report_checked`] that invokes `allow_recovery_where` before
    /// sending a conflict-recovery `/where` call so dynamic account switches never send `/where`
    /// under another account's credentials (Z5).
    pub async fn send_report_checked_guarded<F>(
        &self,
        req: &RunsReportRequest,
        local: &mut LocalRunExpectation,
        allow_recovery_where: F,
    ) -> CheckedServerOutcome
    where
        F: FnOnce() -> bool,
    {
        self.send_report_checked_guarded_for_seat(req, local, None, allow_recovery_where)
            .await
    }

    /// Variant of [`Self::send_report_checked_guarded`] binding per-request `dynamic_auth` to
    /// `expected_seat` (BB9).
    pub async fn send_report_checked_guarded_for_seat<F>(
        &self,
        req: &RunsReportRequest,
        local: &mut LocalRunExpectation,
        expected_seat: Option<&str>,
        allow_recovery_where: F,
    ) -> CheckedServerOutcome
    where
        F: FnOnce() -> bool,
    {
        let mut check_local = local.clone();
        check_local.reported_result = Some(req.result.clone());
        if let Some(obj) = req.state.as_object() {
            check_local.reported_state = obj.clone();
        }
        match self.report_block_for_seat(req, expected_seat).await {
            RunsCallOutcome::Ok(raw_val) => {
                let raw_fingerprint = raw_server_fingerprint(&raw_val);
                let Ok(parsed) = parse_blocks_v1_200_answer(Runs200Endpoint::Report, &raw_val)
                else {
                    return CheckedServerOutcome::Call(RunsCallOutcome::UnknownAnswerShape);
                };
                match check_server_answer_against_local_record(&parsed, &check_local) {
                    AnswerConsistencyOutcome::ContradictionShowMismatchCard { reason } => {
                        CheckedServerOutcome::MismatchCard {
                            reason,
                            raw_fingerprint,
                        }
                    }
                    AnswerConsistencyOutcome::Consistent => {
                        let new_block = match &parsed {
                            Runs200Answer::Block(b) => Some(b),
                            _ => None,
                        };
                        let routes_snapshot = check_local.reported_block_routes.clone();
                        local.reported_state = check_local.reported_state;
                        update_exhausted_outer_counters(
                            local,
                            Some(&req.result),
                            routes_snapshot.as_ref(),
                            new_block,
                        );
                        CheckedServerOutcome::Accepted {
                            answer: parsed,
                            raw_fingerprint,
                        }
                    }
                }
            }
            RunsCallOutcome::AskWhere { code } => {
                if !allow_recovery_where() {
                    return CheckedServerOutcome::Call(RunsCallOutcome::ReauthRequired);
                }
                let where_req = RunsWhereRequest {
                    run_id: req.run_id.clone(),
                };
                match self.where_is_run_for_seat(&where_req, expected_seat).await {
                    RunsCallOutcome::Ok(raw_val) => {
                        Self::validate_and_apply_where_answer(raw_val, local, Some(req), Some(code))
                    }
                    other => CheckedServerOutcome::Call(other),
                }
            }
            other => CheckedServerOutcome::Call(other),
        }
    }

    /// Single shared validator + counter-reset updater for BOTH 409 recovery inside
    /// [`Self::send_report_checked`] and restart recovery inside
    /// [`Self::where_is_run_checked_with_pending_report`] (U5).
    ///
    /// When `pending_report` is `Some(rep)` and `where` advanced past `rep.number` (or ended),
    /// validates the server answer against `rep.result` and `rep.state` and applies any outer
    /// counter resets declared by `rep.result`'s route so a healthy run after restart is never
    /// flagged as a mismatch.
    fn validate_and_apply_where_answer(
        raw_val: Value,
        local: &mut LocalRunExpectation,
        pending_report: Option<&RunsReportRequest>,
        recovered_code: Option<String>,
    ) -> CheckedServerOutcome {
        let raw_fingerprint = raw_server_fingerprint(&raw_val);
        let Ok(parsed) = parse_blocks_v1_200_answer(Runs200Endpoint::Where, &raw_val) else {
            return CheckedServerOutcome::Call(RunsCallOutcome::UnknownAnswerShape);
        };
        let advanced_past_reported = match (pending_report, &parsed) {
            (Some(_), Runs200Answer::Ended(_)) => true,
            (Some(rep), Runs200Answer::Block(b)) => b
                .get("number")
                .and_then(Value::as_u64)
                .is_some_and(|n| n > rep.number),
            _ => false,
        };
        let mut check_local = local.clone();
        if let (Some(rep), true) = (pending_report, advanced_past_reported) {
            check_local.reported_result = Some(rep.result.clone());
            if let Some(obj) = rep.state.as_object() {
                check_local.reported_state = obj.clone();
            }
        } else {
            check_local.reported_result = None;
        }
        match check_server_answer_against_local_record(&parsed, &check_local) {
            AnswerConsistencyOutcome::ContradictionShowMismatchCard { reason } => {
                CheckedServerOutcome::MismatchCard {
                    reason,
                    raw_fingerprint,
                }
            }
            AnswerConsistencyOutcome::Consistent => {
                let new_block = match &parsed {
                    Runs200Answer::Block(b) => Some(b),
                    _ => None,
                };
                let routes_snapshot = check_local.reported_block_routes.clone();
                if let (Some(rep), true) = (pending_report, advanced_past_reported) {
                    local.reported_state = check_local.reported_state;
                    update_exhausted_outer_counters(
                        local,
                        Some(&rep.result),
                        routes_snapshot.as_ref(),
                        new_block,
                    );
                } else {
                    update_exhausted_outer_counters(local, None, None, new_block);
                }
                match recovered_code {
                    Some(code) => CheckedServerOutcome::RecoveredFromWhere {
                        code,
                        answer: parsed,
                        raw_fingerprint,
                    },
                    None => CheckedServerOutcome::Accepted {
                        answer: parsed,
                        raw_fingerprint,
                    },
                }
            }
        }
    }

    /// Calls `POST /v1/runs/where` through the single checked 200-answer gate with an optional
    /// waiting report (`pending_report`) so restart recovery uses the exact same validation and
    /// counter-reset logic as 409 recovery (U5).
    pub async fn where_is_run_checked_with_pending_report(
        &self,
        req: &RunsWhereRequest,
        local: &mut LocalRunExpectation,
        pending_report: Option<&RunsReportRequest>,
    ) -> CheckedServerOutcome {
        self.where_is_run_checked_with_pending_report_for_seat(req, local, pending_report, None)
            .await
    }

    /// Variant of [`Self::where_is_run_checked_with_pending_report`] binding per-request
    /// `dynamic_auth` to `expected_seat` (BB9).
    pub async fn where_is_run_checked_with_pending_report_for_seat(
        &self,
        req: &RunsWhereRequest,
        local: &mut LocalRunExpectation,
        pending_report: Option<&RunsReportRequest>,
        expected_seat: Option<&str>,
    ) -> CheckedServerOutcome {
        match self.where_is_run_for_seat(req, expected_seat).await {
            RunsCallOutcome::Ok(raw_val) => {
                Self::validate_and_apply_where_answer(raw_val, local, pending_report, None)
            }
            other => CheckedServerOutcome::Call(other),
        }
    }

    /// Calls `POST /v1/runs/where` through the single checked 200-answer gate (no pending report).
    pub async fn where_is_run_checked(
        &self,
        req: &RunsWhereRequest,
        local: &mut LocalRunExpectation,
    ) -> CheckedServerOutcome {
        self.where_is_run_checked_with_pending_report(req, local, None)
            .await
    }

    /// Calls `POST /v1/runs/end`.
    pub async fn end_run(&self, req: &RunsEndRequest) -> RunsCallOutcome {
        self.end_run_for_seat(req, None).await
    }

    /// Calls `POST /v1/runs/end`, binding per-request `dynamic_auth` to `expected_seat` (BB9).
    pub async fn end_run_for_seat(
        &self,
        req: &RunsEndRequest,
        expected_seat: Option<&str>,
    ) -> RunsCallOutcome {
        self.post_run_endpoint(runs_paths::END, Runs200Endpoint::End, req, expected_seat)
            .await
    }
}
