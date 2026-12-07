//! [`NativeRuntime`]: one handle over every broker, plus the JSON method surface the daemon
//! forwards (`browser.*`, `device.session.*`, `computer_use.*`, `xcode.*`).
//!
//! Device sessions use the `device.session.*` namespace because `device.*` already names
//! Saqr's paired remote devices.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::audit::{AuditSink, Auditor, RetryReport};
use crate::browser::backend::{Appearance, BackendKind, BrowserBackend, Viewport};
use crate::browser::broker::{BrowserBroker, ConsoleFilter, NetworkFilter, OpenSession};
use crate::browser::external::{AttachRequest, ExternalBrowser};
use crate::browser::profile::ProfileRegistry;
use crate::clock::{Clock, MonotonicClock};
use crate::computer::backend::{DesktopBackend, HumanSignal, UnattachedDesktop};
use crate::computer::broker::{ActionRequest, ComputerUseBroker, LeaseRequest, SafetyMode};
use crate::computer::reconcile::{self, HistoryEvent, ReconcilePlan, ReplayReport};
use crate::device::backend::DeviceBackend;
use crate::device::broker::{DeviceBroker, Target};
use crate::device::platforms::{AdbBackend, SimctlBackend};
use crate::error::{CuError, Result};
use crate::exec::{CommandRunner, SystemRunner};
use crate::xcode::{
    self, McpPolicy, McpProbe, XcodeCommand, XcodeService, XcodeTarget, XcrunMcpProbe,
};

/// Method prefixes served by the runtime.
pub fn handles(method: &str) -> bool {
    method.starts_with("browser.")
        || method.starts_with("device.session.")
        || method.starts_with("computer_use.")
        || method.starts_with("xcode.")
}

/// Live dispatch or read-only replay (which never injects input).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeMode {
    Live,
    Replay,
}

/// Pluggable backends.
#[derive(Debug, Clone)]
pub struct Backends {
    pub browser: Vec<Arc<dyn BrowserBackend>>,
    pub devices: Vec<Arc<dyn DeviceBackend>>,
    pub desktop: Arc<dyn DesktopBackend>,
    pub runner: Arc<dyn CommandRunner>,
    pub mcp: Arc<dyn McpProbe>,
}

impl Backends {
    /// Real platform backends; anything the Desktop broker hosts reports itself unavailable.
    ///
    /// Headless Chromium is intentionally NOT registered globally on `platform_default()` so
    /// generic `browser.*` RPC calls cannot bypass the workflow governance gate; visual
    /// verification constructs its own governed headless runtime.
    pub fn platform_default() -> Self {
        let runner: Arc<dyn CommandRunner> = Arc::new(SystemRunner);
        Backends {
            browser: Vec::new(),
            devices: vec![
                Arc::new(SimctlBackend::new(runner.clone())),
                Arc::new(AdbBackend::new(runner.clone())),
            ],
            desktop: Arc::new(UnattachedDesktop),
            mcp: Arc::new(XcrunMcpProbe {
                runner: runner.clone(),
            }),
            runner,
        }
    }
}

/// Runtime settings.
#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    /// Root holding `browser-profiles/`.
    pub state_root: PathBuf,
    pub backends: Backends,
    pub safety_mode: SafetyMode,
    pub mcp_policy: McpPolicy,
    pub clock: Arc<dyn Clock>,
}

impl RuntimeConfig {
    pub fn new(state_root: PathBuf) -> Self {
        RuntimeConfig {
            state_root,
            backends: Backends::platform_default(),
            safety_mode: SafetyMode::ScopedLeases,
            mcp_policy: McpPolicy::default(),
            clock: Arc::new(MonotonicClock::default()),
        }
    }
}

/// Per-call context attested by the host, never by request params.
#[derive(Debug, Clone, Default)]
pub struct CallContext {
    /// Authenticated caller. Thread ids are bound to it, so one principal can never address
    /// another principal's sessions, grants or leases.
    pub principal: String,
    /// The host attests that this call comes from the human consent surface. Without it,
    /// params claiming human approval (`approved_by_human`, `by_human`, a `desktop` entry
    /// point) and policy changes are refused.
    pub human_present: bool,
}

