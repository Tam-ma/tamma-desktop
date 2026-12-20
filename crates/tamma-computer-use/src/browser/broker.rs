//! The `preview_*` session broker.
//!
//! Every request binds `(thread_id, session_id)`; a session belongs to the thread that opened
//! it, so a parent's session confers no access on a child. Before each operation the broker
//! re-reads the tab's document: navigation or document replacement bumps the ref generation and
//! atomically expires every `aria-ref`. External sessions additionally re-check their grant's
//! tab and origin and revoke it on any change. Mutating operations commit an admission event
//! before the backend is touched.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::backend::*;
use super::external::{self, AttachGrant, AttachRequest, ExternalBrowser, PopOut};
use super::profile::{ProfileHandle, ProfileKind, ProfileRegistry};
use crate::audit::{lock, AuditEvent, Auditor};
use crate::error::{codes, CuError, ErrorKind, Result};
use crate::redact::{is_sensitive_field, redact_headers, scrub_text, strip_url_credentials, MASK};

const REF_PREFIX: &str = "aria-ref=g";
const MAX_LOG_LIMIT: usize = 500;

#[derive(Debug)]
struct Session {
    session_id: String,
    thread_id: String,
    backend: BackendKind,
    tab: String,
    profile: Option<ProfileHandle>,
    grant_id: Option<String>,
    document_id: String,
    origin: String,
    url: String,
    ref_generation: u64,
    refs: HashMap<String, (String, bool)>,
    viewport: Option<Viewport>,
    appearance: Appearance,
    recording: bool,
}

/// A Reading Room viewer: nonpersistent, opaque origin, no profile, no cookies, no bridges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReaderSession {
    pub reader_id: String,
    pub artifact_id: String,
    pub origin: &'static str,
    pub persistent: bool,
    pub profile: Option<String>,
    pub cookies_blocked: bool,
    pub ambient_credentials_blocked: bool,
    pub network_escapes_blocked: bool,
    pub privileged_ipc: bool,
    pub native_bridges: bool,
    pub denied_attempts: u64,
}

#[derive(Debug, Default)]
struct BrokerState {
    sessions: HashMap<String, Session>,
    grants: HashMap<String, AttachGrant>,
    readers: HashMap<String, ReaderSession>,
}

