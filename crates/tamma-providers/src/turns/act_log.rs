//! Act events for one live turn (`ACT.*`, contract in [`tamma_core::act_events`]).
//!
//! Every tool call any provider's agent makes gets `ACT.TOOL.STARTED` and `ACT.TOOL.COMPLETED`
//! from the shared turn registry, so no driver and no tool name can be missed. After each tool
//! call that may change something, the checkout is read once ([`RepoSnapshot`]) and compared with
//! the previous read: files and git acts become `ACT.FILES.CHANGED` and `ACT.GIT.*`, attributed to
//! that tool call. The turn's end reads it once more, so a turn that is cut off still records
//! what it changed. A read that fails is recorded as one, never as nothing changed: a call whose
//! changes couldn't be read gets an empty, truncated `ACT.FILES.CHANGED`, and a turn whose first
//! read found no checkout or failed says so on its `ACT.SESSION.ENDED` (`checkout`). Session,
//! MCP, plugin and sandbox facts the turn exposes are recorded too.
//!
//! The action id is the one Tamma's gate uses ([`crate::approvals::ReadPolicy::classify_decision`]
//! through [`decision_meta`]); the decision is the gate's answer for that call, or `auto` with
//! `decidedBy: harness` when the provider ran it without asking Tamma.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::{json, Map, Value};
use tamma_core::act_events::{self as act, Decision};
use tamma_git::observe::{self, RepoChange, RepoSnapshot};
use tamma_git::Git;

use super::{decision_meta, now_ms, LiveTurn, LiveTurnStatus};
use crate::driver::{ApprovalRequest, McpServerSpec};
use crate::events::ProviderEvent;

/// Tool calls remembered while open. A call started past this still gets both events; its
/// completion is recorded as one with no start (see [`LiveTurn::act_tool_completed`]).
pub(super) const MAX_OPEN: usize = 256;
/// Gate answers remembered for calls that haven't completed yet; the oldest is forgotten first
/// (each is removed when its call completes, so only abandoned ones age out).
pub(super) const MAX_DECISIONS: usize = 256;
/// Checkouts read per turn after individual tool calls. Past this, a call's changes are read
/// with the next read (`observed: false` on its `ACT.TOOL.COMPLETED`, and the turn's
/// `ACT.SESSION.ENDED` counts them in `observationsSkipped`); the turn's last read always runs.
pub(super) const MAX_OBSERVATIONS: u32 = 400;

/// Threads whose last configuration is remembered (oldest forgotten first).
const MAX_SEEN: usize = 4096;
/// The bytes each of `ACT.PLUGINS.LOADED`'s four name lists may take.
const PLUGIN_LIST_BYTES: usize = 900;