impl CallContext {
    /// A call attested by the human consent surface.
    pub fn human(principal: impl Into<String>) -> Self {
        CallContext {
            principal: principal.into(),
            human_present: true,
        }
    }

    /// An agent / tool call: never carries human consent.
    pub fn agent(principal: impl Into<String>) -> Self {
        CallContext {
            principal: principal.into(),
            human_present: false,
        }
    }
}

/// Methods that change policy and therefore always need the consent surface.
/// `computer_use.human_input` too: human signals are observed by the Desktop, never posted by
/// an agent (the kill switch itself stays open to every caller because it only revokes).
/// `device.session.resume` returns control to the agent after a human handoff, and
/// `browser.profile.delete` destroys a person's durable browser state, so both need the person.
/// Restrictive calls (handoff, revoke, release, kill switch) stay open to agents.
const CONSENT_METHODS: &[&str] = &[
    "computer_use.mode.set",
    "computer_use.human_input",
    "device.session.resume",
    "browser.profile.delete",
];

/// Whether params assert a human decision.
fn claims_human(params: &Value) -> bool {
    params.get("approved_by_human").and_then(Value::as_bool) == Some(true)
        || params.get("by_human").and_then(Value::as_bool) == Some(true)
        || params.get("entry_point").and_then(Value::as_str) == Some("desktop")
        || params.get("consent").and_then(Value::as_bool) == Some(true)
        || params.get("visible_indicator").and_then(Value::as_bool) == Some(true)
}

/// Rewrites `thread_id` into the principal-scoped form used by every broker.
fn bind_thread(params: &Value, ctx: &CallContext) -> Result<Value> {
    let mut params = if params.is_null() {
        json!({})
    } else {
        params.clone()
    };
    if ctx.principal.is_empty() {
        return Ok(params);
    }
    if let Some(obj) = params.as_object_mut() {
        if let Some(t) = obj.get("thread_id") {
            let t = t
                .as_str()
                .ok_or_else(|| CuError::invalid("thread_id must be a string"))?;
            if t.contains("::") {
                return Err(CuError::invalid("thread_id must not contain `::`"));
            }
            let bound = format!("{}::{t}", ctx.principal);
            obj.insert("thread_id".to_owned(), Value::String(bound));
        }
    }
    Ok(params)
}

/// Active leases / sessions for telemetry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct LeaseCounts {
    pub browser_sessions: usize,
    pub browser_grants: usize,
    pub browser_profiles_open: usize,
    pub browser_recordings: usize,
    pub device_sessions: usize,
    pub device_agent_controlled: usize,
    pub computer_leases_active: usize,
    pub computer_leases_paused: usize,
    pub computer_queued_actions: usize,
    pub uncertain_effects: usize,
    pub kill_switches: u64,
}

impl LeaseCounts {
    pub fn total_active(&self) -> usize {
        self.browser_sessions
            + self.browser_grants
            + self.device_sessions
            + self.computer_leases_active
            + self.computer_leases_paused
    }
}

/// Stale-lease sweep result.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct SweepReport {
    pub browser_grants_expired: usize,
    pub computer_leases_expired: usize,
}

/// The runtime.
#[derive(Debug)]
pub struct NativeRuntime {
    pub browser: BrowserBroker,
    pub devices: DeviceBroker,
    pub computer: ComputerUseBroker,
    pub xcode: XcodeService,
    auditor: Auditor,
    replay: Arc<AtomicBool>,
    mcp_policy: McpPolicy,
}

#[derive(Debug, Deserialize)]
struct Thread {
    thread_id: String,
}

fn p<T: DeserializeOwned>(params: &Value) -> Result<T> {
    let v = if params.is_null() {
        json!({})
    } else {
        params.clone()
    };
    serde_json::from_value(v).map_err(|e| CuError::invalid(format!("invalid params: {e}")))
}

fn to_value<T: Serialize>(v: T) -> Result<Value> {
    serde_json::to_value(v).map_err(|_| CuError::internal("encode failed"))
}

