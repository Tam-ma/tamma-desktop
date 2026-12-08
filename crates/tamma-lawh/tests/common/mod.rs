//! Shared disposable fixtures. Credentials are synthetic and never formatted into panics.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_lawh::{Faults, Lawh, LawhConfig, LawhError, LawhEvent};

pub const T0: i64 = 1_795_824_000_000;

pub struct H {
    pub dir: tempfile::TempDir,
    pub clock: Arc<AtomicI64>,
    pub faults: Arc<Faults>,
    pub events: Arc<Mutex<Vec<LawhEvent>>>,
    pub lawh: Lawh,
}

impl H {
    pub fn new() -> H {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(AtomicI64::new(T0));
        let faults = Faults::new();
        let events = Arc::new(Mutex::new(Vec::new()));
        let lawh = open(&dir, &clock, &faults, &events);
        H {
            dir,
            clock,
            faults,
            events,
            lawh,
        }
    }

    /// Simulated process restart over the same directory.
    pub fn restart(&mut self) {
        self.lawh = open(&self.dir, &self.clock, &self.faults, &self.events);
    }

    /// Reopens over the same directory with this hosted upload minimiser.
    pub fn with_minimizer(mut self, min: tamma_lawh::Minimizer) -> H {
        self.lawh = open_with(
            &self.dir,
            &self.clock,
            &self.faults,
            &self.events,
            Some(min),
        );
        self
    }

    pub fn advance(&self, ms: i64) {
        self.clock.fetch_add(ms, Ordering::SeqCst);
    }

    pub fn call(&self, who: &str, method: &str, params: Value) -> Value {
        match self.lawh.call(method, who, params) {
            Ok(v) => v,
            Err(e) => panic!("{method} failed with {} ({})", e.code, e.message),
        }
    }

    pub fn err(&self, who: &str, method: &str, params: Value) -> LawhError {
        match self.lawh.call(method, who, params) {
            Ok(_) => panic!("{method} unexpectedly succeeded"),
            Err(e) => e,
        }
    }

    pub fn event_types(&self) -> Vec<String> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.event_type.clone())
            .collect()
    }

    /// Creates a team workspace and returns its id.
    pub fn team(&self, owner: &str, slug: &str) -> String {
        self.call(owner, "lawh.workspace_create", json!({"slug": slug}))["workspaceId"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    pub fn member(&self, admin: &str, ws: &str, account: &str, role: &str) {
        self.call(
            admin,
            "lawh.member_set",
            json!({"workspace": ws, "account": account, "role": role}),
        );
    }

    pub fn project(&self, admin: &str, ws: &str, slug: &str, extra: Value) -> String {
        let mut p = json!({"workspace": ws, "slug": slug});
        if let Value::Object(m) = extra {
            for (k, v) in m {
                p[k] = v;
            }
        }
        self.call(admin, "lawh.project_create", p)["projectId"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    pub fn publish(
        &self,
        who: &str,
        ws: &str,
        project: &str,
        slug: &str,
        html: &str,
        decisions: Value,
    ) -> Value {
        self.call(
            who,
            "lawh.publish",
            json!({
                "workspace": ws, "project": project, "page": slug, "title": slug,
                "files": [{"path": "index.html", "content": html}], "decisions": decisions,
            }),
        )
    }

    pub fn personal(&self, who: &str) -> String {
        let ws = self.call(who, "lawh.workspaces", json!({}));
        ws["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["kind"] == "personal")
            .unwrap()["workspaceId"]
            .as_str()
            .unwrap()
            .to_owned()
    }
}

fn open(
    dir: &tempfile::TempDir,
    clock: &Arc<AtomicI64>,
    faults: &Arc<Faults>,
    events: &Arc<Mutex<Vec<LawhEvent>>>,
) -> Lawh {
    open_with(dir, clock, faults, events, None)
}

fn open_with(
    dir: &tempfile::TempDir,
    clock: &Arc<AtomicI64>,
    faults: &Arc<Faults>,
    events: &Arc<Mutex<Vec<LawhEvent>>>,
    min: Option<tamma_lawh::Minimizer>,
) -> Lawh {
    let mut cfg = LawhConfig::new(dir.path().join("lawh"));
    if let Some(m) = min {
        cfg.hosted_minimizer = m;
    }
    let c = clock.clone();
    cfg.clock = Arc::new(move || c.load(Ordering::SeqCst));
    cfg.faults = faults.clone();
    let sink_events = events.clone();
    let sink = Arc::new(move |e: &LawhEvent| {
        sink_events.lock().unwrap().push(e.clone());
        Ok(())
    });
    Lawh::open(cfg, sink).unwrap()
}

pub fn page(title: &str, sections: &[(&str, &str)]) -> String {
    let mut html = format!(
        "<!doctype html><html><head><title>{title}</title></head><body><h1 id=\"top\">{title}</h1>"
    );
    for (id, text) in sections {
        html.push_str(&format!(
            "<section id=\"{id}\"><h2>{id}</h2><p>{text}</p></section>"
        ));
    }
    html.push_str("</body></html>");
    html
}

pub fn decision(key: &str, question: &str, options: &[&str]) -> Value {
    json!({"key": key, "question": question, "options": options.iter().map(|o| json!({"id": o, "label": o.to_uppercase()})).collect::<Vec<_>>()})
}

/// A synthetic, key-shaped secret (assembled so no literal prefix appears in source).
pub fn synthetic_secret() -> String {
    format!(
        "{}{}",
        concat!("sk", "-ant-"),
        "Zx9Yw8Vu7Ts6Rq5Po4Nm3Lk2Jh1"
    )
}

pub fn sha_hex(bytes: &[u8]) -> String {
    tamma_lawh::crypto::sha256_hex(bytes)
}