/// The configuration (MCP servers, their status, plugins, sandbox) each thread's turns last
/// recorded, by fingerprint. A turn whose configuration is unchanged refers to the earlier event
/// by that fingerprint (`unchanged` on `ACT.SESSION.ENDED`) instead of storing it again.
#[derive(Default)]
pub(super) struct SeenConfigs {
    last: HashMap<(String, &'static str), String>,
    order: VecDeque<(String, &'static str)>,
}

pub(super) type SharedSeen = Arc<Mutex<SeenConfigs>>;

impl SeenConfigs {
    /// Remembers `hash` as `thread`'s last `kind`; whether it already was.
    fn same(&mut self, thread: &str, kind: &'static str, hash: &str) -> bool {
        let key = (thread.to_owned(), kind);
        match self.last.insert(key.clone(), hash.to_owned()) {
            Some(old) => old == hash,
            None => {
                self.order.push_back(key);
                while self.order.len() > MAX_SEEN {
                    if let Some(oldest) = self.order.pop_front() {
                        self.last.remove(&oldest);
                    }
                }
                false
            }
        }
    }
}

/// Which of the gate's fields an act event carries.
enum GateFields<'a> {
    /// A tool call's start, and what a call caused: action id, level, decision, who decided.
    Full(&'a str, u8, Decision, &'a str),
    /// A completion whose start was recorded: only the final decision.
    Decision(Decision),
    /// A fact about the turn itself: none.
    None,
}

/// Tools that only read: no checkout read follows them (compared lower case).
const READ_ONLY_TOOLS: &[&str] = &[
    "read",
    "read_file",
    "view",
    "glob",
    "grep",
    "ls",
    "list",
    "list_directory",
    "search",
    "search_file_content",
    "webfetch",
    "web_fetch",
    "websearch",
    "web_search",
    "google_web_search",
    "todowrite",
    "todoread",
];

/// What a tool call is about, before it runs.
struct OpenCall {
    started: Instant,
    action_id: String,
    level: u8,
    sandbox_off: bool,
    read_only: bool,
}

/// The gate's answer for one request.
#[derive(Clone)]
struct Gate {
    action_id: String,
    level: u8,
    decision: Decision,
    /// `tamma` (the gate's rules or a person), or `orchestrator` (it answered an agent's ask).
    by: &'static str,
}

/// A turn's act-event state (inside [`super::TurnState`]).
#[derive(Default)]
pub(super) struct ActState {
    open: HashMap<String, OpenCall>,
    gates: HashMap<String, Gate>,
    /// `gates` keys, oldest first.
    gate_order: VecDeque<String>,
    /// An answer was dropped from `gates`: a call with none on record may have had one.
    gates_evicted: bool,
    /// The last read of the checkout; `None` until one succeeds.
    snapshot: Option<RepoSnapshot>,
    /// Why the turn's first read has no snapshot: `none` (no checkout at the turn's folder) or
    /// `unreadable` (git couldn't read it). `None` when it read.
    checkout: Option<&'static str>,
    calls: u32,
    observations: u32,
    observations_skipped: u32,
    sandbox_created: bool,
    /// Configuration events left out because unchanged: their key and fingerprint.
    unchanged: BTreeMap<&'static str, String>,
    /// Calls that went out with a local test server ticket: gate key → request id.
    loosened: HashMap<String, String>,
}

impl ActState {
    /// `req` went out with a local test server ticket: its completion records
    /// `ACT.SANDBOX.LOOSENED`. Takes the state its caller already holds locked.
    pub(super) fn loosened(&mut self, req: &ApprovalRequest) {
        self.loosened
            .insert(gate_key(req).to_owned(), req.request_id.clone());
    }
}

/// The key a request's gate answer is remembered under: the tool call's id when the harness
/// gives one (that's what `ACT.TOOL.*` carries), else the request's own id.
fn gate_key(req: &ApprovalRequest) -> &str {
    req.tool_use_id.as_deref().unwrap_or(&req.request_id)
}

/// Which act a tool call is: its kind and target, never its content.
fn act_of(req: &ApprovalRequest, root: Option<&Path>) -> Map<String, Value> {
    let (name, input) = (req.tool_name.as_str(), &req.input);
    let lower = name.to_ascii_lowercase();
    let mut m = Map::new();
    let mcp = name
        .strip_prefix("mcp__")
        .and_then(|r| r.split_once("__"))
        .or_else(|| name.strip_prefix("mcp:").and_then(|r| r.split_once('/')));
    if let Some((server, tool)) = mcp {
        m.insert(
            "kind".into(),
            json!(if server == "tamma" { "tamma" } else { "mcp" }),
        );
        for (field, name) in [("server", server), ("tool", tool)] {
            if let Some(name) = act::name_of(name) {
                m.insert(field.into(), json!(name));
            }
        }
        // Another thread a Tamma tool reads or writes: an id, never its history, and never one
        // shaped like a credential.
        let target = ["thread_id", "threadId", "target_thread_id", "to_thread_id"]
            .iter()
            .find_map(|key| input.get(*key).and_then(Value::as_str))
            .and_then(act::name_of);
        if let Some(id) = target {
            m.insert("targetThreadId".into(), json!(id));
        }
    } else if crate::env_access::is_shell(req) {
        m.insert("kind".into(), json!("shell"));
        // Only the command fields themselves: a shell tool without one records no command.
        if let Some(command) = act_command(input) {
            if let Some(program) = act::program_of(&command).and_then(|p| act::name_of(&p)) {
                m.insert("program".into(), json!(program));
            }
            m.insert("command".into(), json!(act::shown_command(&command, root)));
        }
        let cwd = input
            .get("cwd")
            .or_else(|| input.get("workdir"))
            .and_then(Value::as_str);
        match (cwd, root) {
            (Some(c), _) => m.insert("cwd".into(), json!(act::shown_path(c, root))),
            (None, Some(_)) => m.insert("cwd".into(), json!(".")),
            (None, None) => None,
        };
    } else if let Some(url) = input.get("url").and_then(Value::as_str) {
        m.insert("kind".into(), json!("web_fetch"));
        // Where it went (scheme, host, `/` or `/<arg>`), never its credentials, path, query or fragment.
        if let Some((scheme, host, path)) = act::url_target(url) {
            let (class, ..) = tamma_decide::matrix::local_hosts::classify_host(&host);
            m.insert("scheme".into(), json!(scheme));
            m.insert("host".into(), json!(act::clip(&host, act::MAX_NAME_CHARS)));
            m.insert("path".into(), json!(path));
            m.insert("hostClass".into(), json!(class.as_fact_str()));
        }
    } else if lower.contains("search") && lower.contains("web") {
        m.insert("kind".into(), json!("web_search"));
    } else if matches!(lower.as_str(), "task" | "agent" | "collabagenttoolcall") {
        m.insert("kind".into(), json!("agent"));
        if let Some(t) = input
            .get("subagent_type")
            .or_else(|| input.get("agent"))
            .and_then(Value::as_str)
            .and_then(act::name_of)
        {
            m.insert("agentType".into(), json!(t));
        }
    } else if lower.starts_with("todo") {
        m.insert("kind".into(), json!("todo"));
        if let Some(items) = input.get("todos").and_then(Value::as_array) {
            m.insert("items".into(), json!(items.len()));
        }
    } else {
        let mut paths = act_paths(input);
        let read = READ_ONLY_TOOLS.contains(&lower.as_str());
        let kind = match (paths.is_empty(), read) {
            (true, true) => "search",
            (true, false) => "other",
            (false, true) => "file_read",
            (false, false) => "file_write",
        };
        m.insert("kind".into(), json!(kind));
        if !paths.is_empty() {
            paths.dedup();
            let (shown, more) = act::capped_within(
                paths
                    .iter()
                    .map(|p| json!(act::shown_path(p, root)))
                    .collect(),
                act::MAX_PATHS,
                act::MAX_LIST_BYTES,
            );
            m.insert("paths".into(), json!(shown));
            if more > 0 {
                m.insert("more".into(), json!(more));
            }
        }
    }
    m
}

fn strings(v: &Value) -> Vec<String> {
    match v {
        Value::String(s) => vec![s.clone()],
        Value::Array(items) => items.iter().flat_map(strings).collect(),
        _ => Vec::new(),
    }
}

/// The command a shell tool runs, from its command fields only (`command`, `cmd`, `commands`,
/// `metadata.command`); an argv array is joined back into one line. Never the whole input.
fn act_command(input: &Value) -> Option<String> {
    let mut parts = Vec::new();
    for key in ["command", "cmd"] {
        match input[key].as_array() {
            Some(argv) => {
                let words: Vec<&str> = argv.iter().filter_map(Value::as_str).collect();
                if !words.is_empty() {
                    parts.push(
                        shlex::try_join(words.iter().copied()).unwrap_or_else(|_| words.join(" ")),
                    );
                }
            }
            None => parts.extend(strings(&input[key])),
        }
    }
    parts.extend(strings(&input["commands"]));
    parts.extend(strings(&input["metadata"]["command"]));
    (!parts.is_empty()).then(|| parts.join("\n"))
}

/// The paths a file tool names, from path fields only. Never search patterns, and never
/// `target` / `destination`, which some tools use for free text.
fn act_paths(input: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for key in ["file_path", "filePath", "filepath", "path", "notebook_path"] {
        out.extend(strings(&input[key]));
    }
    for key in ["filepath", "filePath", "path"] {
        out.extend(strings(&input["metadata"][key]));
    }
    for change in input["changes"].as_array().into_iter().flatten() {
        out.extend(strings(&change["path"]));
        for key in ["move_path", "movePath"] {
            out.extend(strings(&change["kind"][key]));
        }
    }
    for loc in input["locations"].as_array().into_iter().flatten() {
        out.extend(strings(&loc["path"]));
    }
    out
}

fn bytes_of(v: &Value) -> usize {
    match v {
        Value::Null => 0,
        Value::String(s) => s.len(),
        other => other.to_string().len(),
    }
}

impl LiveTurn {
    /// The thread an act belongs to: the delegated thread, else the workflow run's own.
    fn act_thread(&self) -> &str {
        self.sub_thread_id.as_deref().unwrap_or(&self.workflow_id)
    }