impl NativeRuntime {
    pub fn open(config: RuntimeConfig, sink: AuditSink) -> Result<Self> {
        let auditor = Auditor::new(sink, config.clock.clone());
        let profiles = Arc::new(ProfileRegistry::open(&config.state_root)?);
        let replay = Arc::new(AtomicBool::new(false));
        Ok(NativeRuntime {
            browser: BrowserBroker::new(profiles, config.backends.browser.clone(), auditor.clone()),
            devices: DeviceBroker::new(config.backends.devices.clone(), auditor.clone()),
            computer: ComputerUseBroker::new(
                config.backends.desktop.clone(),
                auditor.clone(),
                config.safety_mode,
                replay.clone(),
            ),
            xcode: XcodeService::new(
                config.backends.runner.clone(),
                config.backends.mcp.clone(),
                auditor.clone(),
                config.state_root.join("xcode-logs"),
            ),
            auditor,
            replay,
            mcp_policy: config.mcp_policy,
        })
    }

    pub fn mode(&self) -> RuntimeMode {
        if self.replay.load(Ordering::SeqCst) {
            RuntimeMode::Replay
        } else {
            RuntimeMode::Live
        }
    }

    pub fn set_mode(&self, mode: RuntimeMode) {
        self.replay
            .store(mode == RuntimeMode::Replay, Ordering::SeqCst);
    }

    pub fn counts(&self) -> LeaseCounts {
        let b = self.browser.counts();
        let d = self.devices.counts();
        let c = self.computer.counts();
        LeaseCounts {
            browser_sessions: b.sessions,
            browser_grants: b.active_grants,
            browser_profiles_open: b.open_profiles,
            browser_recordings: b.recordings,
            device_sessions: d.sessions - d.ended,
            device_agent_controlled: d.agent_controlled,
            computer_leases_active: c.active_leases,
            computer_leases_paused: c.paused_leases,
            computer_queued_actions: c.queued_actions,
            uncertain_effects: c.uncertain_effects,
            kill_switches: c.kill_switches,
        }
    }

    /// Expires grants and leases past their monotonic deadline.
    pub fn sweep_expired(&self) -> SweepReport {
        SweepReport {
            browser_grants_expired: self.browser.sweep(),
            computer_leases_expired: self.computer.sweep(),
        }
    }

    /// Grants / leases a sweep would expire right now.
    pub fn expired_pending(&self) -> usize {
        self.browser.expired_pending() + self.computer.expired_pending()
    }

    pub fn outbox_len(&self) -> usize {
        self.auditor.outbox_len()
    }

    pub fn retry_outbox(&self, force: bool) -> RetryReport {
        self.auditor.retry_outbox(force)
    }

    /// Crash reconciliation: flags admitted-without-outcome effects (the caller records the
    /// returned `newly_uncertain` as `COMPUTER_USE.EFFECT.UNCERTAIN`) and blocks new control
    /// until a person reconciles every outstanding one.
    pub fn reconcile_history(&self, events: &[HistoryEvent]) -> ReconcilePlan {
        let plan = reconcile::plan(events);
        self.computer.load_uncertain(plan.outstanding.clone());
        plan
    }

    /// Read-only replay of recorded history. Never touches a backend.
    pub fn replay_history(&self, events: &[HistoryEvent]) -> ReplayReport {
        reconcile::replay(events)
    }

    /// The JSON method surface.
    pub fn dispatch(&self, method: &str, params: &Value, ctx: &CallContext) -> Result<Value> {
        if !ctx.human_present && (claims_human(params) || CONSENT_METHODS.contains(&method)) {
            return Err(CuError::forbidden(
                crate::error::codes::CONSENT_REQUIRED,
                "human approval must come from the consent surface, not from request params",
            ));
        }
        let bound = bind_thread(params, ctx)?;
        let params = &bound;
        if let Some(m) = method.strip_prefix("browser.") {
            return self.browser_method(m, params, ctx);
        }
        if let Some(m) = method.strip_prefix("device.session.") {
            return self.device_method(m, params);
        }
        if let Some(m) = method.strip_prefix("computer_use.") {
            return self.computer_method(m, params);
        }
        if let Some(m) = method.strip_prefix("xcode.") {
            return self.xcode_method(m, params);
        }
        Err(CuError::not_found(format!("unknown method `{method}`")))
    }

