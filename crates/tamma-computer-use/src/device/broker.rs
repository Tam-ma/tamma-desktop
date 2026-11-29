//! The unified `device_*` session broker.
//!
//! A session pins `(host_id, device_id, device_generation)` before any input. Before every
//! operation the broker drains the backend's frames into the bounded latest-frame queue and
//! applies its signals: rotation, replacement, disconnect, capture denial and SSH loss bump the
//! geometry generation and expire every `dev-ref`; replacement and link loss end control.
//! Input follows a single controller: a human handoff pauses agent input *before* control
//! transfers, and only an explicit resume (which revalidates geometry) hands it back.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::backend::*;
use super::frames::{FrameReport, Geometry, LatestFrameQueue};
use crate::audit::{lock, AuditEvent, Auditor};
use crate::error::{codes, CuError, ErrorKind, Result};

const REF_PREFIX: &str = "dev-ref=g";
/// Frames held per session.
pub const FRAME_QUEUE_CAPACITY: usize = 3;

/// The pinned target of a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevicePin {
    pub host_id: String,
    pub device_id: String,
    pub device_generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Controller {
    Agent,
    Human,
}

#[derive(Debug)]
struct Session {
    session_id: String,
    thread_id: String,
    backend: usize,
    pin: DevicePin,
    geometry: Geometry,
    refs: HashMap<String, UiElement>,
    queue: LatestFrameQueue,
    controller: Controller,
    paused: bool,
    capture: CaptureState,
    ended: Option<(&'static str, String)>,
    recording: bool,
}

/// A point in pane coordinates, bound to the geometry generation it was computed against.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct PanePoint {
    pub x: f64,
    pub y: f64,
    pub pane_width: u32,
    pub pane_height: u32,
    pub geometry_generation: u64,
}

/// An input target: a snapshot ref or a geometry-bound pane point.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum Target {
    Ref { r#ref: String },
    Point(PanePoint),
}

/// Telemetry counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct DeviceCounts {
    pub sessions: usize,
    pub agent_controlled: usize,
    pub human_controlled: usize,
    pub ended: usize,
}

/// The broker.
pub struct DeviceBroker {
    backends: Vec<Arc<dyn DeviceBackend>>,
    auditor: Auditor,
    sessions: Mutex<HashMap<String, Session>>,
}