/// Public view of a session.
#[derive(Debug, Clone, Serialize)]
pub struct SessionView {
    pub session_id: String,
    pub thread_id: String,
    pub backend: BackendKind,
    pub profile_id: Option<String>,
    pub profile_kind: Option<ProfileKind>,
    pub grant_id: Option<String>,
    pub url: String,
    pub origin: String,
    pub ref_generation: u64,
    pub recording: bool,
    pub capabilities: BackendCapabilities,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct OpenSession {
    #[serde(default)]
    pub backend: Option<BackendKind>,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub grant_id: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    /// Set only by Tamma (never read from a request): a header the headless tab adds to one
    /// origin's requests before it opens `url`.
    #[serde(skip)]
    pub origin_secret: Option<OriginSecret>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ConsoleFilter {
    #[serde(default)]
    pub level: Option<String>,
    #[serde(default)]
    pub contains: Option<String>,
    #[serde(default)]
    pub offset: Option<usize>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct NetworkFilter {
    #[serde(default)]
    pub url_contains: Option<String>,
    #[serde(default)]
    pub min_status: Option<u16>,
    #[serde(default)]
    pub resource_type: Option<String>,
    #[serde(default)]
    pub offset: Option<usize>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Counts for telemetry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct BrowserCounts {
    pub sessions: usize,
    pub active_grants: usize,
    pub open_profiles: usize,
    pub readers: usize,
    pub recordings: usize,
}

/// The broker.
pub struct BrowserBroker {
    profiles: Arc<ProfileRegistry>,
    backends: BTreeMap<BackendKind, Arc<dyn BrowserBackend>>,
    /// Kinds a real backend was given for; every other kind holds an unattached stand-in.
    registered: BTreeSet<BackendKind>,
    auditor: Auditor,
    state: Mutex<BrokerState>,
}

impl std::fmt::Debug for BrowserBroker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserBroker")
            .field("backends", &self.backends.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

fn new_id(prefix: &str) -> String {
    format!("{prefix}_{}", uuid::Uuid::new_v4().simple())
}

fn view(s: &Session, caps: BackendCapabilities) -> SessionView {
    SessionView {
        session_id: s.session_id.clone(),
        thread_id: s.thread_id.clone(),
        backend: s.backend,
        profile_id: s.profile.as_ref().map(|p| p.profile_id.clone()),
        profile_kind: s.profile.as_ref().map(|p| p.kind),
        grant_id: s.grant_id.clone(),
        url: strip_url_credentials(&s.url),
        origin: s.origin.clone(),
        ref_generation: s.ref_generation,
        recording: s.recording,
        capabilities: caps,
    }
}

impl BrowserBroker {
    pub fn new(
        profiles: Arc<ProfileRegistry>,
        backends: Vec<Arc<dyn BrowserBackend>>,
        auditor: Auditor,
    ) -> Self {
        let mut map: BTreeMap<BackendKind, Arc<dyn BrowserBackend>> = BTreeMap::new();
        for kind in BackendKind::ALL {
            map.insert(kind, Arc::new(UnattachedBackend::new(kind)));
        }
        let mut registered = BTreeSet::new();
        for b in backends {
            registered.insert(b.kind());
            map.insert(b.kind(), b);
        }
        BrowserBroker {
            profiles,
            backends: map,
            registered,
            auditor,
            state: Mutex::new(BrokerState::default()),
        }
    }

    pub fn profiles(&self) -> &Arc<ProfileRegistry> {
        &self.profiles
    }

    fn backend(&self, kind: BackendKind) -> Arc<dyn BrowserBackend> {
        // Every kind is populated in `new`.
        self.backends
            .get(&kind)
            .cloned()
            .unwrap_or_else(|| Arc::new(UnattachedBackend::new(kind)))
    }

    /// Capability discovery for every backend.
    pub fn capabilities(&self) -> Vec<BackendCapabilities> {
        self.backends.values().map(|b| b.capabilities()).collect()
    }

    /// Whether a real backend was given for `kind`, available or not. A kind nobody gave a
    /// backend for answers with an unattached stand-in instead.
    pub fn has_backend(&self, kind: BackendKind) -> bool {
        self.registered.contains(&kind)
    }

    /// Capabilities of one specific backend kind.
    pub fn backend_capabilities(&self, kind: BackendKind) -> BackendCapabilities {
        self.backend(kind).capabilities()
    }

    pub fn counts(&self) -> BrowserCounts {
        let st = lock(&self.state);
        let now = self.auditor.now_ms();
        BrowserCounts {
            sessions: st.sessions.len(),
            active_grants: st
                .grants
                .values()
                .filter(|g| !g.revoked && g.expires_at_ms > now)
                .count(),
            open_profiles: self.profiles.open_count(),
            readers: st.readers.len(),
            recordings: st.sessions.values().filter(|s| s.recording).count(),
        }
    }

    // ---------------------------------------------------------------- profiles

    pub fn open_profile_event(&self, h: &ProfileHandle) {
        self.auditor.record(
            AuditEvent::new(
                "BROWSER.PROFILE.OPENED",
                json!({"profile_id": h.profile_id, "kind": h.kind}),
            )
            .tag("browserProfile", &h.profile_id),
        );
    }

    pub fn delete_profile(&self, id: &str) -> Result<bool> {
        let deleted = self.profiles.delete(id)?;
        if deleted {
            self.auditor.record(
                AuditEvent::new("BROWSER.PROFILE.DELETED", json!({"profile_id": id}))
                    .tag("browserProfile", id),
            );
        }
        Ok(deleted)
    }

    // ---------------------------------------------------------------- sessions

    pub fn open_session(&self, thread_id: &str, req: OpenSession) -> Result<SessionView> {
        if thread_id.is_empty() {
            return Err(CuError::invalid("thread_id is required"));
        }
        let kind = req.backend.unwrap_or(BackendKind::WryChild);
        let backend = self.backend(kind);
        let caps = backend.capabilities();
        if !caps.available {
            return Err(CuError::unavailable(
                caps.reason
                    .clone()
                    .unwrap_or_else(|| format!("{} is unavailable", kind.as_str())),
            )
            .with_data(json!({"backend": kind})));
        }
        let mut st = lock(&self.state);
        let (tab, profile, grant_id) = if kind.is_external() {
            let gid = req.grant_id.clone().ok_or_else(|| {
                CuError::forbidden(
                    codes::GRANT_REQUIRED,
                    "external sessions need a single-tab grant from the person",
                )
            })?;
            let now = self.auditor.now_ms();
            let grant = st
                .grants
                .get(&gid)
                .filter(|g| !g.revoked && g.expires_at_ms > now && g.backend == kind)
                .filter(|g| g.thread_id == thread_id)
                .cloned()
                .ok_or_else(|| {
                    CuError::forbidden(
                        codes::GRANT_REQUIRED,
                        "the grant is missing, expired or revoked",
                    )
                })?;
            let tab = backend.open_tab(TabTarget::External {
                tab_id: &grant.tab_id,
            })?;
            (tab, None, Some(gid))
        } else {
            if req.grant_id.is_some() {
                return Err(CuError::invalid("in-app sessions do not take a grant"));
            }
            let pid = if kind.is_headless() {
                // Headless sessions always run in a fresh ephemeral profile; never touch persistent user state.
                super::profile::EPHEMERAL.to_owned()
            } else {
                req.profile.clone().unwrap_or_else(|| "default".to_owned())
            };
            let handle = self.profiles.open_profile(&pid)?;
            self.open_profile_event(&handle);
            let opened = backend
                .open_tab(TabTarget::Profile(&handle))
                .and_then(|tab| match &req.origin_secret {
                    Some(secret) => match backend.add_origin_header(&tab, secret) {
                        Ok(()) => Ok(tab),
                        Err(e) => {
                            backend.close_tab(&tab);
                            Err(e)
                        }
                    },
                    None => Ok(tab),
                });
            match opened {
                Ok(tab) => (tab, Some(handle), None),
                Err(e) => {
                    let _ = self.profiles.close(&handle);
                    return Err(e);
                }
            }
        };
        let doc = match backend.document(&tab) {
            Ok(doc) => doc,
            Err(e) => {
                if !kind.is_external() {
                    backend.close_tab(&tab);
                }
                if let Some(p) = &profile {
                    let _ = self.profiles.close(p);
                }
                return Err(e);
            }
        };
        let session = Session {
            session_id: new_id("bs"),
            thread_id: thread_id.to_owned(),
            backend: kind,
            tab,
            profile,
            grant_id,
            document_id: doc.document_id,
            origin: doc.origin,
            url: doc.url,
            ref_generation: 1,
            refs: HashMap::new(),
            viewport: None,
            appearance: Appearance::System,
            recording: false,
        };
        let sid = session.session_id.clone();
        self.auditor.record(
            AuditEvent::new(
                "BROWSER.SESSION.OPENED",
                json!({
                    "session_id": sid,
                    "backend": kind,
                    "profile_id": session.profile.as_ref().map(|p| &p.profile_id),
                    "grant_id": session.grant_id,
                }),
            )
            .tag("threadId", thread_id)
            .tag("browserSession", &sid),
        );
        st.sessions.insert(sid.clone(), session);
        drop(st);
        if let Some(url) = req.url {
            if let Err(e) = self.navigate(thread_id, &sid, &url) {
                let _ = self.close_session(thread_id, &sid);
                return Err(e);
            }
        }
        self.opened_session(&sid, caps)
    }

    fn opened_session(&self, sid: &str, caps: BackendCapabilities) -> Result<SessionView> {
        let st = lock(&self.state);
        let s = st
            .sessions
            .get(sid)
            .ok_or_else(|| CuError::not_found("session closed"))?;
        Ok(view(s, caps))
    }

    pub fn session(&self, thread_id: &str, session_id: &str) -> Result<SessionView> {
        let st = lock(&self.state);
        let s = owned(&st.sessions, thread_id, session_id)?;
        Ok(view(s, self.backend(s.backend).capabilities()))
    }

    pub fn close_session(&self, thread_id: &str, session_id: &str) -> Result<Value> {
        let mut st = lock(&self.state);
        owned(&st.sessions, thread_id, session_id)?;
        let Some(s) = st.sessions.remove(session_id) else {
            return Err(CuError::not_found("unknown browser session"));
        };
        drop(st);
        let backend = self.backend(s.backend);
        if s.recording {
            let _ = backend.set_recording(&s.tab, false);
        }
        if s.backend.is_external() {
            // Detach only; the person's tab stays open.
        } else {
            backend.close_tab(&s.tab);
        }
        let mut cleaned = false;
        if let Some(p) = &s.profile {
            cleaned = self.profiles.close(p)? && p.kind == ProfileKind::Ephemeral;
            self.auditor.record(
                AuditEvent::new(
                    "BROWSER.PROFILE.CLOSED",
                    json!({"profile_id": p.profile_id, "kind": p.kind, "ephemeral_cleaned": cleaned}),
                )
                .tag("browserProfile", &p.profile_id),
            );
        }
        self.auditor.record(
            AuditEvent::new("BROWSER.SESSION.CLOSED", json!({"session_id": session_id}))
                .tag("threadId", thread_id)
                .tag("browserSession", session_id),
        );
        Ok(json!({"closed": true, "ephemeral_cleaned": cleaned}))
    }

    /// Validates session ownership, capabilities, document freshness, and external grant scope.
    fn prepare_session(
        &self,
        thread_id: &str,
        session: &mut Session,
        grants: &mut HashMap<String, AttachGrant>,
        op: PreviewOp,
    ) -> Result<Arc<dyn BrowserBackend>> {
        let backend = self.backend(session.backend);
        let caps = backend.capabilities();
        if !caps.supports(op) {
            return Err(CuError::unsupported(format!(
                "{} does not support `{}`",
                session.backend.as_str(),
                op.as_str()
            ))
            .with_data(
                json!({"backend": session.backend, "op": op, "supported": caps.supported}),
            ));
        }
        // Atomic ref expiry on navigation / document replacement.
        let doc = backend.document(&session.tab)?;
        if doc.document_id != session.document_id {
            session.ref_generation += 1;
            session.refs.clear();
            session.document_id = doc.document_id.clone();
        }
        session.url = doc.url.clone();
        session.origin = doc.origin.clone();
        if let Some(gid) = session.grant_id.clone() {
            let now = self.auditor.now_ms();
            let scope_ok = grants.get(&gid).is_some_and(|g| {
                !g.revoked
                    && g.expires_at_ms > now
                    && g.origin == doc.origin
                    && g.tab_id == session.tab
            });
            if !scope_ok {
                if let Some(g) = grants.get_mut(&gid) {
                    if !g.revoked {
                        g.revoked = true;
                        self.auditor.record(
                            AuditEvent::new(
                                "BROWSER.GRANT.REVOKED",
                                json!({"grant_id": gid, "reason": "scope_changed", "origin": doc.origin}),
                            )
                            .tag("threadId", thread_id),
                        );
                    }
                }
                return Err(CuError::new(
                    ErrorKind::Expired,
                    codes::GRANT_SCOPE_CHANGED,
                    "the tab or origin changed; a fresh grant from the person is required",
                ));
            }
        }
        Ok(backend)
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_audited<T>(
        &self,
        thread_id: &str,
        session_id: &str,
        session: &mut Session,
        op: PreviewOp,
        reference: Option<&str>,
        detail: Value,
        f: impl FnOnce(&mut Session) -> Result<T>,
    ) -> Result<T> {
        let audited = !matches!(
            op,
            PreviewOp::Snapshot | PreviewOp::Console | PreviewOp::Network
        );
        let action_id = new_id("ba");
        if audited {
            let mut payload = json!({
                "action_id": action_id,
                "session_id": session_id,
                "backend": session.backend,
                "op": op,
                "url": strip_url_credentials(&session.url),
                "ref_generation": session.ref_generation,
            });
            if let (Value::Object(p), Value::Object(d)) = (&mut payload, detail) {
                p.extend(d);
            }
            if let Some(r) = reference {
                payload["ref"] = json!(r);
            }
            self.auditor.admit(
                AuditEvent::new("BROWSER.ACTION.ADMITTED", payload)
                    .tag("threadId", thread_id)
                    .tag("browserSession", session_id),
            )?;
        }
        let result = f(session);
        if audited {
            let (ty, outcome) = match &result {
                Ok(_) => ("BROWSER.ACTION.COMPLETED", json!({"ok": true})),
                Err(e) => ("BROWSER.ACTION.FAILED", json!({"code": e.code})),
            };
            let mut payload = json!({"action_id": action_id, "session_id": session_id, "op": op});
            if let (Value::Object(p), Value::Object(o)) = (&mut payload, outcome) {
                p.extend(o);
            }
            self.auditor.record(
                AuditEvent::new(ty, payload)
                    .tag("threadId", thread_id)
                    .tag("browserSession", session_id),
            );
        }
        result
    }

    /// The common admission path for an operation without an element ref.
    fn run<T>(
        &self,
        thread_id: &str,
        session_id: &str,
        op: PreviewOp,
        detail: Value,
        f: impl FnOnce(&dyn BrowserBackend, &mut Session) -> Result<T>,
    ) -> Result<T> {
        let mut st = lock(&self.state);
        let BrokerState {
            sessions, grants, ..
        } = &mut *st;
        let session = owned_mut(sessions, thread_id, session_id)?;
        let backend = self.prepare_session(thread_id, session, grants, op)?;
        self.execute_audited(thread_id, session_id, session, op, None, detail, |s| {
            f(backend.as_ref(), s)
        })
    }

    /// The common admission path for an operation targeting an element ref.
    #[allow(clippy::too_many_arguments)]
    fn run_with_ref<T>(
        &self,
        thread_id: &str,
        session_id: &str,
        op: PreviewOp,
        reference: &str,
        detail: Value,
        f: impl FnOnce(&dyn BrowserBackend, &mut Session, &str, bool) -> Result<T>,
    ) -> Result<T> {
        let mut st = lock(&self.state);
        let BrokerState {
            sessions, grants, ..
        } = &mut *st;
        let session = owned_mut(sessions, thread_id, session_id)?;
        let backend = self.prepare_session(thread_id, session, grants, op)?;
        let (node, sensitive) = resolve_ref(session, reference)?;
        self.execute_audited(
            thread_id,
            session_id,
            session,
            op,
            Some(reference),
            detail,
            |s| f(backend.as_ref(), s, &node, sensitive),
        )
    }

    pub fn navigate(&self, thread_id: &str, session_id: &str, url: &str) -> Result<Value> {
        let lower = url.to_ascii_lowercase();
        if !(lower.starts_with("https://")
            || lower.starts_with("http://")
            || lower == "about:blank")
        {
            return Err(CuError::invalid(
                "preview navigation accepts http(s) URLs only",
            ));
        }
        // An external grant covers one origin: leaving it needs a fresh grant, checked
        // before the tab is touched.
        let grant = {
            let st = lock(&self.state);
            owned(&st.sessions, thread_id, session_id)?.grant_id.clone()
        };
        if let Some(gid) = grant {
            let granted = lock(&self.state).grants.get(&gid).map(|g| g.origin.clone());
            if granted.as_deref() != Some(origin_of(url).as_str()) {
                let _ = self.revoke_grant(&gid, "origin_change_requested");
                return Err(CuError::new(
                    ErrorKind::Expired,
                    codes::GRANT_SCOPE_CHANGED,
                    "navigation would leave the granted origin; a fresh grant is required",
                ));
            }
        }
        let doc = self.run(
            thread_id,
            session_id,
            PreviewOp::Navigate,
            json!({"target": strip_url_credentials(url)}),
            |b, s| {
                let doc = b.navigate(&s.tab, url)?;
                s.ref_generation += 1;
                s.refs.clear();
                s.document_id = doc.document_id.clone();
                s.url = doc.url.clone();
                s.origin = doc.origin.clone();
                Ok(doc)
            },
        )?;
        // An external grant is scoped to one origin.
        self.check_grant_scope(thread_id, session_id, &doc.origin)?;
        let mut out = json!({
            "url": strip_url_credentials(&doc.url),
            "origin": doc.origin,
            "ref_generation": self.session(thread_id, session_id)?.ref_generation,
        });
        if let Some(loader_id) = doc.loader_id {
            out["loader_id"] = json!(loader_id);
        }
        Ok(out)
    }

    fn check_grant_scope(&self, thread_id: &str, session_id: &str, origin: &str) -> Result<()> {
        let mut st = lock(&self.state);
        let BrokerState {
            sessions, grants, ..
        } = &mut *st;
        let s = owned_mut(sessions, thread_id, session_id)?;
        let Some(gid) = &s.grant_id else {
            return Ok(());
        };
        if let Some(g) = grants.get_mut(gid) {
            if g.origin != origin && !g.revoked {
                g.revoked = true;
                self.auditor.record(
                    AuditEvent::new(
                        "BROWSER.GRANT.REVOKED",
                        json!({"grant_id": gid, "reason": "origin_changed"}),
                    )
                    .tag("threadId", thread_id),
                );
                return Err(CuError::new(
                    ErrorKind::Expired,
                    codes::GRANT_SCOPE_CHANGED,
                    "navigation left the granted origin; a fresh grant is required",
                ));
            }
        }
        Ok(())
    }

    pub fn snapshot(&self, thread_id: &str, session_id: &str) -> Result<Value> {
        self.run(
            thread_id,
            session_id,
            PreviewOp::Snapshot,
            json!({}),
            |b, s| {
                let nodes = b.snapshot(&s.tab)?;
                s.refs.clear();
                let generation = s.ref_generation;
                let out: Vec<Value> = nodes
                    .iter()
                    .enumerate()
                    .map(|(i, n)| {
                        let r = format!("{REF_PREFIX}{generation}e{}", i + 1);
                        let sensitive = is_sensitive_field(
                            n.input_type.as_deref(),
                            &n.field_name,
                            n.autocomplete.as_deref(),
                        );
                        s.refs.insert(r.clone(), (n.node_id.clone(), sensitive));
                        json!({
                            "ref": r,
                            "role": n.role,
                            "name": n.name,
                            "value": n.value.as_ref().map(|v| if sensitive { MASK.to_owned() } else { v.clone() }),
                            "sensitive": sensitive,
                        })
                    })
                    .collect();
                Ok(json!({
                    "ref_generation": generation,
                    "url": strip_url_credentials(&s.url),
                    "origin": s.origin,
                    "nodes": out,
                }))
            },
        )
    }

    pub fn click(&self, thread_id: &str, session_id: &str, reference: &str) -> Result<Value> {
        self.run_with_ref(
            thread_id,
            session_id,
            PreviewOp::Click,
            reference,
            json!({}),
            |b, s, node, _| {
                b.click(&s.tab, node)?;
                Ok(json!({"clicked": true}))
            },
        )
    }

    pub fn type_text(
        &self,
        thread_id: &str,
        session_id: &str,
        reference: &str,
        text: &str,
    ) -> Result<Value> {
        let sensitive = self.ref_is_sensitive(thread_id, session_id, reference);
        self.run_with_ref(
            thread_id,
            session_id,
            PreviewOp::Type,
            reference,
            // Typed text is never audited: only its length and whether it was masked.
            json!({"text_len": text.chars().count(), "masked": sensitive}),
            |b, s, node, sensitive| {
                if sensitive && s.backend.is_external() {
                    return Err(CuError::forbidden(
                        codes::SECURE_FIELD,
                        "credential fields in the person's own browser stay with the person",
                    ));
                }
                b.type_text(&s.tab, node, text)?;
                Ok(json!({"typed": true, "masked": sensitive}))
            },
        )
    }

    fn ref_is_sensitive(&self, thread_id: &str, session_id: &str, reference: &str) -> bool {
        let st = lock(&self.state);
        owned(&st.sessions, thread_id, session_id)
            .ok()
            .and_then(|s| s.refs.get(reference).map(|(_, sens)| *sens))
            .unwrap_or(false)
    }

    /// Resolves a snapshot reference (e.g. `r1e3`) to its underlying backend DOM node id (e.g. `n3`).
    pub fn resolve_ref_node_id(
        &self,
        thread_id: &str,
        session_id: &str,
        reference: &str,
    ) -> Option<String> {
        let st = lock(&self.state);
        owned(&st.sessions, thread_id, session_id)
            .ok()
            .and_then(|s| s.refs.get(reference).map(|(node_id, _)| node_id.clone()))
    }

    pub fn select(
        &self,
        thread_id: &str,
        session_id: &str,
        reference: &str,
        value: &str,
    ) -> Result<Value> {
        self.run_with_ref(
            thread_id,
            session_id,
            PreviewOp::Select,
            reference,
            json!({"value_len": value.chars().count()}),
            |b, s, node, _| {
                b.select(&s.tab, node, value)?;
                Ok(json!({"selected": true}))
            },
        )
    }

    pub fn screenshot(&self, thread_id: &str, session_id: &str) -> Result<Value> {
        self.run(
            thread_id,
            session_id,
            PreviewOp::Screenshot,
            json!({}),
            |b, s| {
                let shot = b.screenshot(&s.tab)?;
                Ok(json!({"screenshot": shot, "delivery": "media_stream"}))
            },
        )
    }

    /// Opens a strictly headless browser session (never a visible window or hidden visible tab).
    pub fn open_headless_session(
        &self,
        thread_id: &str,
        url: Option<String>,
    ) -> Result<SessionView> {
        self.open_headless_session_with_secret(thread_id, url, None)
    }

    /// [`Self::open_headless_session`], with `secret`'s header on every request the tab sends to
    /// its origin, starting before `url` opens.
    pub fn open_headless_session_with_secret(
        &self,
        thread_id: &str,
        url: Option<String>,
        origin_secret: Option<OriginSecret>,
    ) -> Result<SessionView> {
        let caps = self.backend(BackendKind::HeadlessChromium).capabilities();
        if !caps.headless {
            return Err(CuError::forbidden(
                codes::CONSENT_REQUIRED,
                "visual verification requires a headless browser backend",
            ));
        }
        self.open_session(
            thread_id,
            OpenSession {
                backend: Some(BackendKind::HeadlessChromium),
                profile: Some(super::profile::EPHEMERAL.to_owned()),
                grant_id: None,
                url,
                origin_secret,
            },
        )
    }

    /// Captures PNG screenshot bytes through the audited `PreviewOp::Screenshot` path.
    pub fn capture_screenshot(
        &self,
        thread_id: &str,
        session_id: &str,
    ) -> Result<ScreenshotCapture> {
        self.run(
            thread_id,
            session_id,
            PreviewOp::Screenshot,
            json!({"artifact": true}),
            |b, s| b.capture_screenshot_png(&s.tab),
        )
    }

    /// Runs the built-in read-only visual audit (layout, broken links/images, WCAG AA contrast)
    /// inside a headless browser session.
    pub fn visual_audit(
        &self,
        thread_id: &str,
        session_id: &str,
    ) -> Result<super::visual_audit::PageVisualAudit> {
        let val = self.evaluate_headless_json(
            thread_id,
            session_id,
            super::visual_audit::VISUAL_AUDIT_SCRIPT,
        )?;
        super::visual_audit::parse_page_audit(val)
    }

    /// Runs the visual audit (layout, broken images, static link syntax/anchors, WCAG AA
    /// contrast) WITHOUT firing HTTP GET link probes. Used on follow-up interactive flow turns
    /// after the initial page load already probed same-origin links, avoiding repeated
    /// authenticated GETs to endpoints like `/logout` or `/reset`.
    pub fn visual_audit_without_link_probes(
        &self,
        thread_id: &str,
        session_id: &str,
    ) -> Result<super::visual_audit::PageVisualAudit> {
        let script = super::visual_audit::visual_audit_script(false);
        let val = self.evaluate_headless_json(thread_id, session_id, &script)?;
        super::visual_audit::parse_page_audit(val)
    }

    /// Returns the current top-level document's CDP `loader_id` (if available) after draining
    /// pending backend events, without evaluating JavaScript in the page.
    pub fn current_loader_id(&self, thread_id: &str, session_id: &str) -> Result<Option<String>> {
        self.run(
            thread_id,
            session_id,
            PreviewOp::Snapshot,
            json!({}),
            |b, s| Ok(b.document(&s.tab)?.loader_id),
        )
    }

    /// Reads all `<link rel="...icon...">` `href` values declared in the current document (plus
    /// any declarations observed when an icon response arrived or before `<link>` removal / `<base>`
    /// mutation), tied to the current document's loader identity.
    pub fn declared_icon_urls(
        &self,
        thread_id: &str,
        session_id: &str,
    ) -> Result<DeclaredIconsSnapshot> {
        self.run(
            thread_id,
            session_id,
            PreviewOp::Snapshot,
            json!({}),
            |b, s| {
                if !s.backend.is_headless() {
                    return Err(CuError::forbidden(
                        codes::CONSENT_REQUIRED,
                        "headless page evaluation is only permitted on headless browser sessions",
                    ));
                }
                let mut snap = b.declared_icon_urls(&s.tab)?;
                snap.urls = snap
                    .urls
                    .into_iter()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .map(|s| strip_url_credentials(s.split('#').next().unwrap_or(&s)))
                    .collect();
                Ok(snap)
            },
        )
    }

    /// Evaluates a read-only inspection expression inside a headless browser session.
    pub fn evaluate_headless_json(
        &self,
        thread_id: &str,
        session_id: &str,
        script: &str,
    ) -> Result<Value> {
        self.run(
            thread_id,
            session_id,
            PreviewOp::Snapshot,
            json!({}),
            |b, s| {
                if !s.backend.is_headless() {
                    return Err(CuError::forbidden(
                        codes::CONSENT_REQUIRED,
                        "headless page evaluation is only permitted on headless browser sessions",
                    ));
                }
                b.evaluate_json(&s.tab, script)
            },
        )
    }

    pub fn console(
        &self,
        thread_id: &str,
        session_id: &str,
        filter: ConsoleFilter,
    ) -> Result<Value> {
        self.run(
            thread_id,
            session_id,
            PreviewOp::Console,
            json!({}),
            |b, s| {
                let limit = filter.limit.unwrap_or(100).min(MAX_LOG_LIMIT);
                let entries: Vec<Value> = b
                    .console(&s.tab)?
                    .into_iter()
                    .filter(|e| {
                        filter
                            .level
                            .as_ref()
                            .is_none_or(|l| e.level.eq_ignore_ascii_case(l))
                    })
                    .filter(|e| {
                        filter
                            .contains
                            .as_ref()
                            .is_none_or(|c| e.text.contains(c.as_str()))
                    })
                    .skip(filter.offset.unwrap_or(0))
                    .take(limit)
                    .map(|e| {
                        let mut row = json!({
                            "level": e.level,
                            "text": scrub_text(&e.text),
                        });
                        if let Some(url) = e.url.as_deref().map(str::trim).filter(|u| !u.is_empty())
                        {
                            row["url"] = json!(strip_url_credentials(url));
                        }
                        if let Some(req_id) = e
                            .request_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|id| !id.is_empty())
                        {
                            row["request_id"] = json!(req_id);
                        }
                        row
                    })
                    .collect();
                Ok(json!({"entries": entries}))
            },
        )
    }

    pub fn network(
        &self,
        thread_id: &str,
        session_id: &str,
        filter: NetworkFilter,
    ) -> Result<Value> {
        self.run(
            thread_id,
            session_id,
            PreviewOp::Network,
            json!({}),
            |b, s| {
                let limit = filter.limit.unwrap_or(100).min(MAX_LOG_LIMIT);
                let entries: Vec<Value> = b
                    .network(&s.tab)?
                    .into_iter()
                    .filter(|e| {
                        filter
                            .url_contains
                            .as_ref()
                            .is_none_or(|c| e.url.contains(c.as_str()))
                    })
                    .filter(|e| filter.min_status.is_none_or(|m| e.status >= m))
                    .filter(|e| {
                        filter
                            .resource_type
                            .as_ref()
                            .is_none_or(|t| e.resource_type.eq_ignore_ascii_case(t))
                    })
                    .skip(filter.offset.unwrap_or(0))
                    .take(limit)
                    .map(|e| {
                        let mut row = json!({
                            "method": e.method,
                            "url": strip_url_credentials(&e.url),
                            "status": e.status,
                            "resource_type": e.resource_type,
                            "request_headers": redact_headers(&e.request_headers),
                        });
                        if let Some(status_text) = e.status_text.as_deref() {
                            row["status_text"] = json!(scrub_text(status_text));
                        }
                        if let Some(req_id) = e
                            .request_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|id| !id.is_empty())
                        {
                            row["request_id"] = json!(req_id);
                        }
                        if let Some(init) = e
                            .initiator_type
                            .as_deref()
                            .map(str::trim)
                            .filter(|t| !t.is_empty())
                        {
                            row["initiator_type"] = json!(init);
                        }
                        if let Some(loader_id) = e
                            .loader_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|id| !id.is_empty())
                        {
                            row["loader_id"] = json!(loader_id);
                        }
                        row
                    })
                    .collect();
                Ok(json!({"entries": entries}))
            },
        )
    }

    pub fn viewport(
        &self,
        thread_id: &str,
        session_id: &str,
        preset: Option<&str>,
        custom: Option<Viewport>,
    ) -> Result<Value> {
        let v = match (preset, custom) {
            (Some(p), None) => Viewport::preset(p)
                .ok_or_else(|| CuError::invalid("presets: mobile, tablet, laptop, desktop"))?,
            (None, Some(v)) => {
                if !(200..=7680).contains(&v.width)
                    || !(200..=4320).contains(&v.height)
                    || !(1..=4).contains(&v.scale_factor)
                {
                    return Err(CuError::invalid("viewport out of range"));
                }
                v
            }
            _ => {
                return Err(CuError::invalid(
                    "pass exactly one of `preset` or `viewport`",
                ))
            }
        };
        self.run(
            thread_id,
            session_id,
            PreviewOp::Viewport,
            json!({"viewport": v}),
            |b, s| {
                b.set_viewport(&s.tab, &v)?;
                s.viewport = Some(v);
                Ok(json!({"viewport": v}))
            },
        )
    }

    pub fn appearance(&self, thread_id: &str, session_id: &str, a: Appearance) -> Result<Value> {
        self.run(
            thread_id,
            session_id,
            PreviewOp::Appearance,
            json!({"appearance": a}),
            |b, s| {
                b.set_appearance(&s.tab, a)?;
                s.appearance = a;
                Ok(json!({"appearance": a}))
            },
        )
    }

    /// Opt-in, visible recording. `visible_indicator` must be acknowledged by the Desktop.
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
                "recording is opt-in and must show a visible indicator",
            ));
        }
        let out = self.run(
            thread_id,
            session_id,
            PreviewOp::Recording,
            json!({"on": on}),
            |b, s| {
                b.set_recording(&s.tab, on)?;
                s.recording = on;
                Ok(json!({"recording": on, "indicator": if on { "visible" } else { "hidden" }, "retention": "scoped_expiring"}))
            },
        )?;
        self.auditor.record(
            AuditEvent::new(
                if on {
                    "BROWSER.RECORDING.STARTED"
                } else {
                    "BROWSER.RECORDING.STOPPED"
                },
                json!({"session_id": session_id}),
            )
            .tag("threadId", thread_id)
            .tag("browserSession", session_id),
        );
        Ok(out)
    }

    // ---------------------------------------------------------------- external

    pub fn pop_out(&self, url: &str, browser: ExternalBrowser) -> Result<PopOut> {
        external::pop_out(url, browser)
    }

    pub fn grant(&self, thread_id: &str, req: AttachRequest) -> Result<AttachGrant> {
        if thread_id.is_empty() {
            return Err(CuError::invalid("thread_id is required"));
        }
        external::validate_attach(&req)?;
        let caps = self.backend(req.backend).capabilities();
        if !caps.available {
            return Err(CuError::unavailable(caps.reason.unwrap_or_else(|| {
                format!("{} is unavailable", req.backend.as_str())
            })));
        }
        let ttl = req.ttl_ms.unwrap_or(external::DEFAULT_GRANT_TTL_MS);
        let grant = AttachGrant {
            grant_id: new_id("bg"),
            backend: req.backend,
            tab_id: req.tab_id,
            origin: req.origin,
            thread_id: thread_id.to_owned(),
            expires_at_ms: self.auditor.now_ms().saturating_add(ttl),
            revoked: false,
        };
        self.auditor.admit(
            AuditEvent::new(
                "BROWSER.GRANT.ISSUED",
                json!({
                    "grant_id": grant.grant_id,
                    "backend": grant.backend,
                    "origin": grant.origin,
                    "supported": caps.supported,
                    "unsupported": caps.unsupported(),
                }),
            )
            .tag("threadId", thread_id),
        )?;
        lock(&self.state)
            .grants
            .insert(grant.grant_id.clone(), grant.clone());
        Ok(grant)
    }

    pub fn revoke_grant(&self, grant_id: &str, reason: &str) -> Result<bool> {
        let mut st = lock(&self.state);
        let g = st
            .grants
            .get_mut(grant_id)
            .ok_or_else(|| CuError::not_found("unknown grant"))?;
        if g.revoked {
            return Ok(false);
        }
        g.revoked = true;
        let thread = g.thread_id.clone();
        drop(st);
        self.auditor.record(
            AuditEvent::new(
                "BROWSER.GRANT.REVOKED",
                json!({"grant_id": grant_id, "reason": reason}),
            )
            .tag("threadId", &thread),
        );
        Ok(true)
    }

    /// Expires grants past their deadline. Returns how many were revoked.
    pub fn sweep(&self) -> usize {
        let now = self.auditor.now_ms();
        let expired: Vec<(String, String)> = {
            let mut st = lock(&self.state);
            st.grants
                .values_mut()
                .filter(|g| !g.revoked && g.expires_at_ms <= now)
                .map(|g| {
                    g.revoked = true;
                    (g.grant_id.clone(), g.thread_id.clone())
                })
                .collect()
        };
        for (gid, thread) in &expired {
            self.auditor.record(
                AuditEvent::new(
                    "BROWSER.GRANT.REVOKED",
                    json!({"grant_id": gid, "reason": "expired"}),
                )
                .tag("threadId", thread),
            );
        }
        expired.len()
    }

    /// Number of grants past their deadline but not yet swept.
    pub fn expired_pending(&self) -> usize {
        let now = self.auditor.now_ms();
        lock(&self.state)
            .grants
            .values()
            .filter(|g| !g.revoked && g.expires_at_ms <= now)
            .count()
    }

    /// Cookies visible to a session (isolation evidence).
    pub fn cookie_count(&self, thread_id: &str, session_id: &str) -> Result<usize> {
        let st = lock(&self.state);
        let s = owned(&st.sessions, thread_id, session_id)?;
        self.backend(s.backend).cookie_count(&s.tab)
    }

    // ---------------------------------------------------------------- reading room

    pub fn open_reader(&self, artifact_id: &str) -> Result<ReaderSession> {
        if artifact_id.is_empty() || artifact_id.len() > 128 {
            return Err(CuError::invalid("artifact_id must be 1-128 characters"));
        }
        let reader = ReaderSession {
            reader_id: new_id("rr"),
            artifact_id: artifact_id.to_owned(),
            origin: "null",
            persistent: false,
            profile: None,
            cookies_blocked: true,
            ambient_credentials_blocked: true,
            network_escapes_blocked: true,
            privileged_ipc: false,
            native_bridges: false,
            denied_attempts: 0,
        };
        lock(&self.state)
            .readers
            .insert(reader.reader_id.clone(), reader.clone());
        Ok(reader)
    }

    /// The Reading Room has zero cookies by construction.
    pub fn reader_cookies(&self, reader_id: &str) -> Result<usize> {
        let st = lock(&self.state);
        st.readers
            .get(reader_id)
            .map(|_| 0)
            .ok_or_else(|| CuError::not_found("unknown reader"))
    }

    /// Any attempt by reader content to reach cookies, profiles, IPC, bridges or the network
    /// outside its sandbox is refused and counted.
    pub fn reader_attempt(&self, reader_id: &str, op: &str) -> Result<Value> {
        let mut st = lock(&self.state);
        let reader = st
            .readers
            .get_mut(reader_id)
            .ok_or_else(|| CuError::not_found("unknown reader"))?;
        reader.denied_attempts += 1;
        Err(CuError::forbidden(
            codes::READING_ROOM_ISOLATED,
            format!("the Reading Room blocks `{}`", sanitize_op(op)),
        )
        .with_data(json!({"denied_attempts": reader.denied_attempts})))
    }

    pub fn close_reader(&self, reader_id: &str) -> bool {
        lock(&self.state).readers.remove(reader_id).is_some()
    }
}