    /// Appends one act event with the ids every act event carries and its thread tag.
    fn act_emit(
        &self,
        event_type: &'static str,
        tool_call_id: Option<&str>,
        gate: GateFields<'_>,
        mut body: Map<String, Value>,
    ) {
        match gate {
            GateFields::Full(action_id, level, decision, decided_by) => {
                body.insert("actionId".into(), json!(action_id));
                body.insert("level".into(), json!(level));
                body.insert("decision".into(), json!(decision.as_str()));
                body.insert("decidedBy".into(), json!(decided_by));
            }
            GateFields::Decision(decision) => {
                body.insert("decision".into(), json!(decision.as_str()));
            }
            GateFields::None => {}
        }
        body.insert("workflowId".into(), json!(self.workflow_id));
        body.insert("turnId".into(), json!(self.turn_id));
        body.insert("toolCallId".into(), json!(tool_call_id));
        // The runtime check: a field outside the type's contract, holding content, too long,
        // or making the event too big is removed and named in `dropped`.
        let dropped = act::sanitize(event_type, &mut body);
        if !dropped.is_empty() {
            body.insert("dropped".into(), json!(dropped));
        }
        // What a reader fills back in ([`act::envelope`]) isn't stored.
        act::slim(event_type, &mut body, Some(self.act_thread()));
        let event = ProviderEvent::new(event_type, Value::Object(body))
            .tag(act::TAG_THREAD, self.act_thread());
        (self.store)(event);
    }

    /// Facts about the turn itself (session, MCP, sandbox): Tamma's own, no gate.
    fn act_fact(&self, event_type: &'static str, body: Map<String, Value>) {
        self.act_emit(event_type, None, GateFields::None, body);
    }

    /// A configuration fact (`key` names it in `unchanged`): recorded with its fingerprint when
    /// it differs from what this thread's turns last recorded, else only referred to.
    fn act_config(
        &self,
        event_type: &'static str,
        key: &'static str,
        mut body: Map<String, Value>,
    ) {
        let hash = act::fingerprint(&Value::Object(body.clone()));
        let same = self
            .act_seen
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .same(self.act_thread(), event_type, &hash);
        if same {
            self.lock().act.unchanged.insert(key, hash);
            return;
        }
        body.insert("hash".into(), json!(hash));
        self.act_fact(event_type, body);
    }

    fn act_classify(&self, req: &ApprovalRequest) -> (String, u8) {
        let (confirmed, session_id) = {
            let st = self.lock();
            (st.confirmed_checks.clone(), st.harness_session_id.clone())
        };
        let policy = self.effective_policy(confirmed.as_ref(), session_id.as_deref());
        let decision = policy.classify_decision(
            self.project_id.as_deref().unwrap_or(""),
            &self.workflow_id,
            self.cwd.as_deref(),
            req,
        );
        let meta = decision_meta(&decision);
        (meta.action_id, meta.level)
    }

    /// The turn started: the checkout's first read, before any tool runs.
    pub(super) fn act_begin(&self) {
        let (snapshot, checkout) = match self.act_capture(None) {
            Read::Snapshot(snapshot, _) => (Some(*snapshot), None),
            Read::NoCheckout => (None, Some("none")),
            Read::Failed => (None, Some("unreadable")),
        };
        let mut st = self.lock();
        st.act.snapshot = snapshot;
        st.act.checkout = checkout;
    }

    /// The MCP servers Tamma configured for the turn: names and program only.
    pub(super) fn act_mcp_configured(&self, servers: &[&McpServerSpec]) {
        if servers.is_empty() {
            return;
        }
        let (list, more) = act::capped_within(
            servers
                .iter()
                .map(|s| {
                    json!({
                        "name": act::name_of(&s.name),
                        "program": act::program_of(&s.command).and_then(|p| act::name_of(&p)),
                    })
                })
                .collect(),
            act::MAX_ITEMS,
            act::MAX_LIST_BYTES,
        );
        let mut body = Map::new();
        body.insert("servers".into(), json!(list));
        body.insert("more".into(), json!(more));
        self.act_config(act::MCP_CONFIGURED, "mcpConfigured", body);
    }

    /// The provider's session for this turn started.
    pub(super) fn act_session_started(&self, native_session_id: &str) {
        self.act_sandbox_created();
        let mut body = Map::new();
        body.insert(
            "harnessSessionId".into(),
            json!(act::name_of(native_session_id)),
        );
        if let Some(role) = &self.role {
            body.insert("role".into(), json!(act::name_of(role)));
        }
        let cli = self.cli.lock().unwrap_or_else(|p| p.into_inner()).clone();
        if let Some(cli) = cli {
            body.insert("cli".into(), cli_record(cli));
        }
        self.act_fact(act::SESSION_STARTED, body);
    }