    fn browser_method(&self, m: &str, params: &Value, ctx: &CallContext) -> Result<Value> {
        #[derive(Deserialize)]
        struct Sid {
            thread_id: String,
            session_id: String,
        }
        #[derive(Deserialize)]
        struct WithRef {
            thread_id: String,
            session_id: String,
            r#ref: String,
            #[serde(default)]
            text: String,
            #[serde(default)]
            value: String,
        }
        let sid = |params: &Value| p::<Sid>(params);
        match m {
            "capabilities" => to_value(json!({"backends": self.browser.capabilities()})),
            "profile.list" => to_value(json!({"profiles": self.browser.profiles().list()?})),
            "profile.delete" => {
                #[derive(Deserialize)]
                struct D {
                    profile_id: String,
                }
                let d: D = p(params)?;
                to_value(json!({"deleted": self.browser.delete_profile(&d.profile_id)?}))
            }
            "session.open" => {
                #[derive(Deserialize)]
                struct O {
                    thread_id: String,
                    #[serde(flatten)]
                    open: OpenSessionParams,
                }
                let o: O = p(params)?;
                let req: OpenSession = o.open.into();
                if req.backend == Some(BackendKind::HeadlessChromium) && !ctx.human_present {
                    return Err(CuError::forbidden(
                        crate::error::codes::CONSENT_REQUIRED,
                        "headless browser sessions must go through workflow governance",
                    ));
                }
                to_value(self.browser.open_session(&o.thread_id, req)?)
            }
            "session.get" => {
                let s = sid(params)?;
                to_value(self.browser.session(&s.thread_id, &s.session_id)?)
            }
            "session.close" => {
                let s = sid(params)?;
                self.browser.close_session(&s.thread_id, &s.session_id)
            }
            "navigate" => {
                #[derive(Deserialize)]
                struct N {
                    thread_id: String,
                    session_id: String,
                    url: String,
                }
                let n: N = p(params)?;
                self.browser.navigate(&n.thread_id, &n.session_id, &n.url)
            }
            "snapshot" => {
                let s = sid(params)?;
                self.browser.snapshot(&s.thread_id, &s.session_id)
            }
            "click" => {
                let r: WithRef = p(params)?;
                self.browser.click(&r.thread_id, &r.session_id, &r.r#ref)
            }
            "type" => {
                let r: WithRef = p(params)?;
                self.browser
                    .type_text(&r.thread_id, &r.session_id, &r.r#ref, &r.text)
            }
            "select" => {
                let r: WithRef = p(params)?;
                self.browser
                    .select(&r.thread_id, &r.session_id, &r.r#ref, &r.value)
            }
            "screenshot" => {
                let s = sid(params)?;
                self.browser.screenshot(&s.thread_id, &s.session_id)
            }
            "console" => {
                let s = sid(params)?;
                self.browser
                    .console(&s.thread_id, &s.session_id, p::<ConsoleFilter>(params)?)
            }
            "network" => {
                let s = sid(params)?;
                self.browser
                    .network(&s.thread_id, &s.session_id, p::<NetworkFilter>(params)?)
            }
            "viewport" => {
                #[derive(Deserialize)]
                struct V {
                    thread_id: String,
                    session_id: String,
                    #[serde(default)]
                    preset: Option<String>,
                    #[serde(default)]
                    viewport: Option<Viewport>,
                }
                let v: V = p(params)?;
                self.browser
                    .viewport(&v.thread_id, &v.session_id, v.preset.as_deref(), v.viewport)
            }
            "appearance" => {
                #[derive(Deserialize)]
                struct A {
                    thread_id: String,
                    session_id: String,
                    appearance: Appearance,
                }
                let a: A = p(params)?;
                self.browser
                    .appearance(&a.thread_id, &a.session_id, a.appearance)
            }
            "recording" => {
                #[derive(Deserialize)]
                struct R {
                    thread_id: String,
                    session_id: String,
                    on: bool,
                    #[serde(default)]
                    consent: bool,
                    #[serde(default)]
                    visible_indicator: bool,
                }
                let r: R = p(params)?;
                self.browser.recording(
                    &r.thread_id,
                    &r.session_id,
                    r.on,
                    r.consent,
                    r.visible_indicator,
                )
            }
            "cookies" => {
                let s = sid(params)?;
                to_value(
                    json!({"cookies": self.browser.cookie_count(&s.thread_id, &s.session_id)?}),
                )
            }
            "external.open" => {
                #[derive(Deserialize)]
                struct E {
                    url: String,
                    #[serde(default = "default_browser")]
                    browser: ExternalBrowser,
                }
                let e: E = p(params)?;
                to_value(self.browser.pop_out(&e.url, e.browser)?)
            }
            "external.grant" => {
                let t: Thread = p(params)?;
                let req: AttachRequest = p(params)?;
                to_value(self.browser.grant(&t.thread_id, req)?)
            }
            "external.revoke" => {
                #[derive(Deserialize)]
                struct G {
                    grant_id: String,
                }
                let g: G = p(params)?;
                to_value(
                    json!({"revoked": self.browser.revoke_grant(&g.grant_id, "revoked_by_person")?}),
                )
            }
            "reading_room.open" => {
                #[derive(Deserialize)]
                struct R {
                    artifact_id: String,
                }
                let r: R = p(params)?;
                to_value(self.browser.open_reader(&r.artifact_id)?)
            }
            "reading_room.cookies" => {
                #[derive(Deserialize)]
                struct R {
                    reader_id: String,
                }
                let r: R = p(params)?;
                to_value(json!({"cookies": self.browser.reader_cookies(&r.reader_id)?}))
            }
            "reading_room.attempt" => {
                #[derive(Deserialize)]
                struct R {
                    reader_id: String,
                    op: String,
                }
                let r: R = p(params)?;
                self.browser.reader_attempt(&r.reader_id, &r.op)
            }
            "reading_room.close" => {
                #[derive(Deserialize)]
                struct R {
                    reader_id: String,
                }
                let r: R = p(params)?;
                to_value(json!({"closed": self.browser.close_reader(&r.reader_id)}))
            }
            other => Err(CuError::not_found(format!(
                "unknown method `browser.{other}`"
            ))),
        }
    }

    fn device_method(&self, m: &str, params: &Value) -> Result<Value> {
        #[derive(Deserialize)]
        struct Sid {
            thread_id: String,
            session_id: String,
        }
        match m {
            "list" => Ok(self.devices.list()),
            "open" => {
                #[derive(Deserialize)]
                struct O {
                    thread_id: String,
                    backend: String,
                    #[serde(default = "local")]
                    host_id: String,
                    device_id: String,
                    #[serde(default)]
                    device_generation: Option<u64>,
                }
                let o: O = p(params)?;
                self.devices.open(
                    &o.thread_id,
                    &o.backend,
                    &o.host_id,
                    &o.device_id,
                    o.device_generation,
                )
            }
            "frame" => {
                let s: Sid = p(params)?;
                self.devices.frame(&s.thread_id, &s.session_id)
            }
            "report" => {
                let s: Sid = p(params)?;
                to_value(self.devices.report(&s.thread_id, &s.session_id)?)
            }
            "snapshot" => {
                let s: Sid = p(params)?;
                self.devices.snapshot(&s.thread_id, &s.session_id)
            }
            "tap" => {
                #[derive(Deserialize)]
                struct T {
                    thread_id: String,
                    session_id: String,
                    target: Target,
                }
                let t: T = p(params)?;
                self.devices.tap(&t.thread_id, &t.session_id, &t.target)
            }
            "swipe" => {
                #[derive(Deserialize)]
                struct S {
                    thread_id: String,
                    session_id: String,
                    from: Target,
                    to: Target,
                    #[serde(default = "default_swipe")]
                    duration_ms: u32,
                }
                let s: S = p(params)?;
                self.devices
                    .swipe(&s.thread_id, &s.session_id, &s.from, &s.to, s.duration_ms)
            }
            "type" => {
                #[derive(Deserialize)]
                struct T {
                    thread_id: String,
                    session_id: String,
                    text: String,
                }
                let t: T = p(params)?;
                self.devices.type_text(&t.thread_id, &t.session_id, &t.text)
            }
            "deep_link" => {
                #[derive(Deserialize)]
                struct D {
                    thread_id: String,
                    session_id: String,
                    url: String,
                }
                let d: D = p(params)?;
                self.devices.deep_link(&d.thread_id, &d.session_id, &d.url)
            }
            "screenshot" => {
                let s: Sid = p(params)?;
                self.devices.screenshot(&s.thread_id, &s.session_id)
            }
            "recording" => {
                #[derive(Deserialize)]
                struct R {
                    thread_id: String,
                    session_id: String,
                    on: bool,
                    #[serde(default)]
                    consent: bool,
                    #[serde(default)]
                    visible_indicator: bool,
                }
                let r: R = p(params)?;
                self.devices.recording(
                    &r.thread_id,
                    &r.session_id,
                    r.on,
                    r.consent,
                    r.visible_indicator,
                )
            }
            "handoff" => {
                let s: Sid = p(params)?;
                self.devices.handoff(&s.thread_id, &s.session_id)
            }
            "resume" => {
                let s: Sid = p(params)?;
                self.devices.resume(&s.thread_id, &s.session_id)
            }
            "close" => {
                let s: Sid = p(params)?;
                self.devices.close(&s.thread_id, &s.session_id)
            }
            other => Err(CuError::not_found(format!(
                "unknown method `device.session.{other}`"
            ))),
        }
    }

    fn computer_method(&self, m: &str, params: &Value) -> Result<Value> {
        #[derive(Deserialize)]
        struct L {
            thread_id: String,
            lease_id: String,
            #[serde(default)]
            by_human: bool,
        }
        match m {
            "capabilities" => Ok(self.computer.capabilities()),
            "lease.acquire" => {
                let t: Thread = p(params)?;
                let req: LeaseRequest = p(params)?;
                to_value(self.computer.acquire(&t.thread_id, &req)?)
            }
            "lease.get" => {
                let l: L = p(params)?;
                to_value(self.computer.lease(&l.lease_id)?)
            }
            "lease.release" => {
                let l: L = p(params)?;
                to_value(json!({"released": self.computer.release(&l.thread_id, &l.lease_id)?}))
            }
            "lease.resume" => {
                let l: L = p(params)?;
                self.computer.resume(&l.thread_id, &l.lease_id, l.by_human)
            }
            "snapshot" => {
                let l: L = p(params)?;
                self.computer.snapshot(&l.thread_id, &l.lease_id)
            }
            "capture" => {
                let l: L = p(params)?;
                to_value(json!({"frame": self.computer.capture(&l.thread_id, &l.lease_id)?}))
            }
            "confirm" => {
                let l: L = p(params)?;
                to_value(json!({"confirmation": self.computer.confirm(&l.lease_id, l.by_human)?}))
            }
            "act" => {
                let t: Thread = p(params)?;
                let req: ActionRequest = p(params)?;
                to_value(self.computer.act(&t.thread_id, req)?)
            }
            "enqueue" => {
                let t: Thread = p(params)?;
                let req: ActionRequest = p(params)?;
                to_value(json!({"action_id": self.computer.enqueue(&t.thread_id, req)?}))
            }
            "drain" => to_value(json!({"outcomes": self.computer.drain()})),
            "human_input" => {
                let signal: HumanSignal = p(params)?;
                Ok(self.computer.human_signal(&signal))
            }
            "kill_switch" => {
                #[derive(Deserialize)]
                struct K {
                    #[serde(default = "hotkey")]
                    source: String,
                }
                let k: K = p(params)?;
                to_value(self.computer.kill_switch(&k.source))
            }
            "mode.set" => {
                #[derive(Deserialize)]
                struct M {
                    mode: SafetyMode,
                }
                let mm: M = p(params)?;
                to_value(
                    json!({"mode": mm.mode, "queued_flushed": self.computer.set_mode(mm.mode)}),
                )
            }
            "uncertain" => to_value(json!({"uncertain": self.computer.uncertain()})),
            "reconcile" => {
                #[derive(Deserialize)]
                struct R {
                    action_id: String,
                    #[serde(default)]
                    by_human: bool,
                }
                let r: R = p(params)?;
                to_value(json!({"reconciled": self.computer.reconcile(&r.action_id, r.by_human)?}))
            }
            other => Err(CuError::not_found(format!(
                "unknown method `computer_use.{other}`"
            ))),
        }
    }

    fn xcode_method(&self, m: &str, params: &Value) -> Result<Value> {
        #[derive(Deserialize)]
        struct Plan {
            #[serde(default)]
            target: Option<XcodeTarget>,
            #[serde(flatten)]
            command: XcodeCommand,
            #[serde(default)]
            settings: std::collections::BTreeMap<String, String>,
            #[serde(default)]
            flags: Vec<String>,
        }
        let plan_of = |params: &Value| -> Result<xcode::CommandPlan> {
            let pl: Plan = p(params)?;
            let settings: Vec<(String, String)> = pl.settings.into_iter().collect();
            xcode::plan(pl.target.as_ref(), &pl.command, &settings, &pl.flags)
        };
        match m {
            "capabilities" => Ok(self.xcode.capabilities(&self.mcp_policy)),
            "plan" => to_value(plan_of(params)?),
            "run" => {
                let t: Thread = p(params)?;
                let plan = plan_of(params)?;
                self.xcode.run(&t.thread_id, plan)
            }
            "diagnostics" => {
                #[derive(Deserialize)]
                struct D {
                    output: String,
                }
                let d: D = p(params)?;
                to_value(xcode::parse_diagnostics(&d.output))
            }
            other => Err(CuError::not_found(format!(
                "unknown method `xcode.{other}`"
            ))),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct OpenSessionParams {
    #[serde(default)]
    backend: Option<BackendKind>,
    #[serde(default)]
    profile: Option<String>,
    #[serde(default)]
    grant_id: Option<String>,
    #[serde(default)]
    url: Option<String>,
}

impl From<OpenSessionParams> for OpenSession {
    fn from(o: OpenSessionParams) -> Self {
        OpenSession {
            backend: o.backend,
            profile: o.profile,
            grant_id: o.grant_id,
            url: o.url,
            origin_secret: None,
        }
    }
}

fn default_browser() -> ExternalBrowser {
    ExternalBrowser::SystemDefault
}

fn local() -> String {
    "local".to_owned()
}

fn default_swipe() -> u32 {
    300
}

fn hotkey() -> String {
    "hotkey".to_owned()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::error::codes;

    #[test]
    fn threads_are_bound_to_the_principal_and_consent_is_host_attested() {
        let alice = CallContext::human("local-uid:1");
        let bound = bind_thread(&json!({"thread_id": "t"}), &alice).unwrap();
        assert_eq!(bound["thread_id"], "local-uid:1::t");
        assert!(bind_thread(&json!({"thread_id": "x::t"}), &alice).is_err());
        assert!(claims_human(&json!({"approved_by_human": true})));
        assert!(claims_human(&json!({"entry_point": "desktop"})));
        assert!(claims_human(
            &json!({"consent": true, "visible_indicator": true})
        ));
        assert!(!claims_human(&json!({"by_human": false})));

        let dir = std::env::temp_dir().join(format!("cu-rt-{}", uuid::Uuid::new_v4().simple()));
        let rt =
            NativeRuntime::open(RuntimeConfig::new(dir.clone()), crate::memory_sink().0).unwrap();
        let agent = CallContext::agent("agent");
        let e = rt
            .dispatch(
                "computer_use.lease.resume",
                &json!({"thread_id": "t", "lease_id": "l", "by_human": true}),
                &agent,
            )
            .unwrap_err();
        assert_eq!(e.code, codes::CONSENT_REQUIRED);
        let e = rt
            .dispatch("browser.external.grant", &json!({"thread_id": "t", "backend": "cdp_chromium", "tab_id": "T", "origin": "https://a.test", "approved_by_human": true}), &agent)
            .unwrap_err();
        assert_eq!(e.code, codes::CONSENT_REQUIRED);
        for m in ["device.session.resume", "browser.profile.delete"] {
            let e = rt
                .dispatch(
                    m,
                    &json!({"thread_id": "t", "session_id": "s", "profile_id": "p"}),
                    &agent,
                )
                .unwrap_err();
            assert_eq!(e.code, codes::CONSENT_REQUIRED, "{m}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod serialization_tests;