impl std::fmt::Debug for DeviceBroker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceBroker")
            .field(
                "backends",
                &self.backends.iter().map(|b| b.name()).collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

impl DeviceBroker {
    pub fn new(backends: Vec<Arc<dyn DeviceBackend>>, auditor: Auditor) -> Self {
        DeviceBroker {
            backends,
            auditor,
            sessions: Mutex::new(HashMap::new()),
        }
    }

    pub fn counts(&self) -> DeviceCounts {
        let st = lock(&self.sessions);
        let mut c = DeviceCounts {
            sessions: st.len(),
            ..DeviceCounts::default()
        };
        for s in st.values() {
            if s.ended.is_some() {
                c.ended += 1;
            } else if s.controller == Controller::Agent && !s.paused {
                c.agent_controlled += 1;
            } else {
                c.human_controlled += 1;
            }
        }
        c
    }

    /// Devices and honest backend availability.
    pub fn list(&self) -> Value {
        let mut devices = Vec::new();
        let mut backends = Vec::new();
        for b in &self.backends {
            let caps = b.capabilities();
            let listed = if caps.available {
                b.list()
            } else {
                Ok(Vec::new())
            };
            match listed {
                Ok(list) => devices.extend(list),
                Err(e) => {
                    backends.push(json!({"capabilities": caps, "error": e}));
                    continue;
                }
            }
            backends.push(json!({"capabilities": caps}));
        }
        json!({"devices": devices, "backends": backends})
    }

    fn find_backend(&self, name: &str, host_id: &str) -> Result<usize> {
        self.backends
            .iter()
            .position(|b| b.name() == name && b.host_id() == host_id)
            .ok_or_else(|| CuError::not_found("unknown device backend / host"))
    }

    /// Pins and opens a device for `thread_id`.
    pub fn open(
        &self,
        thread_id: &str,
        backend: &str,
        host_id: &str,
        device_id: &str,
        expected_generation: Option<u64>,
    ) -> Result<Value> {
        if thread_id.is_empty() {
            return Err(CuError::invalid("thread_id is required"));
        }
        let idx = self.find_backend(backend, host_id)?;
        let b = self.backends[idx].clone();
        let caps = b.capabilities();
        if !caps.available {
            return Err(CuError::unavailable(
                caps.reason
                    .unwrap_or_else(|| "backend unavailable".to_owned()),
            ));
        }
        // Pin before launching or sending input: the device must be listed by this host.
        if !b.list()?.iter().any(|d| d.device_id == device_id) {
            return Err(CuError::not_found("the device is not listed by this host"));
        }
        let mut st = lock(&self.sessions);
        if st
            .values()
            .any(|s| s.ended.is_none() && s.pin.host_id == host_id && s.pin.device_id == device_id)
        {
            return Err(CuError::new(
                ErrorKind::Conflict,
                codes::NOT_CONTROLLER,
                "the device already has a controller session",
            ));
        }
        let opened = b.open(device_id)?;
        if expected_generation.is_some_and(|g| g != opened.generation) {
            return Err(CuError::new(
                ErrorKind::Conflict,
                codes::DEVICE_NOT_PINNED,
                "the device generation changed since it was selected",
            ));
        }
        let geometry = Geometry {
            generation: 1,
            orientation: opened.orientation,
            width: opened.width,
            height: opened.height,
        };
        let session = Session {
            session_id: format!("ds_{}", uuid::Uuid::new_v4().simple()),
            thread_id: thread_id.to_owned(),
            backend: idx,
            pin: DevicePin {
                host_id: host_id.to_owned(),
                device_id: device_id.to_owned(),
                device_generation: opened.generation,
            },
            geometry,
            refs: HashMap::new(),
            queue: LatestFrameQueue::new(
                FRAME_QUEUE_CAPACITY,
                opened.generation,
                opened.orientation,
            ),
            controller: Controller::Agent,
            paused: false,
            capture: opened.capture.clone(),
            ended: None,
            recording: false,
        };
        let out = json!({
            "session_id": session.session_id,
            "pin": session.pin,
            "geometry": session.geometry,
            "capture": session.capture,
            "capabilities": caps,
        });
        self.auditor.record(
            AuditEvent::new(
                "DEVICE_SESSION.SESSION.OPENED",
                json!({"session_id": session.session_id, "pin": session.pin, "backend": backend}),
            )
            .tag("threadId", thread_id)
            .tag("deviceSession", &session.session_id),
        );
        st.insert(session.session_id.clone(), session);
        Ok(out)
    }

    /// Drains frames and applies signals for one session.
    fn sync(&self, s: &mut Session) {
        let b = &self.backends[s.backend];
        let (frames, signals) = b.poll(&s.pin.device_id);
        for signal in signals {
            let reason = match &signal {
                DeviceSignal::Rotated {
                    orientation,
                    width,
                    height,
                } => {
                    s.geometry.orientation = *orientation;
                    s.geometry.width = *width;
                    s.geometry.height = *height;
                    s.queue.reset(s.pin.device_generation, *orientation);
                    "rotation"
                }
                DeviceSignal::Disconnected { .. } => {
                    s.ended = Some((codes::LINK_LOST, "the device disconnected".to_owned()));
                    "disconnect"
                }
                DeviceSignal::Replaced { generation } => {
                    s.queue.reset(*generation, s.geometry.orientation);
                    s.ended = Some((
                        codes::DEVICE_NOT_PINNED,
                        "a different device instance replaced the pinned one".to_owned(),
                    ));
                    "replacement"
                }
                DeviceSignal::CaptureDenied { reason } => {
                    s.capture = CaptureState::Denied {
                        reason: reason.clone(),
                    };
                    s.queue
                        .reset(s.pin.device_generation, s.geometry.orientation);
                    "capture_denied"
                }
                DeviceSignal::CaptureRestored => {
                    s.capture = CaptureState::Streaming;
                    "capture_restored"
                }
                DeviceSignal::LinkLost { .. } => {
                    s.ended = Some((
                        codes::LINK_LOST,
                        "the SSH link dropped; control ended".to_owned(),
                    ));
                    "link_lost"
                }
            };
            s.geometry.generation += 1;
            s.refs.clear();
            self.auditor.record(
                AuditEvent::new(
                    "DEVICE_SESSION.SESSION.INVALIDATED",
                    json!({
                        "session_id": s.session_id,
                        "reason": reason,
                        "geometry_generation": s.geometry.generation,
                        "control_ended": s.ended.is_some(),
                    }),
                )
                .tag("threadId", &s.thread_id)
                .tag("deviceSession", &s.session_id),
            );
        }
        for f in frames {
            s.queue.push(f);
        }
    }

    fn with_session<T>(
        &self,
        thread_id: &str,
        session_id: &str,
        f: impl FnOnce(&Self, &mut Session) -> Result<T>,
    ) -> Result<T> {
        let mut st = lock(&self.sessions);
        let s = st
            .get_mut(session_id)
            .ok_or_else(|| CuError::not_found("unknown device session"))?;
        if s.thread_id != thread_id {
            return Err(CuError::forbidden(
                codes::NOT_CONTROLLER,
                "this device session belongs to another thread; grants are not inherited",
            ));
        }
        self.sync(s);
        f(self, s)
    }

    fn require_live(s: &Session) -> Result<()> {
        if let Some((code, msg)) = &s.ended {
            return Err(CuError::new(ErrorKind::Expired, code, msg.clone()));
        }
        Ok(())
    }

    fn require_control(s: &Session) -> Result<()> {
        Self::require_live(s)?;
        if s.paused || s.controller != Controller::Agent {
            return Err(CuError::new(
                ErrorKind::Paused,
                codes::PAUSED,
                "the human holds control; agent input is paused until an explicit resume",
            ));
        }
        Ok(())
    }

    /// Presents the newest frame and returns geometry + frame metadata.
    pub fn frame(&self, thread_id: &str, session_id: &str) -> Result<Value> {
        let now = self.auditor.now_ms();
        self.with_session(thread_id, session_id, |_, s| {
            Self::require_live(s)?;
            let latest = s.queue.take_latest(now);
            Ok(json!({"frame": latest, "geometry": s.geometry, "capture": s.capture}))
        })
    }

    /// Frame-rate, dropped-frame and latency telemetry (SSH latency separate).
    pub fn report(&self, thread_id: &str, session_id: &str) -> Result<FrameReport> {
        let now = self.auditor.now_ms();
        self.with_session(thread_id, session_id, |broker, s| {
            Ok(s.queue
                .report(now, broker.backends[s.backend].link_latency_ms()))
        })
    }

    pub fn snapshot(&self, thread_id: &str, session_id: &str) -> Result<Value> {
        self.with_session(thread_id, session_id, |broker, s| {
            Self::require_live(s)?;
            let elements = broker.backends[s.backend].snapshot(&s.pin.device_id)?;
            s.refs.clear();
            let generation = s.geometry.generation;
            let out: Vec<Value> = elements
                .into_iter()
                .enumerate()
                .map(|(i, e)| {
                    let r = format!("{REF_PREFIX}{generation}e{}", i + 1);
                    let v = json!({"ref": r, "role": e.role, "label": e.label,
                                   "x": e.x, "y": e.y, "width": e.width, "height": e.height});
                    s.refs.insert(r, e);
                    v
                })
                .collect();
            Ok(json!({"geometry": s.geometry, "elements": out}))
        })
    }

    fn resolve(s: &Session, target: &Target) -> Result<(u32, u32)> {
        let stale = || {
            CuError::expired(
                codes::STALE_GEOMETRY,
                "the geometry changed (rotation, replacement, disconnect or capture denial); take a new snapshot",
            )
        };
        match target {
            Target::Ref { r#ref } => {
                let generation: u64 = r#ref
                    .strip_prefix(REF_PREFIX)
                    .and_then(|r| r.split('e').next())
                    .and_then(|g| g.parse().ok())
                    .ok_or_else(|| {
                        CuError::invalid("refs look like `dev-ref=g<generation>e<n>`")
                    })?;
                if generation != s.geometry.generation {
                    return Err(stale());
                }
                s.refs.get(r#ref).map(UiElement::center).ok_or_else(stale)
            }
            Target::Point(p) => {
                if p.geometry_generation != s.geometry.generation {
                    return Err(stale());
                }
                s.geometry
                    .translate(p.pane_width, p.pane_height, p.x, p.y)
                    .ok_or_else(|| CuError::invalid("the point is outside the device area"))
            }
        }
    }

    fn require_capture(s: &Session) -> Result<()> {
        if let CaptureState::Denied { reason } = &s.capture {
            return Err(CuError::new(
                ErrorKind::Unavailable,
                codes::CAPTURE_DENIED,
                format!("capture was denied ({reason}); use the human pop-out"),
            ));
        }
        Ok(())
    }

    /// Admission → recheck → dispatch → outcome for one input.
    fn input(
        &self,
        thread_id: &str,
        session_id: &str,
        op: &'static str,
        detail: Value,
        f: impl FnOnce(&dyn DeviceBackend, &mut Session) -> Result<Value>,
    ) -> Result<Value> {
        self.with_session(thread_id, session_id, |broker, s| {
            Self::require_control(s)?;
            let action_id = format!("da_{}", uuid::Uuid::new_v4().simple());
            let mut payload = json!({
                "action_id": action_id,
                "session_id": s.session_id,
                "op": op,
                "pin": s.pin,
                "geometry_generation": s.geometry.generation,
            });
            if let (Value::Object(p), Value::Object(d)) = (&mut payload, detail) {
                p.extend(d);
            }
            broker.auditor.admit(
                AuditEvent::new("DEVICE_SESSION.ACTION.ADMITTED", payload)
                    .tag("threadId", thread_id)
                    .tag("deviceSession", session_id),
            )?;
            // Recheck immediately at dispatch.
            Self::require_control(s)?;
            let backend = broker.backends[s.backend].clone();
            let result = f(backend.as_ref(), s);
            let (ty, outcome) = match &result {
                Ok(_) => ("DEVICE_SESSION.ACTION.COMPLETED", json!(null)),
                Err(e) => ("DEVICE_SESSION.ACTION.FAILED", json!(e.code)),
            };
            broker.auditor.record(
                AuditEvent::new(
                    ty,
                    json!({"action_id": action_id, "session_id": session_id, "op": op, "code": outcome}),
                )
                .tag("threadId", thread_id)
                .tag("deviceSession", session_id),
            );
            result
        })
    }

    pub fn tap(&self, thread_id: &str, session_id: &str, target: &Target) -> Result<Value> {
        let detail = json!({"target": target_kind(target)});
        self.input(thread_id, session_id, "tap", detail, |b, s| {
            Self::require_capture(s)?;
            let (x, y) = Self::resolve(s, target)?;
            b.tap(&s.pin.device_id, x, y)?;
            Ok(json!({"tapped": [x, y], "geometry_generation": s.geometry.generation}))
        })
    }

    pub fn swipe(
        &self,
        thread_id: &str,
        session_id: &str,
        from: &Target,
        to: &Target,
        duration_ms: u32,
    ) -> Result<Value> {
        let duration_ms = duration_ms.clamp(16, 5_000);
        self.input(
            thread_id,
            session_id,
            "swipe",
            json!({"duration_ms": duration_ms}),
            |b, s| {
                Self::require_capture(s)?;
                let a = Self::resolve(s, from)?;
                let z = Self::resolve(s, to)?;
                b.swipe(&s.pin.device_id, a, z, duration_ms)?;
                Ok(json!({"swiped": [a, z]}))
            },
        )
    }

    pub fn type_text(&self, thread_id: &str, session_id: &str, text: &str) -> Result<Value> {
        // Typed text is never audited; only its length.
        let detail = json!({"text_len": text.chars().count()});
        self.input(thread_id, session_id, "type", detail, |b, s| {
            b.type_text(&s.pin.device_id, text)?;
            Ok(json!({"typed": text.chars().count()}))
        })
    }

    pub fn deep_link(&self, thread_id: &str, session_id: &str, url: &str) -> Result<Value> {
        validate_deep_link(url)?;
        let scheme = url.split(':').next().unwrap_or("").to_owned();
        self.input(
            thread_id,
            session_id,
            "deep_link",
            json!({"scheme": scheme}),
            |b, s| {
                b.deep_link(&s.pin.device_id, url)?;
                Ok(json!({"opened": true}))
            },
        )
    }

    pub fn screenshot(&self, thread_id: &str, session_id: &str) -> Result<Value> {
        self.with_session(thread_id, session_id, |broker, s| {
            Self::require_live(s)?;
            Self::require_capture(s)?;
            let shot = broker.backends[s.backend].screenshot(&s.pin.device_id)?;
            Ok(json!({"screenshot": shot, "geometry": s.geometry, "delivery": "media_stream"}))
        })
    }

    pub fn recording(
        &self,
        thread_id: &str,
        session_id: &str,
        on: bool,
        consent: bool,
        visible_indicator: bool,
    ) -> Result<Value> {
        if on && !(consent && visible_indicator) {
            return Err(CuError::forbidden(
                codes::RECORDING_CONSENT,
                "device recording is on request only, with a visible indicator",
            ));
        }
        self.with_session(thread_id, session_id, |broker, s| {
            Self::require_live(s)?;
            broker.backends[s.backend].set_recording(&s.pin.device_id, on)?;
            s.recording = on;
            Ok(json!({"recording": on, "indicator": if on { "visible" } else { "hidden" }, "owner": thread_id}))
        })
    }

    /// Human takeover: agent input pauses *before* control transfers.
    pub fn handoff(&self, thread_id: &str, session_id: &str) -> Result<Value> {
        self.with_session(thread_id, session_id, |broker, s| {
            Self::require_live(s)?;
            s.paused = true;
            broker.auditor.record(
                AuditEvent::new(
                    "DEVICE_SESSION.HANDOFF.PAUSED",
                    json!({"session_id": s.session_id, "pin": s.pin}),
                )
                .tag("threadId", thread_id)
                .tag("deviceSession", session_id),
            );
            s.controller = Controller::Human;
            broker.auditor.record(
                AuditEvent::new(
                    "DEVICE_SESSION.HANDOFF.COMPLETED",
                    json!({"session_id": s.session_id, "controller": "human"}),
                )
                .tag("threadId", thread_id)
                .tag("deviceSession", session_id),
            );
            Ok(json!({"controller": "human", "agent_paused_before_transfer": true}))
        })
    }

    /// Explicit human resume: geometry is revalidated (refs expire) before the agent regains
    /// control.
    pub fn resume(&self, thread_id: &str, session_id: &str) -> Result<Value> {
        self.with_session(thread_id, session_id, |broker, s| {
            Self::require_live(s)?;
            if s.controller == Controller::Agent && !s.paused {
                return Ok(json!({"controller": "agent", "changed": false}));
            }
            let opened = broker.backends[s.backend].open(&s.pin.device_id)?;
            if opened.generation != s.pin.device_generation {
                s.ended = Some((
                    codes::DEVICE_NOT_PINNED,
                    "the device generation changed while the human held control".to_owned(),
                ));
                return Err(CuError::new(
                    ErrorKind::Expired,
                    codes::DEVICE_NOT_PINNED,
                    "the pinned device was replaced; open a new session",
                ));
            }
            s.geometry = Geometry {
                generation: s.geometry.generation + 1,
                orientation: opened.orientation,
                width: opened.width,
                height: opened.height,
            };
            s.refs.clear();
            s.controller = Controller::Agent;
            s.paused = false;
            broker.auditor.record(
                AuditEvent::new(
                    "DEVICE_SESSION.CONTROL.RESUMED",
                    json!({"session_id": s.session_id, "geometry_generation": s.geometry.generation}),
                )
                .tag("threadId", thread_id)
                .tag("deviceSession", session_id),
            );
            Ok(json!({"controller": "agent", "changed": true, "geometry": s.geometry}))
        })
    }

    pub fn close(&self, thread_id: &str, session_id: &str) -> Result<Value> {
        let mut st = lock(&self.sessions);
        let s = st
            .get(session_id)
            .ok_or_else(|| CuError::not_found("unknown device session"))?;
        if s.thread_id != thread_id {
            return Err(CuError::forbidden(
                codes::NOT_CONTROLLER,
                "not this thread's session",
            ));
        }
        let Some(s) = st.remove(session_id) else {
            return Err(CuError::not_found("unknown device session"));
        };
        drop(st);
        let b = &self.backends[s.backend];
        if s.recording {
            let _ = b.set_recording(&s.pin.device_id, false);
        }
        b.close(&s.pin.device_id);
        self.auditor.record(
            AuditEvent::new(
                "DEVICE_SESSION.SESSION.CLOSED",
                json!({"session_id": session_id}),
            )
            .tag("threadId", thread_id)
            .tag("deviceSession", session_id),
        );
        Ok(json!({"closed": true}))
    }
}

fn target_kind(t: &Target) -> &'static str {
    match t {
        Target::Ref { .. } => "ref",
        Target::Point(_) => "point",
    }
}