    /// What the provider reported loaded for the session: MCP servers with their status, and
    /// plugins, skills, slash commands and sub-agents by name.
    pub(super) fn act_inventory(&self, inventory: &crate::driver::SessionInventory) {
        if !inventory.mcp_servers.is_empty() {
            let (servers, more) = act::capped_within(
                inventory
                    .mcp_servers
                    .iter()
                    .map(|(name, status)| {
                        json!({"name": act::name_of(name), "status": act::name_of(status)})
                    })
                    .collect(),
                act::MAX_ITEMS,
                act::MAX_LIST_BYTES,
            );
            let mut body = Map::new();
            body.insert("servers".into(), json!(servers));
            body.insert("more".into(), json!(more));
            self.act_config(act::MCP_STATUS, "mcpStatus", body);
        }
        let named = |items: &[String]| {
            let (list, more) = act::capped_within(
                items
                    .iter()
                    .filter_map(|s| act::name_of(s).map(Value::String))
                    .collect::<Vec<_>>(),
                act::MAX_ITEMS,
                PLUGIN_LIST_BYTES,
            );
            json!({"names": list, "more": more})
        };
        if inventory.has_extensions() {
            let mut body = Map::new();
            body.insert("plugins".into(), named(&inventory.plugins));
            body.insert("skills".into(), named(&inventory.skills));
            body.insert("slashCommands".into(), named(&inventory.slash_commands));
            body.insert("agents".into(), named(&inventory.agents));
            body.insert("tools".into(), json!(inventory.tools));
            self.act_config(act::PLUGINS_LOADED, "pluginsLoaded", body);
        }
    }

    /// The turn's sandbox, once, when one is set up for it.
    fn act_sandbox_created(&self) {
        let Some(profile) = self.sandbox.profile() else {
            return;
        };
        {
            let mut st = self.lock();
            if st.act.sandbox_created {
                return;
            }
            st.act.sandbox_created = true;
        }
        let mut body = Map::new();
        body.insert("sandbox".into(), profile);
        body.insert("verified".into(), json!(self.sandbox.is_verified()));
        self.act_config(act::SANDBOX_CREATED, "sandboxCreated", body);
    }

    /// The gate's answer for a request (from [`LiveTurn::approval`] and the operator's answer).
    pub(super) fn act_gate(
        &self,
        req: &ApprovalRequest,
        action_id: &str,
        level: u8,
        decision: Decision,
        by: &'static str,
    ) {
        let gate = Gate {
            action_id: action_id.to_owned(),
            level,
            decision,
            by,
        };
        let key = gate_key(req).to_owned();
        let mut st = self.lock();
        if st.act.gates.insert(key.clone(), gate).is_none() {
            st.act.gate_order.push_back(key);
        }
        while st.act.gates.len() > MAX_DECISIONS {
            let Some(oldest) = st.act.gate_order.pop_front() else {
                break;
            };
            st.act.gates.remove(&oldest);
            st.act.gates_evicted = true;
        }
    }

    /// A person's (or a timeout's) final answer to an asked request.
    pub(super) fn act_answer(&self, req: &ApprovalRequest, allowed: bool) {
        let mut st = self.lock();
        if let Some(g) = st.act.gates.get_mut(gate_key(req)) {
            g.decision = if allowed {
                Decision::Asked
            } else {
                Decision::Denied
            };
        }
    }

    /// The act an approval request asks for, as `ACT.TOOL.STARTED` records it: its kind,
    /// `toolName` (an identifier, or left out), and its target (the redacted, capped command;
    /// paths relative to the checkout or `~`). Never the prompt or file content.
    pub(super) fn act_of_request(&self, req: &ApprovalRequest) -> Map<String, Value> {
        let mut body = act_of(req, self.cwd.as_deref());
        if let Some(name) = act::name_of(&req.tool_name) {
            body.insert("toolName".into(), json!(name));
        }
        body
    }

    /// `ACT.TOOL.STARTED`. `tool_set` is the harness's, as on its approval requests, so the
    /// action id is the one the gate decides for the same call.
    pub(super) fn act_tool_started(
        &self,
        call_id: &str,
        name: &str,
        input: &Value,
        tool_set: Option<crate::tool_actions::ToolSet>,
    ) {
        self.act_sandbox_created();
        let req = ApprovalRequest {
            request_id: call_id.to_owned(),
            tool_name: name.to_owned(),
            input: input.clone(),
            tool_use_id: Some(call_id.to_owned()),
            suggestions: None,
            tool_set,
        };
        let (action_id, level) = self.act_classify(&req);
        // An identifier, or null: an ACP harness's free-text title is never recorded.
        let tool_name = act::name_of(name);
        let mut body = act_of(&req, self.cwd.as_deref());
        body.insert("toolName".into(), json!(tool_name));
        // COMPLETED pairs with this event on `turnId` and `toolCallId`.
        self.act_place(&mut body);
        body.insert("inputBytes".into(), json!(bytes_of(input)));
        // A harness that names no call reports `""`: such a call has no id to pair or look up
        // by, so it is recorded with `toolCallId: null` and kept out of the open calls.
        let id = (!call_id.is_empty()).then_some(call_id);
        let gate = id.and_then(|id| self.lock().act.gates.get(id).cloned());
        let (decision, by) = match &gate {
            Some(g) => (g.decision, g.by),
            None => (Decision::Pending, "harness"),
        };
        let (aid, lvl) = gate.as_ref().map_or((action_id.clone(), level), |g| {
            (g.action_id.clone(), g.level)
        });
        {
            let mut st = self.lock();
            st.act.calls = st.act.calls.saturating_add(1);
            if let Some(id) = id.filter(|_| st.act.open.len() < MAX_OPEN) {
                st.act.open.insert(
                    id.to_owned(),
                    OpenCall {
                        started: Instant::now(),
                        action_id: aid.clone(),
                        level: lvl,
                        sandbox_off: crate::approvals::disables_sandbox(&req),
                        read_only: READ_ONLY_TOOLS.contains(&name.to_ascii_lowercase().as_str()),
                    },
                );
            }
        }
        self.act_emit(
            act::TOOL_STARTED,
            id,
            GateFields::Full(&aid, lvl, decision, by),
            body,
        );
    }