fn sanitize_op(op: &str) -> String {
    op.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '.')
        .take(32)
        .collect()
}

fn owned<'a>(
    sessions: &'a HashMap<String, Session>,
    thread_id: &str,
    session_id: &str,
) -> Result<&'a Session> {
    let s = sessions
        .get(session_id)
        .ok_or_else(|| CuError::not_found("unknown browser session"))?;
    if s.thread_id != thread_id {
        return Err(CuError::forbidden(
            codes::NOT_CONTROLLER,
            "this session belongs to another thread; grants are not inherited",
        ));
    }
    Ok(s)
}

fn owned_mut<'a>(
    sessions: &'a mut HashMap<String, Session>,
    thread_id: &str,
    session_id: &str,
) -> Result<&'a mut Session> {
    let s = sessions
        .get_mut(session_id)
        .ok_or_else(|| CuError::not_found("unknown browser session"))?;
    if s.thread_id != thread_id {
        return Err(CuError::forbidden(
            codes::NOT_CONTROLLER,
            "this session belongs to another thread; grants are not inherited",
        ));
    }
    Ok(s)
}

fn resolve_ref(session: &Session, reference: &str) -> Result<(String, bool)> {
    let stale = || {
        CuError::expired(
            codes::STALE_REF,
            "the ref expired (navigation or document replacement); take a new snapshot",
        )
    };
    let rest = reference
        .strip_prefix(REF_PREFIX)
        .ok_or_else(|| CuError::invalid("refs look like `aria-ref=g<generation>e<n>`"))?;
    let generation: u64 = rest
        .split('e')
        .next()
        .and_then(|g| g.parse().ok())
        .ok_or_else(|| CuError::invalid("malformed aria-ref"))?;
    if generation != session.ref_generation {
        return Err(stale());
    }
    session.refs.get(reference).cloned().ok_or_else(stale)
}

#[cfg(test)]
mod availability_tests;
