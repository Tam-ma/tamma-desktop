#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

//! Reusable full-stack test frame for `blocks.v1` integration tests.
//!
//! Runs the real `tammad` IPC dispatcher (`ipc::blocks_v1::dispatch_with_piece`), the real
//! caretaker sweep (`ipc::blocks_v1::caretaker_sweep_once_with_piece`), the real `ProviderHub`
//! with stand-in program binaries, real `Workflows` SQLite state, and real `BrainService`
//! seat-token + DPoP signing against a scriptable local HTTP stand-in server.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use serde_json::{json, Value};
use tamma_brain_client::protocol::SeatTier;
use tamma_brain_client::service::{BrainConfig, BrainService, RefusingExecutor, SetSessionParams};
use tamma_brain_client::MemorySeatVault;
use tamma_core::StateRoot;
#[cfg(unix)]
use tamma_providers::chains::ChainEntry;
#[cfg(unix)]
use tamma_providers::hub::{
    AmbientEnv, HubConfig, ProviderHub, RegisterSpec, RoleRanking, RolesSetSpec,
};
use tamma_store::Store;
use tamma_workflows::{Workflows, WorkflowsConfig};
use tammad::blocks_v1_loop::LoopTickOutcome;
use tammad::ipc::router::ServerState;
use tammad::ipc::rpc::RpcError;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

/// Recorded HTTP request received by [`ScriptedServer`].
#[derive(Debug, Clone)]
pub struct RecordedHttpRequest {
    pub method: String,
    pub path: String,
    pub authorization: Option<String>,
    pub dpop: Option<String>,
    pub body: Value,
}

pub type ServerHandler = Arc<dyn Fn(&RecordedHttpRequest) -> (u16, Value) + Send + Sync + 'static>;

/// Scriptable local HTTP stand-in server for `blocks.v1` endpoints.
pub struct ScriptedServer {
    pub url: String,
    requests: Arc<Mutex<Vec<RecordedHttpRequest>>>,
    handler: Arc<Mutex<ServerHandler>>,
}

impl ScriptedServer {
    pub async fn spawn<F>(initial_handler: F) -> Self
    where
        F: Fn(&RecordedHttpRequest) -> (u16, Value) + Send + Sync + 'static,
    {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let handler: Arc<Mutex<ServerHandler>> = Arc::new(Mutex::new(Arc::new(initial_handler)));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let reqs_bg = Arc::clone(&requests);
        let handler_bg = Arc::clone(&handler);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut raw = Vec::new();
                let mut buf = [0u8; 8192];
                let mut expected_total: Option<usize> = None;
                loop {
                    let n =
                        match tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf))
                            .await
                        {
                            Ok(Ok(0)) | Err(_) => break,
                            Ok(Ok(n)) => n,
                            Ok(Err(_)) => break,
                        };
                    raw.extend_from_slice(&buf[..n]);
                    if expected_total.is_none() {
                        if let Some(hdr_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            let hdr_str = String::from_utf8_lossy(&raw[..hdr_end]);
                            let content_len = hdr_str
                                .lines()
                                .find_map(|l| {
                                    let (k, v) = l.split_once(':')?;
                                    if k.eq_ignore_ascii_case("content-length") {
                                        v.trim().parse::<usize>().ok()
                                    } else {
                                        None
                                    }
                                })
                                .unwrap_or(0);
                            expected_total = Some(hdr_end + 4 + content_len);
                        }
                    }
                    if let Some(tot) = expected_total {
                        if raw.len() >= tot {
                            break;
                        }
                    }
                }
                if raw.is_empty() {
                    continue;
                }
                let req = parse_http_request(&raw);
                reqs_bg.lock().unwrap().push(req.clone());
                let h = Arc::clone(&handler_bg.lock().unwrap());
                let (status, resp_val) = h(&req);
                let body = serde_json::to_string(&resp_val).unwrap();
                let reason = match status {
                    200 => "OK",
                    400 => "Bad Request",
                    401 => "Unauthorized",
                    403 => "Forbidden",
                    409 => "Conflict",
                    426 => "Upgrade Required",
                    429 => "Too Many Requests",
                    503 => "Service Unavailable",
                    _ => "Status",
                };
                let http = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(http.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        Self {
            url: format!("http://{addr}"),
            requests,
            handler,
        }
    }

    pub fn set_handler<F>(&self, next: F)
    where
        F: Fn(&RecordedHttpRequest) -> (u16, Value) + Send + Sync + 'static,
    {
        *self.handler.lock().unwrap() = Arc::new(next);
    }

    pub fn requests(&self) -> Vec<RecordedHttpRequest> {
        self.requests.lock().unwrap().clone()
    }

    pub fn clear_requests(&self) {
        self.requests.lock().unwrap().clear();
    }
}