    /// The stage and phase a call ran in, when the turn has them (a workflow's turn), for
    /// timing: ids only.
    fn act_place(&self, body: &mut Map<String, Value>) {
        for (key, id) in [("stageId", &self.stage_id), ("phase", &self.phase)] {
            if let Some(id) = id.as_deref().and_then(act::name_of) {
                body.insert(key.into(), json!(id));
            }
        }
    }

    /// `ACT.TOOL.COMPLETED`, carrying the files the call changed (`changed`), then the other
    /// acts it caused in the checkout.
    pub(super) fn act_tool_completed(
        &self,
        call_id: &str,
        output_bytes: usize,
        is_error: bool,
        exit_code: Option<i32>,
    ) {
        let id = (!call_id.is_empty()).then_some(call_id);
        let (open, gate, observe, evicted) = {
            let mut st = self.lock();
            let evicted = st.act.gates_evicted;
            let open = id.and_then(|id| st.act.open.remove(id));
            let gate = id.and_then(|id| st.act.gates.remove(id));
            if gate.is_some() {
                st.act.gate_order.retain(|k| k != call_id);
            }
            let wants = open.as_ref().is_none_or(|o| !o.read_only);
            let observe = wants && st.act.observations < MAX_OBSERVATIONS;
            if observe {
                st.act.observations += 1;
            } else if wants {
                st.act.observations_skipped += 1;
            }
            (open, gate, wants.then_some(observe), evicted)
        };
        // A completion with no start (the harness never reported one, or it started past
        // MAX_OPEN) still gets its event: without a tool name or duration.
        let (open_action, sandbox_off) = open
            .as_ref()
            .map_or((("tool:unknown".to_owned(), 101), false), |o| {
                ((o.action_id.clone(), o.level), o.sandbox_off)
            });
        let (action_id, level, decision, by) = match &gate {
            Some(g) => (g.action_id.clone(), g.level, g.decision, g.by),
            None if evicted => (open_action.0, open_action.1, Decision::Unknown, "unknown"),
            None => (open_action.0, open_action.1, Decision::Auto, "harness"),
        };
        let mut body = Map::new();
        if open.is_none() {
            // No start was recorded: this event is the only one naming the call, so it also
            // says where the call ran.
            body.insert("toolName".into(), Value::Null);
            self.act_place(&mut body);
        }
        body.insert(
            "status".into(),
            json!(match (decision, is_error) {
                (Decision::Denied, _) => "denied",
                (_, true) => "error",
                _ => "ok",
            }),
        );
        body.insert(
            "durationMs".into(),
            json!(open
                .as_ref()
                .map(|o| u64::try_from(o.started.elapsed().as_millis()).unwrap_or(u64::MAX))),
        );
        body.insert("outputBytes".into(), json!(output_bytes));
        body.insert("exitCode".into(), json!(exit_code));
        body.insert(
            "sandboxed".into(),
            json!(self.sandbox.is_verified() && !sandbox_off),
        );
        body.insert("observed".into(), json!(observe));
        let gate_of_call = (action_id.as_str(), level, decision, by);
        let mut caused = if observe == Some(true) {
            self.act_read()
        } else {
            Vec::new()
        };
        // The call's own file changes are part of its completion, not an event of their own
        // that would repeat its ids and gate fields.
        if let Some(i) = caused.iter().position(|c| c.folds()) {
            body.insert("changed".into(), caused.remove(i).folded());
        }
        let fields = if open.is_some() {
            GateFields::Decision(decision)
        } else {
            GateFields::Full(&action_id, level, decision, by)
        };
        self.act_emit(act::TOOL_COMPLETED, id, fields, body);
        if sandbox_off {
            let mut body = Map::new();
            // Tamma never turns its sandbox off for one command: an allowed request runs with
            // the turn's limits ([`crate::approvals::disables_sandbox`]).
            body.insert("honored".into(), json!(false));
            self.act_emit(
                act::SANDBOX_BYPASSED,
                id,
                GateFields::Full("shell.run.unsandboxed", level, decision, by),
                body,
            );
        }
        let loosened = id.and_then(|id| self.lock().act.loosened.remove(id));
        if let Some(spent) = loosened.and_then(|r| self.sandbox.local_server_ticket_spent(&r)) {
            let mut body = Map::new();
            body.insert("allowance".into(), json!("local_server"));
            // The launcher spent the ticket: not that it gave the allowance, which it does only
            // for exactly the ticket's command from the run root.
            body.insert("ticketSpent".into(), json!(spent));
            let (local_level, _) = crate::approvals::local_server_action();
            self.act_emit(
                act::SANDBOX_LOOSENED,
                id,
                GateFields::Full(
                    crate::approvals::LOCAL_SERVER_ACTION,
                    local_level,
                    decision,
                    by,
                ),
                body,
            );
        }
        self.act_emit_caused(id, gate_of_call, caused);
    }