fn parse_http_request(raw: &[u8]) -> RecordedHttpRequest {
    let hdr_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or(raw.len());
    let head = String::from_utf8_lossy(&raw[..hdr_end]);
    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_owned();
    let path = parts.next().unwrap_or("").to_owned();
    let mut authorization = None;
    let mut dpop = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("authorization") {
                authorization = Some(v.trim().to_owned());
            } else if k.eq_ignore_ascii_case(tamma_brain_client::protocol::DPOP_HEADER) {
                dpop = Some(v.trim().to_owned());
            }
        }
    }
    let body_bytes = if hdr_end + 4 <= raw.len() {
        &raw[hdr_end + 4..]
    } else {
        &[]
    };
    let body = serde_json::from_slice(body_bytes).unwrap_or(Value::Null);
    RecordedHttpRequest {
        method,
        path,
        authorization,
        dpop,
        body,
    }
}

/// Builds a synthetic unsigned JWT carrying `"sub"` and a far-future `"exp"` so
/// `BrainService::signed_in_identity()` and `seat_bearer()` work in full-stack tests.
pub fn make_test_seat_jwt(subject: &str) -> String {
    let hdr = URL_SAFE_NO_PAD.encode(r#"{"alg":"EdDSA","typ":"JWT"}"#);
    let payload_json = json!({
        "sub": subject,
        "exp": 4_102_444_800u64,
        "tamma_ai_enabled": true,
        "seat_tier": "pro",
    })
    .to_string();
    let payload = URL_SAFE_NO_PAD.encode(payload_json.as_bytes());
    let sig = URL_SAFE_NO_PAD.encode(b"test-signature");
    format!("{hdr}.{payload}.{sig}")
}

/// Full-stack `blocks.v1` test harness wiring real `ServerState`, `Workflows`, `ProviderHub`,
/// `BrainService`, IPC dispatcher, caretaker sweep, and [`ScriptedServer`].
pub struct BlocksV1TestFrame {
    pub state_dir: tempfile::TempDir,
    pub bin_dir: tempfile::TempDir,
    pub run_dir: PathBuf,
    pub home_dir: PathBuf,
    pub vault: Arc<MemorySeatVault>,
    pub server: ScriptedServer,
    pub state: Arc<ServerState>,
    pub piece: u32,
}

impl BlocksV1TestFrame {
    pub async fn new<F>(server_handler: F) -> Self
    where
        F: Fn(&RecordedHttpRequest) -> (u16, Value) + Send + Sync + 'static,
    {
        let state_dir = tempfile::tempdir().unwrap();
        let bin_dir = tempfile::tempdir().unwrap();
        let run_dir = state_dir.path().join("repo");
        let home_dir = state_dir.path().join("home");
        std::fs::create_dir_all(&run_dir).unwrap();
        std::fs::create_dir_all(&home_dir).unwrap();
        let vault = Arc::new(MemorySeatVault::new());
        let server = ScriptedServer::spawn(server_handler).await;
        let state = build_server_state(state_dir.path(), &home_dir, &vault, &server.url);
        Self {
            state_dir,
            bin_dir,
            run_dir,
            home_dir,
            vault,
            server,
            state,
            piece: 1,
        }
    }

    pub fn workflows(&self) -> Arc<Workflows> {
        self.state.workflows.clone().unwrap()
    }

    #[cfg(unix)]
    pub fn providers(&self) -> Arc<ProviderHub> {
        self.state.providers.clone().unwrap()
    }

    /// Signs in `BrainService` as `subject` through the real `BrainService::set_session` path
    /// so both the shared in-memory seat vault and `BrainService`'s session cache update together.
    pub async fn sign_in(&self, subject: &str) {
        self.state
            .brain
            .as_ref()
            .unwrap()
            .set_session(SetSessionParams {
                seat_jwt: make_test_seat_jwt(subject),
                seat_tier: Some(SeatTier::Pro),
                auto_register_device: Some(false),
            })
            .await
            .unwrap();
    }

    /// Signs out `BrainService` through the real `BrainService::clear_session` path.
    pub fn sign_out(&self) {
        let _ = self.state.brain.as_ref().unwrap().clear_session().unwrap();
    }

    /// Simulates a full daemon restart on the exact same state root, SQLite files, and seat vault.
    pub fn restart(&mut self) {
        self.state.shutdown.cancel();
        let next = build_server_state(
            self.state_dir.path(),
            &self.home_dir,
            &self.vault,
            &self.server.url,
        );
        self.state = next;
    }

    /// Registers a stand-in Claude (`stream_json`) account in the real `ProviderHub` and runs the
    /// real short contract trial (`run_short_program_trial`) so the stand-in earns its trial row
    /// through the real hub (never faked by hand).
    #[cfg(unix)]
    pub fn register_claude_account(&self, id: &str, binary: &Path, models: Vec<String>) {
        self.providers()
            .register(RegisterSpec {
                account_home: tamma_providers::registry::AccountHome::Isolated,
                instance_id: id.into(),
                driver: "claude".into(),
                display_name: None,
                account: Some(id.into()),
                plan: None,
                billing: None,
                accent_color: None,
                enabled: Some(true),
                models,
                config: Some(json!({
                    "binary": binary.to_string_lossy(),
                    "transport": "stream_json",
                })),
                env: Default::default(),
                plan_limits: Vec::new(),
                credential: None,
            })
            .unwrap();
        let ver = tammad::blocks_v1_executor::DaemonStepExecutor::probe_binary_version(
            &binary.to_string_lossy(),
        );
        if !ver.is_empty()
            && ver != "unknown"
            && !self
                .workflows()
                .blocks_v1_has_passed_program_trial("claudeAgent", &ver)
                .unwrap_or(false)
            && tammad::blocks_v1_executor::run_short_program_trial(
                &self.providers(),
                id,
                "claudeAgent",
                &ver,
            )
        {
            let _ = self
                .workflows()
                .blocks_v1_record_real_program_trial("claudeAgent", &ver, true);
        }
    }

    #[cfg(unix)]
    pub fn set_single_model_rankings(&self, instance_id: &str, model: &str) {
        let entry = ChainEntry {
            instance_id: instance_id.to_owned(),
            model: model.to_owned(),
            tier: None,
            allow_roles: Vec::new(),
            deny_roles: Vec::new(),
        };
        self.providers()
            .set_roles(RolesSetSpec {
                roles: vec![
                    RoleRanking {
                        role: "developer".to_owned(),
                        entries: vec![entry.clone()],
                        rules: None,
                    },
                    RoleRanking {
                        role: "reviewer".to_owned(),
                        entries: vec![entry],
                        rules: None,
                    },
                ],
                expected_revision: None,
            })
            .unwrap();
    }

    /// Calls `ipc::blocks_v1::dispatch_with_piece` with `spawn_bg = false` for deterministic
    /// step-by-step testing via [`Self::sweep`].
    pub async fn ipc(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        tammad::ipc::blocks_v1::dispatch_with_piece(
            &self.state,
            method,
            Some(params),
            self.piece,
            false,
        )
        .await
    }

    /// Calls `ipc::blocks_v1::dispatch_with_piece` with `spawn_bg = true` (production behavior).
    pub async fn ipc_with_bg(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        tammad::ipc::blocks_v1::dispatch_with_piece(
            &self.state,
            method,
            Some(params),
            self.piece,
            true,
        )
        .await
    }

    /// Starts a run through `blocks_v1.start` IPC.
    pub async fn start_run(
        &self,
        run_id: &str,
        flow: &str,
        work_key: &str,
        inputs: Value,
        project_id: Option<&str>,
    ) -> Result<Value, RpcError> {
        let mut params = json!({
            "run_id": run_id,
            "flow": flow,
            "work_key": work_key,
            "inputs": inputs,
            "run_folder": self.run_dir.to_string_lossy(),
        });
        if let Some(pid) = project_id {
            params["project_id"] = json!(pid);
        }
        self.ipc("blocks_v1.start", params).await
    }

    /// Runs one real caretaker sweep (`caretaker_sweep_once_with_piece`).
    pub async fn sweep(&self) -> Vec<(String, LoopTickOutcome)> {
        tammad::ipc::blocks_v1::caretaker_sweep_once_with_piece(&self.state, self.piece).await
    }

    pub async fn open_card(&self, run_id: &str) -> Value {
        self.ipc("blocks_v1.open_card", json!({ "run_id": run_id }))
            .await
            .unwrap()
    }

    pub async fn click(&self, card_id: &str, button_id: &str, words: Option<&str>) -> Value {
        let mut params = json!({
            "card_id": card_id,
            "button_id": button_id,
        });
        if let Some(w) = words {
            params["words"] = json!(w);
        }
        self.ipc("blocks_v1.answer", params).await.unwrap()
    }

    pub async fn send_message(&self, run_id: &str, text: &str) -> Value {
        self.ipc(
            "blocks_v1.message",
            json!({ "run_id": run_id, "text": text }),
        )
        .await
        .unwrap()
    }

    pub async fn stop_run(&self, run_id: &str) -> Value {
        self.ipc("blocks_v1.stop", json!({ "run_id": run_id }))
            .await
            .unwrap()
    }

    pub async fn late_no(&self, run_id: &str) -> Value {
        self.ipc("blocks_v1.late_no", json!({ "run_id": run_id }))
            .await
            .unwrap()
    }

    pub async fn list_runs(&self) -> Value {
        self.ipc("blocks_v1.list", json!({})).await.unwrap()
    }

    pub async fn report(&self, run_id: &str) -> Value {
        self.ipc("blocks_v1.report", json!({ "run_id": run_id }))
            .await
            .unwrap()
    }
}

fn build_server_state(
    state_dir: &Path,
    home_dir: &Path,
    vault: &Arc<MemorySeatVault>,
    server_url: &str,
) -> Arc<ServerState> {
    let root = StateRoot::open(state_dir).unwrap();
    let store = Store::open(&root, Default::default()).unwrap();
    let mut state = ServerState::new(
        store,
        root,
        CancellationToken::new(),
        Duration::from_secs(1),
    );
    let wf_cfg = WorkflowsConfig::new(
        state_dir.to_path_buf(),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    state.workflows = Some(Arc::new(
        Workflows::open(wf_cfg, tamma_workflows::null_sink()).unwrap(),
    ));
    #[cfg(unix)]
    {
        let sink: tamma_providers::events::EventSink = Arc::new(|_| {});
        let mut ambient = vec![
            (
                "PATH".to_owned(),
                "/usr/bin:/bin:/usr/sbin:/sbin".to_owned(),
            ),
            ("HOME".to_owned(), home_dir.to_string_lossy().into_owned()),
        ];
        if let Ok(path) = std::env::var("PATH") {
            ambient[0].1 = path;
        }
        let hub_cfg = HubConfig {
            secrets: None,
            providers_dir: state_dir.join("providers"),
            factory: Arc::new(tamma_providers::drivers::OfficialDriverFactory),
            clock: Arc::new(tamma_providers::clock::SystemClock),
            ambient: AmbientEnv::Fixed(ambient),
            default_mcp_servers: Vec::new(),
            env_secrets: Arc::new(tamma_providers::env_secrets::MemoryEnvSecrets::default()),
            sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
        };
        state.providers = Some(Arc::new(
            ProviderHub::open(
                hub_cfg,
                sink,
                tamma_core::agent_pids::AgentPidRegistry::new(),
            )
            .unwrap(),
        ));
    }
    #[cfg(not(unix))]
    let _ = home_dir;

    let mut brain_cfg = BrainConfig::new(state_dir.join("brain"));
    brain_cfg.vault = vault.clone();
    brain_cfg.url_override = Some(server_url.to_owned());
    let brain = Arc::new(BrainService::open(brain_cfg, Arc::new(RefusingExecutor)).unwrap());
    brain.store().set_url(server_url).unwrap();
    state.brain = Some(brain);
    Arc::new(state)
}

/// Writes an executable Python 3 stand-in Claude (`stream-json`) script to `dir/name`.
#[cfg(unix)]
pub fn write_standin_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let script = dir.join(name);
    std::fs::write(&script, body).unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();
    script
}

/// Writes a stand-in Claude binary that:
/// - answers `--version` with `claude 2.1.358`
/// - answers `get_binary_version` and `get_effective_settings`
/// - reads the prompt from `stdin`
/// - on `DRAFT_STEP`, sends a real `can_use_tool` request for `Read` on `read_target` and logs
///   the daemon's `behavior` (`allow` / `deny`) to `log_path` before returning `RESULT: done`
/// - on `REVIEW_STEP`, returns `RESULT: ok`.
#[cfg(unix)]
pub fn write_tool_asking_standin_claude(
    dir: &Path,
    read_target: &Path,
    log_path: &Path,
) -> PathBuf {
    let target_json = serde_json::to_string(&read_target.to_string_lossy().as_ref()).unwrap();
    let log_json = serde_json::to_string(&log_path.to_string_lossy().as_ref()).unwrap();
    let body = format!(
        r#"#!/usr/bin/env python3
import json, sys

if "--version" in sys.argv:
    print("claude 2.1.358")
    sys.exit(0)

def first_prompt():
    settings = {{"permissions": {{"ask": ["*"]}}, "disableAllHooks": True, "sandbox": {{"autoAllowBashIfSandboxed": False}}}}
    for _ in range(2):
        raw = sys.stdin.readline()
        if not raw:
            return ""
        asked = json.loads(raw)
        version = asked["request"]["subtype"] == "get_binary_version"
        answer = {{"version": "2.1.358"}} if version else {{"effective": settings, "sources": []}}
        print(json.dumps({{"type": "control_response", "response": {{"subtype": "success", "request_id": asked["request_id"], "response": answer}}}}), flush=True)
    return sys.stdin.readline()

prompt_line = first_prompt()
if not prompt_line:
    sys.exit(2)

if "Contract trial:" in prompt_line:
    print(json.dumps({{"type": "system", "subtype": "init", "session_id": "sess-frame-trial", "tools": []}}), flush=True)
    print(json.dumps({{"type": "result", "subtype": "success", "is_error": False, "session_id": "sess-frame-trial", "result": "TRIAL_OK"}}), flush=True)
    sys.exit(0)

if "DRAFT_STEP" in prompt_line:
    print(json.dumps({{
        "type": "control_request",
        "request_id": "tool-req-1",
        "request": {{
            "subtype": "can_use_tool",
            "tool_name": "Read",
            "input": {{"file_path": {target_json}}},
        }},
    }}), flush=True)
    decision_line = sys.stdin.readline()
    with open({log_json}, "a", encoding="utf-8") as f:
        f.write(decision_line)
    text = "Draft completed after reading file\nRESULT: done"
elif "REVIEW_STEP" in prompt_line:
    text = "Review completed in a fresh start\nRESULT: ok"
else:
    text = "Step completed\nRESULT: done"

print(json.dumps({{
    "type": "result",
    "subtype": "success",
    "is_error": False,
    "session_id": "sess-frame",
    "result": text,
}}), flush=True)
"#
    );
    write_standin_script(dir, "standin-claude-frame", &body)
}

/// Returns a piece-1 block response (`draft` -> `review` with `check` -> `ask_person`).
pub fn make_threat_model_block(run_id: &str) -> Value {
    json!({
        "form_version": "4.0",
        "piece": 1,
        "run_id": run_id,
        "flow": "threat-model",
        "version": "1.0.0",
        "block": "b1",
        "number": 1,
        "ends_as_done": ["done"],
        "state": {},
        "at_limit": [],
        "parts": {},
        "settings": {},
        "texts": {
            "q_final": {
                "question": "Approve the threat model?",
                "options": { "approve": "Approve", "revise": "Revise" }
            }
        },
        "app_parts": {},
        "definition": {
            "stage_id": "b1",
            "state": {},
            "inside": {
                "stages": [
                    {
                        "kind": "task",
                        "stage_id": "draft",
                        "title": "Draft",
                        "work": "write",
                        "brief": "DRAFT_STEP: write the threat model",
                        "done_when": "document",
                        "allowed_tools": ["read", "grep", "glob"],
                        "options": ["done"],
                        "routes": { "done": { "goto": "review" } }
                    },
                    {
                        "kind": "task",
                        "stage_id": "review",
                        "title": "Review",
                        "work": "review",
                        "check": { "good": "ok" },
                        "brief": "REVIEW_STEP: check the threat model",
                        "allowed_tools": ["read", "grep", "glob"],
                        "options": ["ok", "needs_changes"],
                        "routes": {
                            "ok": { "goto": "ask_person" },
                            "needs_changes": { "goto": "draft" }
                        }
                    },
                    {
                        "kind": "ask",
                        "stage_id": "ask_person",
                        "who": "person",
                        "title": "Final Approval",
                        "question": "q_final",
                        "no": "revise",
                        "options": ["approve", "revise"],
                        "routes": {
                            "approve": { "end": "done" },
                            "revise": { "goto": "draft" }
                        }
                    }
                ]
            },
            "options": ["done", "stopped"],
            "routes": {
                "done": { "end": "done" },
                "stopped": { "end": "stopped" }
            }
        }
    })
}

/// Returns an exact wire-valid ended response for `/report` or `/where`.
pub fn make_ended_response(
    run_id: &str,
    flow: &str,
    version: &str,
    number: u64,
    ended: &str,
) -> Value {
    json!({
        "run_id": run_id,
        "flow": flow,
        "version": version,
        "number": number,
        "ended": ended,
        "state": {},
    })
}

/// Returns an exact wire-valid acknowledgement response for `/end`.
pub fn make_end_ack_response(run_id: &str, ended: &str) -> Value {
    json!({
        "run_id": run_id,
        "ended": ended,
    })
}