    /// The turn ended (completed, failed or cut off): open calls are closed as `cut_off`, the
    /// checkout is read a last time, and the session's end is recorded.
    pub(super) fn act_finish(&self, status: LiveTurnStatus) {
        let (open, mut gates, evicted): (Vec<(String, OpenCall)>, HashMap<String, Gate>, bool) = {
            let mut st = self.lock();
            st.act.gate_order.clear();
            (
                st.act.open.drain().collect(),
                std::mem::take(&mut st.act.gates),
                std::mem::take(&mut st.act.gates_evicted),
            )
        };
        let unanswered = if evicted {
            Decision::Unknown
        } else {
            Decision::Auto
        };
        for (call_id, call) in open {
            let decision = gates.remove(&call_id).map_or(unanswered, |g| g.decision);
            let mut body = Map::new();
            body.insert("status".into(), json!("cut_off"));
            body.insert(
                "durationMs".into(),
                json!(u64::try_from(call.started.elapsed().as_millis()).unwrap_or(u64::MAX)),
            );
            body.insert("outputBytes".into(), json!(0));
            body.insert("exitCode".into(), Value::Null);
            body.insert("sandboxed".into(), json!(self.sandbox.is_verified()));
            body.insert("observed".into(), Value::Null);
            self.act_emit(
                act::TOOL_COMPLETED,
                Some(&call_id),
                GateFields::Decision(decision),
                body,
            );
        }
        self.act_observe(None, ("model.turn", 1, Decision::Auto, "tamma"));
        let (calls, sandbox, skipped, unchanged, checkout) = {
            let mut st = self.lock();
            (
                st.act.calls,
                st.act.sandbox_created,
                st.act.observations_skipped,
                std::mem::take(&mut st.act.unchanged),
                st.act.checkout,
            )
        };
        let mut body = Map::new();
        body.insert("status".into(), json!(status));
        body.insert(
            "durationMs".into(),
            json!(now_ms().saturating_sub(self.started_at_ms).max(0)),
        );
        body.insert("toolCalls".into(), json!(calls));
        body.insert("observationsSkipped".into(), json!(skipped));
        if sandbox {
            body.insert("sandboxRemoved".into(), json!(true));
        }
        if let Some(checkout) = checkout {
            body.insert("checkout".into(), json!(checkout));
        }
        if !unchanged.is_empty() {
            body.insert("unchanged".into(), json!(unchanged));
        }
        self.act_fact(act::SESSION_ENDED, body);
    }

    /// Reads the checkout: again from `before`'s folders, or found from the turn's folder.
    fn act_capture(&self, before: Option<&RepoSnapshot>) -> Read {
        let root = match (before, self.cwd.as_deref()) {
            (Some(b), _) => b.root(),
            (None, Some(cwd)) if observe::in_checkout(cwd) => cwd,
            (None, _) => return Read::NoCheckout,
        };
        let Ok(git) = Git::system() else {
            return Read::Failed;
        };
        let snapshot = match before {
            Some(b) => b.recapture(&git),
            None => RepoSnapshot::capture(&git, root),
        };
        snapshot.map_or(Read::Failed, |s| Read::Snapshot(Box::new(s), git))
    }

    /// Reads the checkout and records what changed since the last read.
    fn act_observe(&self, tool_call_id: Option<&str>, gate: (&str, u8, Decision, &str)) {
        let caused = self.act_read();
        self.act_emit_caused(tool_call_id, gate, caused);
    }

    /// Reads the checkout: the acts since the last read, as events to record. With no last read
    /// (the turn's first failed), this read becomes the first: what the call changed is unknown.
    fn act_read(&self) -> Vec<Caused> {
        let before = self.lock().act.snapshot.take();
        let (after, git) = match self.act_capture(before.as_ref()) {
            Read::NoCheckout => return Vec::new(),
            Read::Snapshot(after, git) => (*after, git),
            Read::Failed => {
                // Timed out, too many refs, its git folders replaced: what changed is read with
                // the next read.
                self.lock().act.snapshot = before;
                return vec![Caused::unread()];
            }
        };
        let Some(before) = before else {
            // The turn's first read that worked: what this call changed is unknown.
            self.lock().act.snapshot = Some(after);
            return vec![Caused::unread()];
        };
        let Some(changes) = after.changes_since(&before, &git) else {
            self.lock().act.snapshot = Some(before);
            return vec![Caused::unread()];
        };
        let root = after.root().to_path_buf();
        let truncated = after.truncated;
        self.lock().act.snapshot = Some(after);
        changes
            .into_iter()
            .map(|change| {
                let (event_type, action_id, body) = change_event(change, &root, truncated);
                Caused {
                    event_type,
                    action_id,
                    body,
                    unread: false,
                }
            })
            .collect()
    }

    /// Records the acts a read found, each naming the call's action in `toolActionId`.
    fn act_emit_caused(
        &self,
        tool_call_id: Option<&str>,
        gate: (&str, u8, Decision, &str),
        caused: Vec<Caused>,
    ) {
        let (_, level, decision, by) = gate;
        for c in caused {
            // The act's own action id; the tool call's stays in `toolActionId`.
            let mut body = c.body;
            body.insert("toolActionId".into(), json!(gate.0));
            let action_id = c.action_id.unwrap_or(gate.0);
            self.act_emit(
                c.event_type,
                tool_call_id,
                GateFields::Full(action_id, level, decision, by),
                body,
            );
        }
    }
}

/// One read of the turn's checkout.
enum Read {
    /// It read, with the git that read it.
    Snapshot(Box<RepoSnapshot>, Git),
    /// The turn's folder is in no checkout (or the turn has no folder): nothing to read.
    NoCheckout,
    /// Git couldn't read it, or refused to.
    Failed,
}

/// One act a checkout read found, before it is recorded.
struct Caused {
    event_type: &'static str,
    /// The act's own action id; `None` keeps the tool call's.
    action_id: Option<&'static str>,
    body: Map<String, Value>,
    /// The checkout couldn't be read: nothing is known about what changed.
    unread: bool,
}

impl Caused {
    /// The checkout couldn't be read (or had no read to compare with): an empty, truncated
    /// `ACT.FILES.CHANGED`, never folded into a completion.
    fn unread() -> Caused {
        let mut body = Map::new();
        body.insert("files".into(), json!([]));
        body.insert("count".into(), Value::Null);
        body.insert("more".into(), json!(0));
        body.insert("truncated".into(), json!(true));
        Caused {
            event_type: act::FILES_CHANGED,
            action_id: Some("fs.write"),
            body,
            unread: true,
        }
    }

    /// Whether this is a file change a tool call's completion carries itself.
    fn folds(&self) -> bool {
        self.event_type == act::FILES_CHANGED && !self.unread
    }

    /// The file change as its call's completion carries it (`changed`): the files, with `more`
    /// and `truncated` only when set. The total is the files plus `more`, and the action is
    /// `fs.delete` when every file is deleted, else `fs.write`, so neither is stored.
    fn folded(self) -> Value {
        let mut m = self.body;
        m.remove("count");
        m.retain(|k, v| match k.as_str() {
            "more" => v.as_u64() != Some(0),
            "truncated" => *v != Value::Bool(false),
            _ => true,
        });
        Value::Object(m)
    }
}

/// One observed change as an act event: type, action id and body.
fn change_event(
    change: RepoChange,
    root: &Path,
    truncated: bool,
) -> (&'static str, Option<&'static str>, Map<String, Value>) {
    let mut m = Map::new();
    let name = |s: &str| json!(act::clip(s, act::MAX_NAME_CHARS));
    // Branch names are clipped like any name; `null` stays `null` (detached).
    let optional_name =
        |s: &Option<String>| json!(s.as_deref().map(|b| act::clip(b, act::MAX_NAME_CHARS)));
    let (event_type, action_id) = match change {
        RepoChange::Files(files) => {
            let deleted = files
                .iter()
                .all(|f| f.kind == tamma_git::observe::FileKind::Deleted);
            let total = files.len();
            let (list, more) = act::capped_within(
                files
                    .into_iter()
                    .map(|f| {
                        let mut o = json!({"path": name(&f.path), "kind": f.kind.as_str()});
                        if let Some(from) = f.from {
                            o["from"] = name(&from);
                        }
                        o
                    })
                    .collect(),
                act::MAX_PATHS,
                act::MAX_LIST_BYTES,
            );
            m.insert("files".into(), json!(list));
            m.insert("count".into(), json!(total));
            m.insert("more".into(), json!(more));
            m.insert("truncated".into(), json!(truncated));
            (
                act::FILES_CHANGED,
                Some(if deleted { "fs.delete" } else { "fs.write" }),
            )
        }
        RepoChange::Committed {
            sha,
            parents,
            branch,
            via,
            truncated,
        } => {
            m.insert("sha".into(), json!(sha));
            m.insert("parents".into(), json!(parents));
            m.insert("branch".into(), optional_name(&branch));
            m.insert("via".into(), json!(via));
            if truncated {
                m.insert("truncated".into(), json!(true));
            }
            let id = match via {
                "amend" => "git.commit.amend",
                "merge" => "git.merge.local",
                "cherry-pick" => "git.cherry_pick",
                "rebase" => "git.rebase",
                "pull" => "git.pull",
                _ => "git.commit",
            };
            (act::GIT_COMMITTED, Some(id))
        }
        RepoChange::BranchCreated { branch, sha } => {
            m.insert("branch".into(), name(&branch));
            m.insert("sha".into(), json!(sha));
            (act::GIT_BRANCH_CREATED, Some("git.branch.create"))
        }
        RepoChange::BranchDeleted { branch, sha } => {
            m.insert("branch".into(), name(&branch));
            m.insert("sha".into(), json!(sha));
            (act::GIT_BRANCH_DELETED, Some("git.branch.delete.local"))
        }
        RepoChange::BranchSwitched { from, to, sha } => {
            m.insert("from".into(), optional_name(&from));
            m.insert("to".into(), optional_name(&to));
            m.insert("sha".into(), json!(sha));
            // HEAD moved to another branch or commit (`git.switch.ref`). A branch made in the
            // same call is its own `ACT.GIT.BRANCH_CREATED`.
            (act::GIT_BRANCH_SWITCHED, Some("git.switch.ref"))
        }
        RepoChange::Merged {
            branch,
            from,
            to,
            fast_forward,
        } => {
            m.insert("branch".into(), optional_name(&branch));
            m.insert("from".into(), json!(from));
            m.insert("sha".into(), json!(to));
            m.insert("fastForward".into(), json!(fast_forward));
            (act::GIT_MERGED, Some("git.merge.local"))
        }
        RepoChange::Rebased { branch, from, to } => {
            m.insert("branch".into(), optional_name(&branch));
            m.insert("from".into(), json!(from));
            m.insert("sha".into(), json!(to));
            (act::GIT_REBASED, Some("git.rebase"))
        }
        RepoChange::Reset { branch, from, to } => {
            m.insert("branch".into(), optional_name(&branch));
            m.insert("from".into(), json!(from));
            m.insert("sha".into(), json!(to));
            // A reset's kind (soft, mixed, hard) is the tool call's own action id.
            (act::GIT_RESET, None)
        }
        RepoChange::Tagged { tag, sha, deleted } => {
            m.insert("tag".into(), name(&tag));
            m.insert("sha".into(), json!(sha));
            m.insert("deleted".into(), json!(deleted));
            (act::GIT_TAGGED, Some("git.tag.local"))
        }
        RepoChange::Stashed { op, count } => {
            m.insert("op".into(), json!(op));
            m.insert("count".into(), json!(count));
            (act::GIT_STASHED, Some("git.stash"))
        }
        RepoChange::Fetched { refs } => {
            let (list, more) = act::capped_within(
                refs.into_iter()
                    .map(|r| {
                        json!({"remote": name(&r.remote), "branch": name(&r.branch), "from": r.from, "sha": r.to})
                    })
                    .collect(),
                act::MAX_ITEMS,
                act::MAX_LIST_BYTES,
            );
            m.insert("refs".into(), json!(list));
            m.insert("more".into(), json!(more));
            (act::GIT_FETCHED, Some("git.fetch"))
        }
        RepoChange::Pulled { branch, from, to } => {
            m.insert("branch".into(), optional_name(&branch));
            m.insert("from".into(), json!(from));
            m.insert("sha".into(), json!(to));
            (act::GIT_PULLED, Some("git.pull"))
        }
        RepoChange::Pushed {
            remote,
            branch,
            sha,
            deleted,
        } => {
            m.insert("remote".into(), name(&remote));
            m.insert("branch".into(), name(&branch));
            m.insert("sha".into(), json!(sha));
            m.insert("deleted".into(), json!(deleted));
            (
                act::GIT_PUSHED,
                Some(if deleted {
                    "git.branch.delete.remote"
                } else {
                    "git.push"
                }),
            )
        }
        RepoChange::WorktreeAdded { path } => {
            m.insert("path".into(), json!(act::shown_path(&path, Some(root))));
            (act::GIT_WORKTREE_ADDED, Some("worktree.create"))
        }
        RepoChange::WorktreeRemoved { path } => {
            m.insert("path".into(), json!(act::shown_path(&path, Some(root))));
            (act::GIT_WORKTREE_REMOVED, Some("worktree.remove.clean"))
        }
    };
    (event_type, action_id, m)
}

/// A turn's CLI as its session start records it: `kind` `program` (name, version, and the
/// program's place with the home folder as `~`: where it was installed matters), `bundled`
/// (the Agent SDK's own CLI) or `none` (the account runs no CLI).
fn cli_record(cli: crate::detect::TurnCli) -> Value {
    match cli {
        crate::detect::TurnCli::Program {
            name,
            version,
            path,
        } => {
            let path = path.map(|p| {
                let shown = tamma_core::homes::Homes::local()
                    .scrub(&p.to_string_lossy(), tamma_core::homes::Rules::Request)
                    .into_owned();
                act::clip(&shown, act::MAX_NAME_CHARS)
            });
            json!({
                "kind": "program",
                "name": act::name_of(&name),
                "version": act::name_of(&version)
                    .unwrap_or_else(|| crate::detect::UNKNOWN_CLI_VERSION.to_owned()),
                "path": path,
            })
        }
        crate::detect::TurnCli::Bundled => json!({"kind": "bundled", "name": "claude"}),
        crate::detect::TurnCli::None => json!({"kind": "none"}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(tool: &str, input: Value) -> ApprovalRequest {
        ApprovalRequest {
            request_id: "r".into(),
            tool_name: tool.into(),
            input,
            tool_use_id: None,
            suggestions: None,
            tool_set: None,
        }
    }

    #[test]
    fn a_name_that_cannot_be_shown_is_left_out_never_null() {
        let root = Path::new("/w/project");
        let cases = [
            (
                request("Task", json!({"subagent_type": "my agent!"})),
                "agentType",
            ),
            (
                request(
                    "Bash",
                    json!({"command": format!("{} --go", "a".repeat(150))}),
                ),
                "program",
            ),
            (request("mcp__my server__run", json!({})), "server"),
            (request("mcp__tamma__do it", json!({})), "tool"),
        ];
        for (req, field) in cases {
            let act = act_of(&req, Some(root));
            assert!(!act.contains_key(field), "{field}: {act:?}");
            assert!(act.values().all(|v| !v.is_null()), "{act:?}");
        }
        let named = act_of(
            &request("Task", json!({"subagent_type": "code-reviewer"})),
            Some(root),
        );
        assert_eq!(named["agentType"], "code-reviewer");
    }

    #[test]
    fn a_credential_shaped_thread_id_or_file_name_is_never_recorded() {
        // Built at run time so no literal secret is in the source.
        let token = format!("{}{}", ["gh", "p_"].concat(), "Zq7".repeat(12));
        let root = Path::new("/w/project");
        let thread = act_of(
            &request(
                "mcp__tamma__thread_read",
                json!({"thread_id": format!("thr-{token}")}),
            ),
            Some(root),
        );
        assert_eq!(thread["kind"], "tamma", "{thread:?}");
        assert!(!thread.contains_key("targetThreadId"), "{thread:?}");
        let plain = act_of(
            &request("mcp__tamma__thread_read", json!({"thread_id": "thr-42"})),
            Some(root),
        );
        assert_eq!(plain["targetThreadId"], "thr-42");
        let file = act_of(
            &request(
                "Write",
                json!({"file_path": format!("/w/project/src/{token}.rs")}),
            ),
            Some(root),
        );
        let shown = Value::Object(file).to_string();
        assert!(!shown.contains(&token), "{shown}");
        assert!(shown.contains("src/"), "{shown}");
    }

    #[test]
    fn branch_names_are_clipped_like_any_name() {
        let long = "b".repeat(act::MAX_NAME_CHARS + 50);
        let (_, _, body) = change_event(
            RepoChange::Committed {
                sha: "a".repeat(40),
                parents: Vec::new(),
                branch: Some(long.clone()),
                via: "commit",
                truncated: false,
            },
            Path::new("/w"),
            false,
        );
        assert_eq!(
            body["branch"].as_str().map(|b| b.chars().count()),
            Some(act::MAX_NAME_CHARS)
        );
        let (_, _, body) = change_event(
            RepoChange::BranchSwitched {
                from: Some(long),
                to: None,
                sha: Some("a".repeat(40)),
            },
            Path::new("/w"),
            false,
        );
        assert_eq!(
            body["from"].as_str().map(|b| b.chars().count()),
            Some(act::MAX_NAME_CHARS)
        );
        assert_eq!(body["to"], Value::Null);
    }
}
