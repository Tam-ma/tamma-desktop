//! Wave 14C `brain.*` IPC against a real daemon and a loopback mock Brain: Free mode makes
//! zero requests, Paid mode registers the device and drives a full run with recursive
//! sub-workflows, run status never carries directive content, and the seat value never
//! reaches IPC responses or the event store.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use serde_json::{json, Value};
use tamma_brain_client::mock::MockBrain;
use tamma_brain_client::RetryPolicy;
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::{AmbientEnv, HubConfig};
use tammad::{Client, ClientError, RunningDaemon};

const MARKER: &str = "SENTINEL-daemon-5b2e-BRIEF";

/// A daemon whose workspace folder has a confirmed test command (it fails there: the folder
/// is no repository, so standalone runs still end not done by Tamma's own check).
async fn daemon(home: &Home) -> RunningDaemon {
    let d = daemon_unconfirmed(home).await;
    let mut c = client(&d).await;
    confirm_test_command(&mut c, &home.dir.path().join("workspace")).await;
    d
}

/// The person confirmed a test command for the project at `folder`, as Tamma Desktop stores it.
async fn confirm_test_command(c: &mut Client, folder: &std::path::Path) {
    c.call(
        "config.set_local",
        json!({"repo_path": folder, "scope": "runtime", "path": "project.test_command", "value": ["git", "diff", "--check"]}),
    )
    .await
    .unwrap();
}

/// A daemon with a workspace folder and no confirmed test command.
async fn daemon_unconfirmed(home: &Home) -> RunningDaemon {
    let mut cfg = home.config();
    let ws = home.dir.path().join("workspace");
    std::fs::create_dir_all(&ws).unwrap();
    cfg.workspace_roots = vec![ws];
    cfg.brain.url_override = None;
    cfg.brain.retry = RetryPolicy {
        attempts: 2,
        base: Duration::from_millis(5),
        max: Duration::from_millis(20),
    };
    tammad::start(cfg).await.unwrap()
}

/// A daemon whose provider hub runs deterministic scripted drivers.
async fn daemon_with_providers(home: &Home, factory: &Arc<ScriptedFactory>) -> RunningDaemon {
    let mut cfg = home.config();
    cfg.brain.url_override = None;
    cfg.brain.retry = RetryPolicy {
        attempts: 2,
        base: Duration::from_millis(5),
        max: Duration::from_millis(20),
    };
    cfg.inject_tamma_mcp = false;
    cfg.providers = HubConfig {
        providers_dir: home.root.path().join("providers"),
        factory: factory.clone(),
        clock: Arc::new(tamma_providers::clock::SystemClock),
        ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
        default_mcp_servers: Vec::new(),
        secrets: None,
        env_secrets: std::sync::Arc::new(tamma_providers::env_secrets::NoKeychain),
        sign_in_keychain: std::sync::Arc::new(tamma_providers::sign_ins::NoKeychainItems),
    };
    tammad::start(cfg).await.unwrap()
}

/// One signed-in-looking account ranked for every kind of work (Tamma AI runs need rankings).
async fn rank_an_account(c: &mut Client) {
    register_an_account(c).await;
    common::rank_every_role(c, &[("ranked", "")]).await;
}

async fn register_an_account(c: &mut Client) {
    c.call(
        "provider.account.register",
        json!({"instance_id": "ranked", "driver": "claude", "account_home": "isolated", "account": "ranked", "models": ["claude-opus-5-5"]}),
    )
    .await
    .unwrap();
}

/// Every file under `dir` (recursively) that contains `needle`.
fn files_containing(dir: &std::path::Path, needle: &[u8]) -> Vec<String> {
    let mut hits = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if std::fs::read(&path)
                .is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle))
            {
                hits.push(path.display().to_string());
            }
        }
    }
    hits
}

fn code_of(e: &ClientError) -> String {
    match e {
        ClientError::Rpc(r) => r
            .data
            .as_ref()
            .and_then(|d| d["code"].as_str())
            .unwrap_or_default()
            .to_owned(),
        other => format!("{other}"),
    }
}

async fn all_events(c: &mut Client) -> String {
    let mut out = String::new();
    let mut after = json!("0");
    loop {
        let page = c
            .call("events.replay", json!({"after_seq": after, "limit": 128}))
            .await
            .unwrap();
        out.push_str(&page["events"].to_string());
        if page["has_more"] != true {
            break;
        }
        after = page["next_after_seq"].clone();
    }
    out
}

/// The longest a chain wait may go on while the daemon keeps working. Only a livelock (a
/// writer that never stops) reaches it: a stall ends the wait within [`WAIT`] of its last step.
const CEILING: Duration = Duration::from_secs(WAIT.as_secs() * 12);

/// What a chain wait does next, from [`StallClock::observe`].
#[derive(Debug, PartialEq)]
enum Verdict {
    Moving,
    /// Nothing new for `WAIT`, or the daemon did not answer the read within `WAIT`.
    Stalled,
    /// Still not done after [`CEILING`].
    Ceiling,
}

/// When a chain wait gives up, from what the daemon has done so far and the time it was seen.
/// Kept free of the daemon and of the clock so both bounds are tested directly.
struct StallClock {
    mark: Option<Vec<Value>>,
    moved: Instant,
    started: Instant,
}

impl StallClock {
    fn new(now: Instant) -> Self {
        Self {
            mark: None,
            moved: now,
            started: now,
        }
    }

    /// `mark` is what the daemon has done so far, or `None` when reading it did not answer.
    fn observe(&mut self, mark: Option<Vec<Value>>, now: Instant) -> Verdict {
        if now.duration_since(self.started) >= CEILING {
            return Verdict::Ceiling;
        }
        let Some(mark) = mark else {
            return Verdict::Stalled;
        };
        if self.mark.as_ref() != Some(&mark) {
            self.mark = Some(mark);
            self.moved = now;
        }
        if now.duration_since(self.moved) >= WAIT {
            Verdict::Stalled
        } else {
            Verdict::Moving
        }
    }
}

/// Tells a stalled daemon from a slow one, for waits on a chain of daemon steps (a proposal
/// approved, a workflow run, a child provider turn). Such a wait gives up when nothing new has
/// happened for [`WAIT`], never on a total time for the whole chain: on a loaded CI runner
/// every step is slower and the chain can take several times `WAIT`, while a broken chain
/// stops and still fails within `WAIT` of its last step. "Something new" is the event store's
/// head moving, or a counter the caller adds for steps that write no event (a mock Brain's
/// requests, a scripted child's turns).
struct Progress {
    clock: StallClock,
    head: Value,
}

impl Progress {
    fn new() -> Self {
        Self {
            clock: StallClock::new(Instant::now()),
            head: json!("0"),
        }
    }

    async fn check(&mut self, c: &mut Client, extra: &[usize]) -> Verdict {
        // From the last head seen: the page carries the store's head and no events.
        let read = c.call("events.replay", json!({"after_seq": self.head, "limit": 1}));
        let mark = bounded(read).await.map(|page| {
            self.head = page.unwrap()["head"].clone();
            let mut mark = vec![self.head.clone()];
            mark.extend(extra.iter().map(|n| json!(n)));
            mark
        });
        self.clock.observe(mark, Instant::now())
    }

    /// Panics, naming `what` the test was waiting for, once the wait should give up.
    async fn ensure_moving(&mut self, c: &mut Client, extra: &[usize], what: &str) {
        match self.check(c, extra).await {
            Verdict::Moving => {}
            Verdict::Stalled => panic!("{what}: nothing new happened for {WAIT:?}"),
            Verdict::Ceiling => {
                panic!("{what}: not done after {CEILING:?} although the daemon kept working")
            }
        }
    }
}

/// Every start body is v2 with every capability and a run context of bounded opaque ids: no
/// path separator, no folder or project name (#1087).
fn assert_v2_start(mock: &MockBrain, names: &[&str]) -> Vec<Value> {
    let bodies: Vec<Value> = mock
        .requests()
        .into_iter()
        .filter(|(p, _)| p.ends_with("/workflows/start"))
        .map(|(_, b)| b)
        .collect();
    assert!(!bodies.is_empty(), "no start was sent");
    for body in &bodies {
        assert!(body["protocol_version"] == "v2", "the start is not v2");
        assert!(
            body["capabilities"]
                == serde_json::to_value(tamma_brain_client::protocol::START_CAPABILITIES).unwrap(),
            "the start does not declare every capability"
        );
        let ctx: tamma_brain_client::protocol::RunContext =
            serde_json::from_value(body["run_context"].clone())
                .expect("the start has a run_context");
        assert!(ctx.is_bounded(), "the run context is not bounded");
        let wire = body["run_context"].to_string();
        assert!(
            !wire.contains('/') && !wire.contains('\\'),
            "the run context holds a path"
        );
        for (i, name) in names.iter().enumerate() {
            assert!(!wire.contains(name), "name #{i} is in the run context");
        }
    }
    bodies
}

/// One daemon call in a wait, bounded by [`WAIT`]: `Client::call` has no timeout of its own,
/// so a call the daemon never answers would otherwise hang the test.
async fn bounded<T>(call: impl std::future::Future<Output = T>) -> Option<T> {
    tokio::time::timeout(WAIT, call).await.ok()
}

/// [`bounded`] for a call whose answer the wait needs: a call that never answers fails it.
async fn poll(c: &mut Client, method: &str, params: Value) -> Value {
    bounded(c.call(method, params))
        .await
        .unwrap_or_else(|| panic!("`{method}` did not answer within {WAIT:?}"))
        .unwrap()
}

#[test]
fn a_chain_wait_gives_up_after_wait_without_progress() {
    let t0 = Instant::now();
    let mut clock = StallClock::new(t0);
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let wait_ms = u64::try_from(WAIT.as_millis()).unwrap();
    assert_eq!(clock.observe(Some(vec![json!(1)]), at(0)), Verdict::Moving);
    assert_eq!(
        clock.observe(Some(vec![json!(1)]), at(wait_ms - 1)),
        Verdict::Moving
    );
    // Progress just in time restarts the window.
    assert_eq!(
        clock.observe(Some(vec![json!(2)]), at(wait_ms - 1)),
        Verdict::Moving
    );
    assert_eq!(
        clock.observe(Some(vec![json!(2)]), at(2 * wait_ms - 2)),
        Verdict::Moving
    );
    assert_eq!(
        clock.observe(Some(vec![json!(2)]), at(2 * wait_ms - 1)),
        Verdict::Stalled
    );
}

#[test]
fn a_read_the_daemon_never_answers_counts_as_a_stall() {
    let t0 = Instant::now();
    let mut clock = StallClock::new(t0);
    assert_eq!(clock.observe(Some(vec![json!(1)]), t0), Verdict::Moving);
    assert_eq!(clock.observe(None, t0 + WAIT), Verdict::Stalled);
}

#[test]
fn a_writer_that_never_stops_is_bounded_by_the_ceiling() {
    let t0 = Instant::now();
    let mut clock = StallClock::new(t0);
    let step = Duration::from_millis(100);
    let mut now = t0;
    let mut seq = 0_u64;
    let verdict = loop {
        seq += 1;
        let v = clock.observe(Some(vec![json!(seq)]), now);
        if v != Verdict::Moving {
            break v;
        }
        assert!(now - t0 < CEILING, "kept going past the ceiling");
        now += step;
    };
    assert_eq!(verdict, Verdict::Ceiling);
    assert_eq!(now - t0, CEILING);
}

#[tokio::test]
async fn a_call_that_never_answers_is_bounded_by_wait() {
    // Real time, as the daemon calls use: WAIT is the whole cost of this test.
    let t0 = Instant::now();
    assert!(bounded(std::future::pending::<()>()).await.is_none());
    let took = t0.elapsed();
    assert!(took >= WAIT && took < WAIT * 2, "gave up after {took:?}");
}

/// Waits until the journal contains `needle`. Workflow events reach the store from the
/// outbox only after their transaction commits, so a terminal `workflow.status` can be
/// read a moment before the event that explains it lands: sampling the journal once races
/// that flush.
async fn wait_for_events(c: &mut Client, needle: &str) {
    let mut progress = Progress::new();
    loop {
        let events = bounded(all_events(c))
            .await
            .unwrap_or_else(|| panic!("`events.replay` did not answer within {WAIT:?}"));
        if events.contains(needle) {
            break;
        }
        progress
            .ensure_moving(c, &[], &format!("`{needle}` never reached the event store"))
            .await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn start_params(wait: bool) -> Value {
    json!({
        "workflow_id": "feature.v1",
        "issue": {"title": "Fix retry loop", "summary": "Backoff never resets", "labels": ["bug"], "language": "rust"},
        "wait": wait,
    })
}

/// The server completed a standalone run; Tamma's own check found nothing local that shows it
/// is done (no confirmed test command passed on its work), so it reports the run as not done.
fn assert_not_done_locally(run: &Value) {
    assert_eq!(run["server_status"], "completed", "{run}");
    assert_eq!(run["status"], "not_done", "{run}");
    let check = &run["completion_check"];
    assert_eq!(check["verdict"], "not_finished", "{run}");
    let end_state = check["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "end_state")
        .unwrap();
    assert_eq!(end_state["ok"], true, "{run}");
}

/// A paid seat that chose Lite registers and starts on the `/v1/lite/...` paths, and its run
/// records `TAMMA_AI.RUN.ENGINE` once, with ids and the engine only.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_paid_seat_that_chose_lite_records_the_engine_of_its_run() {
    let claims =
        tamma_brain_client::device::b64e(br#"{"seat_tier":"pro","email":"ada@example.com"}"#);
    let fixture = ["h.", claims.as_str(), ".s"].concat();
    let mock = MockBrain::start(&fixture, MARKER).await.unwrap();
    let home = Home::new();
    let d = daemon(&home).await;
    let mut c = client(&d).await;
    c.call(
        "brain.configure",
        json!({"brain_url": mock.url(), "tamma_ai_enabled": true}),
    )
    .await
    .unwrap();
    let e = c
        .call("brain.configure", json!({"engine": "fast"}))
        .await
        .unwrap_err();
    assert!(
        matches!(e, ClientError::Rpc(ref r) if r.code == -32602),
        "{e:?}"
    );
    let st = c
        .call("brain.configure", json!({"engine": "lite"}))
        .await
        .unwrap();
    assert_eq!(st["engine_choice"], "lite");
    assert_eq!(mock.request_count(), 0, "signed out: nothing is sent");
    c.call("brain.workflow_consent", json!({})).await.unwrap();
    let st = c
        .call(
            "brain.auth.set_session",
            json!({"seat_jwt": fixture, "auto_register_device": true}),
        )
        .await
        .unwrap();
    assert_eq!(st["engine"], "lite", "{st}");
    assert_eq!(st["engine_choosable"], true);
    assert_eq!(st["device_registered"], true, "{st}");
    assert_eq!(mock.count("/v1/lite/devices/register"), 1);
    // Also registered with the full Brain (GitHub updates and requirements stay there).
    assert_eq!(mock.count("/v1/devices/register"), 1);
    assert_eq!(st["full_registered"], true, "{st}");
    rank_an_account(&mut c).await;

    let run = c.call("brain.run.start", start_params(true)).await.unwrap();
    assert_not_done_locally(&run);
    assert_eq!(mock.count("/v1/lite/workflows/start"), 1);
    assert_eq!(mock.count("/v1/workflows/start"), 0);
    // `brain.run.start` runs as a workflow row: that row's context (origin issue), on Lite.
    let started = assert_v2_start(&mock, &[home.root.path().to_str().unwrap()]);
    assert!(
        started[0]["run_context"]["origin"] == "issue",
        "not origin issue"
    );
    assert!(
        started[0]["run_context"]["thread_id"]
            .as_str()
            .is_some_and(|t| t.starts_with("t-")),
        "not a thread id of its own"
    );
    wait_for_events(&mut c, "TAMMA_AI.RUN.ENGINE").await;
    let mut events = Vec::new();
    let mut after = json!("0");
    loop {
        let page = c
            .call("events.replay", json!({"after_seq": after, "limit": 128}))
            .await
            .unwrap();
        events.extend(page["events"].as_array().cloned().unwrap_or_default());
        if page["has_more"] != true {
            break;
        }
        after = page["next_after_seq"].clone();
    }
    let events: Vec<Value> = events
        .into_iter()
        .filter(|e| e.to_string().contains("TAMMA_AI.RUN.ENGINE"))
        .collect();
    assert_eq!(events.len(), 1, "{events:?}");
    let text = events[0].to_string();
    assert!(text.contains(run["run_id"].as_str().unwrap()), "{text}");
    assert!(text.contains(r#""engine":"lite""#), "{text}");
    assert!(text.contains(r#""requested":"lite""#), "{text}");
    for banned in [
        fixture.as_str(),
        "ada@example.com",
        "/v1/lite",
        home.root.path().to_str().unwrap(),
    ] {
        assert!(!text.contains(banned), "{banned} in {text}");
    }
    d.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn brain_ipc_free_then_paid_full_run() {
    let claims = tamma_brain_client::device::b64e(br#"{"seat_tier":"team"}"#);
    let fixture = ["h.", claims.as_str(), ".s"].concat();
    let mock = MockBrain::start(&fixture, MARKER).await.unwrap();
    let home = Home::new();
    let d = daemon(&home).await;
    let mut c = client(&d).await;

    // ── status: Free by default, no credential fields ────────────────────────────────────
    let st = c.call("brain.status", json!({})).await.unwrap();
    assert_eq!(st["mode"], "free_basic_local");
    assert_eq!(st["tamma_ai_enabled"], false);
    assert_eq!(st["brain_url"], "https://brain.tamma.dev");
    assert_eq!(st["signed_in"], false);
    assert_eq!(st["device_registered"], false);
    assert_eq!(st["seat_tier"], "free");
    // Free mode never reads the device key from the keychain: no identity is made yet.
    assert!(st["device_id"].is_null(), "{st}");
    assert_eq!(st["keychain_unavailable"], false);

    // ── configure validation ─────────────────────────────────────────────────────────────
    let e = c
        .call(
            "brain.configure",
            json!({"brain_url": "http://brain.example.com"}),
        )
        .await
        .unwrap_err();
    assert_eq!(code_of(&e), "BRAIN.INVALID_URL");
    let e = c
        .call(
            "brain.configure",
            json!({"tamma_ai_enabled": true, "workflow": {}}),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(e, ClientError::Rpc(ref r) if r.code == -32602),
        "{e:?}"
    );
    let st = c
        .call("brain.configure", json!({"brain_url": mock.url()}))
        .await
        .unwrap();
    assert_eq!(st["brain_url"], mock.url());
    assert_eq!(st["mode"], "free_basic_local");

    // ── sign in (OS keychain only, never echoed) ─────────────────────────────────────────
    let st = c
        .call(
            "brain.auth.set_session",
            json!({"seat_jwt": fixture, "auto_register_device": true}),
        )
        .await
        .unwrap();
    assert_eq!(st["signed_in"], true);
    assert_eq!(st["seat_tier"], "team");
    assert!(!st.to_string().contains(&fixture));
    // The sign-in is in the (test binary's in-memory) keychain; no file holds it.
    {
        use tamma_brain_client::SeatVault as _;
        let brain_dir = home.root.path().join("brain");
        let vault = tamma_brain_client::MemorySeatVault::for_dir(&brain_dir);
        let item = vault
            .get(tamma_brain_client::seat_vault::SESSION_ITEM)
            .unwrap()
            .unwrap();
        assert!(item.contains(fixture.as_str()));
        assert!(!brain_dir.join("session.dat").exists());
        assert!(!brain_dir.join("device.key").exists());
        let mut stack = vec![home.root.path().to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if let Ok(bytes) = std::fs::read(&path) {
                    assert!(
                        !bytes
                            .windows(fixture.len())
                            .any(|w| w == fixture.as_bytes()),
                        "the seat is on disk in {}",
                        path.display()
                    );
                }
            }
        }
    }

    // ── Free mode: run.start fails locally, zero requests reach the Brain ────────────────
    let e = c
        .call("brain.run.start", start_params(true))
        .await
        .unwrap_err();
    assert_eq!(code_of(&e), "ENTITLEMENT.TAMMA_AI_REQUIRED");
    let e = c
        .call("brain.device.register", json!({}))
        .await
        .unwrap_err();
    assert_eq!(code_of(&e), "ENTITLEMENT.TAMMA_AI_REQUIRED");
    assert_eq!(
        mock.request_count(),
        0,
        "auto-register must not fire in Free mode"
    );

    // ── custom workflow definitions are refused by shape ─────────────────────────────────
    for extra in ["definition", "graph", "steps", "yaml"] {
        let mut p = start_params(true);
        p[extra] = json!({"nodes": []});
        let e = c.call("brain.run.start", p).await.unwrap_err();
        assert!(
            matches!(e, ClientError::Rpc(ref r) if r.code == -32602),
            "{extra}: {e:?}"
        );
    }

    // ── Paid mode ────────────────────────────────────────────────────────────────────────
    let st = c
        .call("brain.configure", json!({"tamma_ai_enabled": true}))
        .await
        .unwrap();
    assert_eq!(st["mode"], "paid_tamma_ai");
    let e = c
        .call("brain.run.start", start_params(true))
        .await
        .unwrap_err();
    assert_eq!(code_of(&e), "BRAIN.DEVICE_NOT_REGISTERED");
    c.call("brain.workflow_consent", json!({})).await.unwrap();
    let reg = c
        .call("brain.device.register", json!({"label": "CI runner"}))
        .await
        .unwrap();
    assert_eq!(reg["device_registered"], true);
    assert_eq!(reg["device_id"], st["device_id"]);
    assert_eq!(reg["key_thumbprint"], st["key_thumbprint"]);

    // No account at all: nothing could do the run's steps, so it refuses before contacting
    // Tamma AI (a paid run never starts on nothing).
    let before = mock.request_count();
    let e = c
        .call("brain.run.start", start_params(true))
        .await
        .unwrap_err();
    let ClientError::Rpc(rpc) = &e else {
        panic!("{e:?}")
    };
    assert_eq!(
        rpc.data.as_ref().unwrap()["reason"],
        "provider_turn.no_ready_provider",
        "{rpc:?}"
    );
    assert!(
        rpc.message.contains("Settings → AI accounts"),
        "{}",
        rpc.message
    );
    assert_eq!(mock.request_count(), before, "nothing reached Tamma AI");

    // An account exists but nobody ranked it yet: the run refuses before contacting Tamma AI
    // and names what is missing.
    register_an_account(&mut c).await;
    let e = c
        .call("brain.run.start", start_params(true))
        .await
        .unwrap_err();
    assert_eq!(code_of(&e), "ROLES.NEEDS_RANKING");
    assert_eq!(mock.request_count(), before, "nothing reached Tamma AI");
    common::rank_every_role(&mut c, &[("ranked", "")]).await;

    let run = c.call("brain.run.start", start_params(true)).await.unwrap();
    assert_not_done_locally(&run);
    assert_eq!(run["children"].as_array().unwrap().len(), 2);
    assert_eq!(run["children_completed"], 2);
    assert!(mock.fan_in_verified());
    let run_id = run["run_id"].as_str().unwrap().to_owned();

    let db =
        rusqlite::Connection::open(home.root.path().join("workflows/workflows.sqlite")).unwrap();
    db.execute_batch("ALTER TABLE workflows RENAME TO disconnected_workflows")
        .unwrap();
    let error = c
        .call("brain.run.status", json!({"run_id":run_id}))
        .await
        .unwrap_err();
    assert!(
        error
            .rpc()
            .unwrap()
            .message
            .contains("workflow store error"),
        "{error}"
    );
    db.execute_batch("ALTER TABLE disconnected_workflows RENAME TO workflows")
        .unwrap();
    let status = c
        .call("brain.run.status", json!({"run_id": run_id}))
        .await
        .unwrap();
    let text = status.to_string();
    for banned in [
        MARKER,
        "compiled_brief",
        "acceptance_checks",
        "exact_calls",
        "watermark",
        "run_token",
    ] {
        assert!(!text.contains(banned), "{banned} leaked: {text}");
    }
    assert_eq!(status["workflow_id"], "feature.v1");
    assert_eq!(status["pack_version"], "core@2026.11");
    assert!(status["receipt_chain_hash"].as_str().is_some());
    for child in status["children"].as_array().unwrap() {
        assert_eq!(child["parent_run_id"], json!(run_id));
        assert_eq!(child["depth"], 1);
    }
    let list = c
        .call("brain.run.list", json!({"limit": 10}))
        .await
        .unwrap();
    assert_eq!(list["count"], 3);
    let kids = c
        .call("brain.run.list", json!({"parent_run_id": run_id}))
        .await
        .unwrap();
    assert_eq!(kids["count"], 2);
    let cancel = c
        .call("brain.run.cancel", json!({"run_id": run_id}))
        .await
        .unwrap();
    assert_eq!(cancel["cancelled"], false);
    let e = c
        .call("brain.run.status", json!({"run_id": "nope"}))
        .await
        .unwrap_err();
    assert_eq!(code_of(&e), "BRAIN.NOT_FOUND");

    // ── revoke → later calls are refused ─────────────────────────────────────────────────
    let rv = c.call("brain.device.revoke", json!({})).await.unwrap();
    assert_eq!(rv["revoked"], true);
    let st = c.call("brain.status", json!({})).await.unwrap();
    assert_eq!(st["device_registered"], false);

    // ── nothing secret or directive-derived reached the event store ──────────────────────
    let events = all_events(&mut c).await;
    assert!(!events.contains(MARKER));
    assert!(!events.contains(&fixture));

    let st = c.call("brain.auth.clear_session", json!({})).await.unwrap();
    assert_eq!(st["signed_in"], false);
    assert_eq!(st["cleared"], true);
    drop(c);
    d.shutdown().await;

    // Raw bytes of the whole Brain directory never contain the sentinel.
    for entry in std::fs::read_dir(home.root.path().join("brain")).unwrap() {
        let path = entry.unwrap().path();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(
            bytes
                .windows(MARKER.len())
                .filter(|w| *w == MARKER.as_bytes())
                .count(),
            0,
            "{}",
            path.display()
        );
    }
}

/// Wave 14D: a paid Tamma AI run whose step carries a restricted
/// `ProviderTurn { allowed_tools: ["read"], max_turns: 3 }` executes live through
/// `DaemonExecutor` → `ProviderHub` → an enforcing driver (skipping a non-enforcing account),
/// completes, and leaves no compiled brief anywhere on disk.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paid_run_executes_restricted_provider_turn_through_an_enforcing_driver() {
    let claims = tamma_brain_client::device::b64e(br#"{"seat_tier":"team"}"#);
    let fixture = ["h.", claims.as_str(), ".s"].concat();
    let mock = MockBrain::start(&fixture, MARKER).await.unwrap();
    let home = Home::new();
    let factory = ScriptedFactory::new();
    factory.account("lax").set_enforces_restrictions(false);
    let d = daemon_with_providers(&home, &factory).await;
    let mut c = client(&d).await;
    let repo = init_git_repo(&home.dir.path().join("project"));
    c.call("project.add", json!({"path": repo})).await.unwrap();
    confirm_test_command(&mut c, &repo).await;

    for id in ["lax", "strict"] {
        c.call(
            "provider.account.register",
            json!({"instance_id": id, "driver": "claude", "account_home":"isolated", "account": id, "models": ["claude-opus-5-5"]}),
        )
        .await
        .unwrap();
    }
    common::rank_every_role(
        &mut c,
        &[("lax", "claude-opus-5-5"), ("strict", "claude-opus-5-5")],
    )
    .await;
    c.call(
        "provider.routing.chain.set",
        json!({"chain": {"id": "brain-planner", "scope": {"role": "planner"},
               "entries": [{"instance_id": "lax", "model": "claude-opus-5-5"},
                           {"instance_id": "strict", "model": "claude-opus-5-5"}]}}),
    )
    .await
    .unwrap();

    c.call(
        "brain.configure",
        json!({"brain_url": mock.url(), "tamma_ai_enabled": true}),
    )
    .await
    .unwrap();
    c.call("brain.workflow_consent", json!({})).await.unwrap();
    const LOCAL_OUTPUT: &str = "Local plan output for backoff reset";
    factory.account("strict").next_interactive_turn(
        tamma_providers::drivers::scripted::InteractiveTurn {
            text_after: LOCAL_OUTPUT.to_owned(),
            ..Default::default()
        },
    );
    c.call(
        "brain.auth.set_session",
        json!({"seat_jwt": fixture, "auto_register_device": true}),
    )
    .await
    .unwrap();
    let st = c.call("brain.status", json!({})).await.unwrap();
    assert_eq!(st["mode"], "paid_tamma_ai");
    if st["device_registered"] != true {
        c.call("brain.device.register", json!({})).await.unwrap();
    }

    let run = c
        .call(
            "brain.run.start",
            json!({
                "workflow_id": "provider_turn.v1",
                "issue": {"title": "Plan the fix", "summary": "Backoff never resets", "labels": ["bug"], "language": "rust"},
                "wait": true,
            }),
        )
        .await
        .unwrap();
    // The project's confirmed test command passes on the run's work: Tamma's own check
    // finds it done.
    assert_eq!(run["status"], "completed", "{run}");
    assert_eq!(run["completion_check"]["verdict"], "all_done", "{run}");

    // The non-enforcing account was skipped; the enforcing one ran with the exact restrictions.
    assert!(factory.account("lax").requests().is_empty());
    assert_eq!(factory.account("lax").counters().turns, 0);
    let served = factory.account("strict").requests();
    assert_eq!(served.len(), 1, "exactly one live provider turn");
    assert_eq!(served[0].allowed_tools, Some(vec!["Read".to_owned()]));
    assert_eq!(served[0].max_turns, Some(3));
    assert!(
        served[0].input.contains(MARKER),
        "the compiled brief reached the driver in memory"
    );

    // The step receipt reports success with a plan document (digest only, never content).
    let receipts = mock.receipts();
    let receipt = receipts
        .iter()
        .find(|r| !r.is_null())
        .expect("a step receipt");
    assert_eq!(receipt["status"], "succeeded", "{receipt}");
    assert!(
        !receipt["documents"].as_array().unwrap().is_empty(),
        "{receipt}"
    );
    assert!(!receipt.to_string().contains(MARKER));
    assert!(!receipt.to_string().contains(LOCAL_OUTPUT));
    assert_eq!(
        receipt["documents"][0]["sha256"],
        tamma_brain_client::device::sha256_hex(LOCAL_OUTPUT.as_bytes())
    );
    // The step names a role and routes through that role's ranking here; the service is
    // never offered accounts to choose from.
    assert_eq!(mock.orc_calls(), 0);
    for body in mock.request_bodies() {
        assert!(!body.to_string().contains(MARKER));
        assert!(!body.to_string().contains(LOCAL_OUTPUT));
    }

    let events = all_events(&mut c).await;
    assert!(!events.contains(MARKER));
    drop(c);
    d.shutdown().await;

    // Zero compiled-brief bytes anywhere under TAMMA_HOME (lineage, store, brain dir…).
    let hits = files_containing(home.root.path(), MARKER.as_bytes());
    assert!(hits.is_empty(), "compiled brief persisted in {hits:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hello_advertises_brain_feature() {
    let home = Home::new();
    let d = daemon(&home).await;
    let c = client(&d).await;
    let features = c
        .ack
        .as_ref()
        .map(|a| a.capabilities.features.clone())
        .unwrap_or_default();
    assert!(features.iter().any(|f| f == "brain"), "{features:?}");
    let diagnostic = format!("{c:?}");
    assert!(diagnostic.contains("HelloAck") && diagnostic.contains("brain"));
    assert!(!diagnostic.contains(d.user_session_secret()));
    drop(c);
    d.shutdown().await;
}

/// `TAMMA_BORROWED_SEAT=1`: status says so, and sign-in, sign-out, unlinking and GitHub
/// disconnect are refused over IPC with `BRAIN.BORROWED_SEAT`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_borrowed_seat_is_reported_and_its_sign_in_actions_are_refused_over_ipc() {
    let home = Home::new();
    let mut cfg = home.config();
    cfg.brain.borrowed_seat = true;
    let d = tammad::start(cfg).await.unwrap();
    let mut c = client(&d).await;

    let st = c.call("brain.status", json!({})).await.unwrap();
    assert_eq!(st["borrowed_seat"], true);
    assert_eq!(st["seat_refreshable"], false);
    c.call("brain.configure", json!({"tamma_ai_enabled": true}))
        .await
        .unwrap();
    for (method, params) in [
        ("brain.login.start", json!({})),
        ("brain.logout", json!({})),
        ("brain.device.revoke", json!({})),
        ("brain.github.disconnect", json!({})),
    ] {
        let e = c.call(method, params).await.unwrap_err();
        assert_eq!(code_of(&e), "BRAIN.BORROWED_SEAT", "{method}");
    }
    drop(c);
    d.shutdown().await;
}

/// Wave 16B: one-click browser sign-in over IPC. `brain.login.start` → pending (user code and
/// link only) → the user approves at the mock identity portal → the background poller stores
/// the seat, adopts the portal's Brain origin and registers the device with DPoP →
/// `brain.login.status` = completed → a run succeeds, refreshing the seat silently before
/// expiry and after a `401` → `brain.logout` revokes the refresh value and removes the
/// session. No device code, seat value or refresh value ever reaches a response, the event
/// store or any file left on disk.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_sign_in_over_ipc_registers_refreshes_and_signs_out() {
    use tamma_brain_client::mock::SeatLedger;
    use tamma_brain_client::mock_auth::{MockAuthOptions, MockAuthServer};
    use tamma_brain_client::protocol::SeatTier;

    let ledger = SeatLedger::default();
    let mock = MockBrain::start_with_ledger(ledger.clone(), MARKER)
        .await
        .unwrap();
    let auth = MockAuthServer::start(
        ledger,
        MockAuthOptions {
            seat_tier: SeatTier::Team,
            seat_lifetime_ms: 30_000,
            brain_url: Some(mock.url()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let home = Home::new();
    let ws = home.dir.path().join("workspace");
    std::fs::create_dir_all(&ws).unwrap();
    let mut cfg = home.config();
    cfg.workspace_roots = vec![ws.clone()];
    cfg.brain.url_override = None;
    cfg.brain.auth_url_override = Some(auth.url());
    cfg.brain.login_poll_unit = Duration::from_millis(10);
    cfg.brain.retry = RetryPolicy {
        attempts: 2,
        base: Duration::from_millis(5),
        max: Duration::from_millis(20),
    };
    let d = tammad::start(cfg).await.unwrap();
    let mut c = client(&d).await;
    confirm_test_command(&mut c, &ws).await;
    let mut responses = Vec::new();

    let st = c.call("brain.status", json!({})).await.unwrap();
    assert_eq!(st["auth_url"], auth.url());
    assert_eq!(st["tamma_ai_entitled"], false);
    assert!(st["active_login"].is_null());
    let e = c.call("brain.login.status", json!({})).await.unwrap_err();
    assert_eq!(code_of(&e), "BRAIN.NOT_FOUND");

    // Closed shapes: nothing but a label / login id is accepted.
    for (method, params) in [
        (
            "brain.login.start",
            json!({"label": "x", "device_code": "y"}),
        ),
        (
            "brain.login.status",
            json!({"login_id": "x", "seat_jwt": "y"}),
        ),
        ("brain.login.cancel", json!({"refresh_token": "y"})),
        ("brain.logout", json!({"refresh_token": "y"})),
    ] {
        assert!(c.call(method, params).await.is_err(), "{method}");
    }
    let e = c
        .call("brain.login.start", json!({"label": "  "}))
        .await
        .unwrap_err();
    assert_eq!(code_of(&e), "BRAIN.INVALID_INPUT");

    c.call("brain.configure", json!({"tamma_ai_enabled": true}))
        .await
        .unwrap();
    let login = c
        .call("brain.login.start", json!({"label": "CI laptop"}))
        .await
        .unwrap();
    assert_eq!(login["status"], "pending");
    assert_eq!(
        login["user_code"],
        auth.latest_user_code().unwrap().as_str()
    );
    let st = c.call("brain.status", json!({})).await.unwrap();
    assert_eq!(st["active_login"]["status"], "pending");
    assert_eq!(
        mock.request_count(),
        0,
        "nothing reaches the Brain while pending"
    );
    responses.push(login.clone());
    responses.push(st);

    assert!(auth.approve_latest());
    let login_id = login["login_id"].clone();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let done = loop {
        let v = c
            .call("brain.login.status", json!({"login_id": login_id}))
            .await
            .unwrap();
        if v["status"] != "pending" {
            break v;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "sign-in never finished"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_eq!(done["status"], "completed", "{done}");
    assert_eq!(done["seat_tier"], "team");
    auth.set_seat_lifetime_ms(3_600_000);
    assert_eq!(done["device_registered"], false);
    assert_eq!(
        mock.request_count(),
        0,
        "browser sign-in must wait for consent to register"
    );
    c.call("brain.workflow_consent", json!({})).await.unwrap();
    assert_eq!(
        mock.request_count(),
        0,
        "brain.workflow_consent must be a pure local write"
    );
    c.call("brain.device.register", json!({"label":"CI laptop"}))
        .await
        .unwrap();
    assert_eq!(mock.count("/v1/devices/register"), 1);
    let st = c.call("brain.status", json!({})).await.unwrap();
    assert_eq!(st["brain_url"], mock.url(), "portal's Brain origin adopted");
    assert_eq!(st["signed_in"], true);
    assert_eq!(st["tamma_ai_entitled"], true);
    assert_eq!(st["seat_tier"], "team");
    responses.push(done);
    responses.push(st);

    // Silent refresh before expiry, then after the Brain rejects an expired seat. The 30 s
    // seat is already inside the refresh window: the background refresher may renew it first
    // (once, then the minimum gap holds it back), or a request does.
    rank_an_account(&mut c).await;

    let run = c.call("brain.run.start", start_params(true)).await.unwrap();
    assert_not_done_locally(&run);
    let refreshed = auth.count("/api/v1/token/refresh");
    assert!((1..=2).contains(&refreshed), "{refreshed}");
    let current = auth.minted_seats().last().cloned().unwrap();
    mock.ledger().revoke(&current);
    let run = c.call("brain.run.start", start_params(true)).await.unwrap();
    assert_not_done_locally(&run);
    assert_eq!(auth.count("/api/v1/token/refresh"), refreshed + 1);
    assert!(!auth.reuse_detected());
    responses.push(run);

    let out = c.call("brain.logout", json!({})).await.unwrap();
    assert_eq!(out["revoked"], true);
    assert_eq!(out["signed_in"], false);
    assert_eq!(out["device_registered"], false);
    assert_eq!(auth.revoked_count(), 1);
    responses.push(out);

    let mut secrets = auth.device_codes();
    secrets.extend(auth.minted_seats());
    secrets.extend(auth.minted_refresh());
    assert!(secrets.len() >= 7);
    let events = all_events(&mut c).await;
    for s in &secrets {
        assert!(!events.contains(s.as_str()), "secret in the event store");
        for r in &responses {
            assert!(
                !r.to_string().contains(s.as_str()),
                "secret in a response: {r}"
            );
        }
    }
    for r in &responses {
        for banned in ["device_code", "seat_jwt", "refresh_token"] {
            assert!(!r.to_string().contains(banned), "{banned} in {r}");
        }
    }
    drop(c);
    d.shutdown().await;
    // After sign-out no secret remains anywhere under TAMMA_HOME (SQLite, WAL, logs, files).
    for s in &secrets {
        assert_eq!(
            files_containing(home.root.path(), s.as_bytes()),
            Vec::<String>::new()
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_approval_starts_a_cloud_playbook_in_the_project_dock() {
    use tamma_workflows::ports::{ChatReply, ToolCall};
    let (home, d, mut c, mock, model) = chat_fixture(&ScriptedFactory::new()).await;
    model.push(ChatReply {
        models: Default::default(),
        text: String::new(), provider_instance_id: None, output_tokens: 1,
        tool_calls: vec![ToolCall {
            tool: "workflow.start".into(),
            args: json!({"definition_id":"adl.triage","brief":MARKER,"test_command":["cargo","test"]}),
        }],
    });
    let request = "Fix the retry bug";
    let chat = c
        .call("orc.chat", json!({"project_id":"shop","text":request}))
        .await
        .unwrap();
    let proposal = &chat["tool_results"][0];
    assert_eq!(proposal["flow_title"], "bugfix-fast", "{proposal}");
    assert!(proposal.get("proposal").is_none(), "{proposal}");
    let details = c
        .call(
            "orc.start_proposal",
            json!({"project_id": "shop", "proposal_id": proposal["proposal_id"]}),
        )
        .await
        .unwrap();
    assert_eq!(details["brief"], request);
    assert_eq!(mock.count("/v1/workflows/start"), 0);
    let consent = c.call("brain.workflow_consent", json!({})).await.unwrap();
    assert_eq!(consent["accepted"], true);
    let approval = json!({"project_id":"shop","proposal_id":proposal["proposal_id"]});
    let run = c.call("orc.approve_start", approval.clone()).await.unwrap();
    let query = json!({"workflow_id":run["workflow_id"]});
    let s = terminal(&mut c, query.clone()).await;
    assert_eq!(s["completion_check"]["verdict"], "not_finished");
    common::assert_ended(&s);
    assert_eq!(
        c.call("orc.approve_start", approval).await.unwrap()["workflow_id"],
        run["workflow_id"]
    );
    assert_eq!(mock.count("/v1/workflows/start"), 1);
    // A chat start sends its thread's context: salted ids, never the project or its folder.
    let started = assert_v2_start(&mock, &["shop", home.root.path().to_str().unwrap()]);
    let ctx = &started[0]["run_context"];
    assert!(ctx["origin"] == "chat", "not origin chat");
    for (field, prefix) in [
        ("thread_id", "t-"),
        ("project_id", "p-"),
        ("request_id", "r-"),
    ] {
        assert!(
            ctx[field].as_str().is_some_and(|v| v.starts_with(prefix)),
            "{field} is not a salted id"
        );
    }
    let events = all_events(&mut c).await;
    assert!(events.contains("SUBTHREAD.SPAWN.RECORDED"));
    assert!(events.contains("SUBTHREAD.STATUS.CHANGED"));
    assert!(events.contains("ORC.TOOL.COMPLETED"));
    d.shutdown().await;
}

async fn chat_fixture(
    factory: &Arc<ScriptedFactory>,
) -> (
    Home,
    RunningDaemon,
    Client,
    MockBrain,
    Arc<tamma_workflows::ports::ScriptedChat>,
) {
    use tamma_workflows::ports::ScriptedChat;
    let fixture = "h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s";
    let mock = MockBrain::start(fixture, MARKER).await.unwrap();
    let home = Home::new();
    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    let model = ScriptedChat::new();
    cfg.workflow_ports_injected = true;
    cfg.workflows.ports.chat = model.clone();
    cfg.providers.factory = factory.clone();
    let d = tammad::start(cfg).await.unwrap();
    let mut c = client(&d).await;
    let repo = init_git_repo(&home.dir.path().join("shop"));
    c.call(
        "thread.create",
        json!({"project_id": "shop", "repo_path": repo, "title": "shop", "command_id": "bind-shop"}),
    )
    .await
    .unwrap();
    confirm_test_command(&mut c, &repo).await;
    c.call("brain.configure", json!({"tamma_ai_enabled":true}))
        .await
        .unwrap();
    c.call("brain.workflow_consent", json!({})).await.unwrap();
    c.call(
        "brain.auth.set_session",
        json!({"seat_jwt":fixture,"auto_register_device":true}),
    )
    .await
    .unwrap();

    (home, d, c, mock, model)
}

async fn propose(
    c: &mut Client,
    model: &tamma_workflows::ports::ScriptedChat,
    request: &str,
    mut args: Value,
) -> Value {
    use tamma_workflows::ports::{ChatReply, ToolCall};
    // An unconfirmed check requests a start card under every supported dial.
    args["test_command"] = json!(["cargo", "test"]);
    model.push(ChatReply {
        models: Default::default(),
        text: String::new(),
        provider_instance_id: None,
        output_tokens: 1,
        tool_calls: vec![ToolCall {
            tool: "workflow.start".into(),
            args,
        }],
    });
    let result = c
        .call("orc.chat", json!({"project_id":"shop","text":request}))
        .await
        .unwrap();
    result["tool_results"][0].clone()
}

async fn approved(c: &mut Client, proposal: &Value) -> Value {
    let run = c
        .call(
            "orc.approve_start",
            json!({"project_id":"shop","proposal_id":proposal["proposal_id"]}),
        )
        .await
        .unwrap();
    json!({"workflow_id":run["workflow_id"]})
}

async fn terminal(c: &mut Client, query: Value) -> Value {
    let mut progress = Progress::new();
    loop {
        let s = poll(c, "workflow.status", query.clone()).await;
        if s["status"] != "running" {
            return s;
        }
        progress
            .ensure_moving(c, &[], "the workflow never ended")
            .await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cloud_dry_run_never_starts_remote_work() {
    use tamma_workflows::ports::{ChatReply, ToolCall};
    let (_home, d, mut c, mock, model) = chat_fixture(&ScriptedFactory::new()).await;
    // A dry run whose real start would wait on the person (an unconfirmed check) makes no
    // card: it says what the real start would need, and nothing reaches Tamma AI.
    let p = propose(
        &mut c,
        &model,
        "Plan the fix",
        json!({"definition_id":"adl.triage","dry_run":true}),
    )
    .await;
    assert_eq!(p["status"], "completed", "{p}");
    assert_eq!(p["dry_run"], true, "{p}");
    assert!(p.get("proposal_id").is_none(), "{p}");
    assert_eq!(p["result"]["started"], false, "{p}");
    assert!(
        p["result"]["needs_person"]
            .as_array()
            .unwrap()
            .contains(&json!("unconfirmed_test_command")),
        "{p}"
    );
    // One that can run on its own is planned as a Tamma AI dry run, still with no remote work.
    c.call("governance.dial.set", json!({"value":100}))
        .await
        .unwrap();
    model.push(ChatReply {
        models: Default::default(),
        text: String::new(),
        provider_instance_id: None,
        output_tokens: 1,
        tool_calls: vec![ToolCall {
            tool: "workflow.start".into(),
            args: json!({"definition_id":"adl.triage","dry_run":true}),
        }],
    });
    let out = c
        .call(
            "orc.chat",
            json!({"project_id":"shop","text":"Plan the fix"}),
        )
        .await
        .unwrap();
    let planned = &out["tool_results"][0];
    assert_eq!(planned["status"], "completed", "{out}");
    assert_eq!(planned["dry_run"], true, "{out}");
    let q = json!({"workflow_id": planned["result"]["workflow_id"]});
    assert_eq!(terminal(&mut c, q).await["status"], "dry_run_completed");
    assert_eq!(mock.count("/v1/workflows/start"), 0);
    d.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cloud_request_limits_precede_proposals_and_direct_starts() {
    let (_home, d, mut c, mock, model) = chat_fixture(&ScriptedFactory::new()).await;
    let args = json!({"definition_id":"adl.triage"});
    let p = propose(&mut c, &model, &"x".repeat(4257), args.clone()).await;
    assert_eq!(p["status"], "failed", "{p}");
    assert!(p["reason"].as_str().unwrap().contains("4,256"));
    let direct = c
        .call(
            "workflow.start",
            json!({"definition_id":"tamma-ai.issue-to-pr","brief":"x".repeat(4257),"wait":false}),
        )
        .await;
    assert!(direct.is_err());
    let p = propose(&mut c, &model, &"é".repeat(4256), args).await;
    assert_eq!(p["status"], "approval_required", "{p}");
    assert_eq!(mock.count("/v1/workflows/start"), 0);
    d.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cloud_terminal_auth_error_reaches_dock() {
    let (_home, d, mut c, mock, model) = chat_fixture(&ScriptedFactory::new()).await;
    mock.inject(
        "/v1/workflows/next-step",
        401,
        tamma_brain_client::protocol::ErrorCode::Unauthorized,
    );
    let p = propose(
        &mut c,
        &model,
        "Fix this bug",
        json!({"definition_id":"adl.triage"}),
    )
    .await;
    c.call("governance.dial.set", json!({"value":70}))
        .await
        .unwrap();
    let q = approved(&mut c, &p).await;
    let s = terminal(&mut c, q).await;
    assert_eq!(s["escalation"]["code"], "TAMMA_AI.UNAUTHORIZED", "{s}");
    wait_for_events(&mut c, "TAMMA_AI.UNAUTHORIZED").await;
    d.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cloud_implementation_requires_its_own_policy_approval() {
    let (_home, d, mut c, mock, model) = chat_fixture(&ScriptedFactory::new()).await;
    let p = propose(
        &mut c,
        &model,
        "Implement a new feature",
        json!({"definition_id":"adl.triage","playbook":"issue-to-pr"}),
    )
    .await;
    // Dial 20 < agent.implement (25) so cloud implementation asks for policy approval.
    c.call("governance.dial.set", json!({"value":20}))
        .await
        .unwrap();
    let q = approved(&mut c, &p).await;
    let mut progress = Progress::new();
    let task = loop {
        let inbox = poll(&mut c, "task.inbox", q.clone()).await;
        if let Some(t) = inbox["tasks"].as_array().unwrap().first() {
            break t.clone();
        }
        let s = poll(&mut c, "workflow.status", q.clone()).await;
        assert_eq!(
            s["status"], "running",
            "implementation ran without an approval"
        );
        progress
            .ensure_moving(
                &mut c,
                &[mock.requests().len()],
                "no approval task appeared",
            )
            .await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_eq!(task["action_key"], "agent-action:implement-task");
    assert!(mock.receipts().is_empty());
    c.call("task.respond",json!({"task_id":task["task_id"],"expected_revision":task["revision"],"response":"reject","command_id":"reject-cloud-action"})).await.unwrap();
    terminal(&mut c, q).await;
    assert_eq!(mock.receipts()[0]["status"], "blocked");
    d.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cloud_cancel_stops_active_child_provider_turn() {
    let factory = ScriptedFactory::new();
    let (_home, d, mut c, mock, model) = chat_fixture(&factory).await;
    c.call(
        "provider.account.register",
        json!({"instance_id":"parent","driver":"claude","account":"parent","models":["model"]}),
    )
    .await
    .unwrap();
    c.call("provider.routing.chain.set",json!({"chain":{"id":"planning","scope":{"role":"planner"},"entries":[{"instance_id":"parent","model":"model"}]}})).await.unwrap();
    c.call(
        "provider.account.register",
        json!({"instance_id":"child","driver":"claude","account_home":"isolated","account":"child","models":["model"]}),
    )
    .await
    .unwrap();
    c.call("provider.routing.chain.set",json!({"chain":{"id":"implementation","scope":{"role":"implementer"},"entries":[{"instance_id":"child","model":"model"}]}})).await.unwrap();
    factory.account("child").next_interactive_turn(
        tamma_providers::drivers::scripted::InteractiveTurn {
            wait_for_steer: true,
            ..Default::default()
        },
    );
    let p = propose(
        &mut c,
        &model,
        "Split this feature",
        json!({"definition_id":"adl.triage","playbook":"parallel-feature"}),
    )
    .await;
    c.call("governance.dial.set", json!({"value":100}))
        .await
        .unwrap();
    let q = approved(&mut c, &p).await;
    // The chain from approval to the child's turn is several daemon steps; on a loaded runner
    // it can outlast any fixed budget. This gives up only when the workflow has ended without
    // the child, or nothing new happens for `WAIT`: no event, no request to the mock Brain and
    // no child turn (the Brain steps and the child's start write no event of their own).
    let child = factory.account("child");
    let mut progress = Progress::new();
    let not_started = loop {
        if !child.requests().is_empty() {
            break None;
        }
        let s = poll(&mut c, "workflow.status", q.clone()).await;
        // `waiting` and `escalated` are live: a run can wait for a limit, a backoff or a
        // sub-task and go on. Only an end means the child will never start.
        if matches!(
            s["status"].as_str(),
            Some("completed" | "failed" | "cancelled")
        ) && child.requests().is_empty()
        {
            break Some(format!("the workflow ended first: {s}"));
        }
        match progress
            .check(&mut c, &[mock.requests().len(), child.requests().len()])
            .await
        {
            Verdict::Moving => {}
            Verdict::Stalled => break Some(format!("nothing new happened for {WAIT:?}")),
            Verdict::Ceiling => break Some(format!("still not started after {CEILING:?}")),
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    // The scripted child waits for steering; a non-interactive turn would already have exited.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let cancelled = bounded(c.call("workflow.cancel", q)).await;
    if let Some(why) = not_started {
        panic!("child never started: {why}");
    }
    cancelled
        .unwrap_or_else(|| panic!("`workflow.cancel` did not answer within {WAIT:?}"))
        .unwrap();
    let mut progress = Progress::new();
    loop {
        let runs = poll(&mut c, "brain.run.list", json!({})).await;
        if runs["runs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["depth"] == 0 && r["status"] == "cancelled" && r["active"] == false)
        {
            break;
        }
        progress
            .ensure_moving(
                &mut c,
                &[mock.requests().len()],
                "the run never ended cancelled",
            )
            .await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        mock.count("/v1/workflows/next-step"),
        1,
        "only the parent may have sent a receipt"
    );
    d.shutdown().await;
}

fn init_git_repo(dir: &std::path::Path) -> std::path::PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let run = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.name", "Test"]);
    run(&["config", "user.email", "test@example.com"]);
    std::fs::write(dir.join("README.md"), "hello\n").unwrap();
    run(&["add", "."]);
    run(&["commit", "-m", "init"]);
    dir.to_path_buf()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_turn_without_project_folder_refuses_before_running_provider() {
    let claims = tamma_brain_client::device::b64e(br#"{"seat_tier":"team"}"#);
    let fixture = ["h.", claims.as_str(), ".s"].concat();
    let mock = MockBrain::start(&fixture, MARKER).await.unwrap();
    let home = Home::new();
    let factory = ScriptedFactory::new();
    let d = daemon_with_providers(&home, &factory).await;
    let mut c = client(&d).await;

    c.call(
        "provider.account.register",
        json!({"instance_id": "claude-ok", "driver": "claude", "account_home": "isolated", "account": "claude-ok", "models": ["claude-opus-5-5"]}),
    )
    .await
    .unwrap();
    common::rank_every_role(&mut c, &[("claude-ok", "")]).await;
    c.call(
        "brain.configure",
        json!({"brain_url": mock.url(), "tamma_ai_enabled": true}),
    )
    .await
    .unwrap();
    c.call("brain.workflow_consent", json!({})).await.unwrap();
    c.call(
        "brain.auth.set_session",
        json!({"seat_jwt": fixture, "auto_register_device": true}),
    )
    .await
    .unwrap();

    // Case 1: 0 registered projects — standalone `brain.run.start` must fail closed before
    // dispatching any turn to the provider.
    let run = c
        .call(
            "brain.run.start",
            json!({
                "workflow_id": "provider_turn.v1",
                "issue": {"title": "Plan without folder", "summary": "Should refuse"},
                "wait": true,
            }),
        )
        .await
        .unwrap();
    assert_eq!(run["status"], "failed", "{run}");
    assert_eq!(run["last_error_code"], "BRAIN.NO_WORKSPACE", "{run}");
    assert_eq!(factory.account("claude-ok").counters().turns, 0);
    assert_eq!(
        mock.receipts().last().unwrap()["notes"],
        "provider_turn.no_workspace"
    );

    // Case 2: 2 registered projects (`sole_project_path()` is None) — still must fail closed.
    let repo_a = init_git_repo(&home.dir.path().join("repo-a"));
    let repo_b = init_git_repo(&home.dir.path().join("repo-b"));
    c.call("project.add", json!({"path": repo_a}))
        .await
        .unwrap();
    c.call("project.add", json!({"path": repo_b}))
        .await
        .unwrap();
    let run = c
        .call(
            "brain.run.start",
            json!({
                "workflow_id": "provider_turn.v1",
                "issue": {"title": "Plan with ambiguous folders", "summary": "Should refuse"},
                "wait": true,
            }),
        )
        .await
        .unwrap();
    assert_eq!(run["status"], "failed", "{run}");
    assert_eq!(run["last_error_code"], "BRAIN.NO_WORKSPACE", "{run}");
    assert_eq!(factory.account("claude-ok").counters().turns, 0);
    // Unattended with no folder to confirm a test command for: not done, nothing sent.
    let sent = mock.request_count();
    let run = c
        .call(
            "brain.run.start",
            json!({
                "workflow_id": "provider_turn.v1",
                "issue": {"title": "Plan unattended", "summary": "Should end not done"},
                "wait": true,
                "person": false,
            }),
        )
        .await
        .unwrap();
    assert_eq!(run["status"], "not_done", "{run}");
    assert_eq!(run["failed_checks"], json!(["test_command"]), "{run}");
    assert_eq!(mock.request_count(), sent);

    // Case 3: `tamma-ai.*` workflow on a project with no registered folder (`repo_path` absent).
    c.call("governance.dial.set", json!({"value": 100}))
        .await
        .unwrap();
    let started = c
        .call(
            "workflow.start",
            json!({
                "definition_id": "tamma-ai.issue-to-pr",
                "project_id": "unregistered-project",
                "brief": "Plan without repo_path",
                "wait": false,
            }),
        )
        .await
        .unwrap();
    let s = terminal(&mut c, json!({"workflow_id": started["workflow_id"]})).await;
    assert_eq!(s["escalation"]["code"], "TAMMA_AI.NO_WORKSPACE", "{s}");
    assert_eq!(factory.account("claude-ok").counters().turns, 0);
    d.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn non_enforcing_ranked_account_surfaces_restrictions_unenforced() {
    let claims = tamma_brain_client::device::b64e(br#"{"seat_tier":"team"}"#);
    let fixture = ["h.", claims.as_str(), ".s"].concat();
    let mock = MockBrain::start(&fixture, MARKER).await.unwrap();
    let home = Home::new();
    let factory = ScriptedFactory::new();
    factory
        .account("codex-only")
        .set_enforces_restrictions(false);
    let repo = init_git_repo(&home.dir.path().join("only-repo"));
    let mut cfg = home.config();
    cfg.brain.url_override = None;
    cfg.brain.retry = RetryPolicy {
        attempts: 2,
        base: Duration::from_millis(5),
        max: Duration::from_millis(20),
    };
    cfg.inject_tamma_mcp = false;
    cfg.workspace_roots = vec![repo.clone()];
    cfg.providers = HubConfig {
        providers_dir: home.root.path().join("providers"),
        factory: factory.clone(),
        clock: Arc::new(tamma_providers::clock::SystemClock),
        ambient: AmbientEnv::Fixed(vec![
            ("PATH".into(), "/usr/bin:/bin".into()),
            (
                "HOME".into(),
                home.root.path().join("home").display().to_string(),
            ),
            (
                "USERPROFILE".into(),
                home.root.path().join("home").display().to_string(),
            ),
        ]),
        default_mcp_servers: Vec::new(),
        secrets: None,
        env_secrets: std::sync::Arc::new(tamma_providers::env_secrets::NoKeychain),
        sign_in_keychain: std::sync::Arc::new(tamma_providers::sign_ins::NoKeychainItems),
    };
    let d = tammad::start(cfg).await.unwrap();
    let mut c = client(&d).await;
    confirm_test_command(&mut c, &repo).await;

    // Register only a non-enforcing Codex account, ranked for every kind of work.
    c.call(
        "provider.account.register",
        json!({"instance_id": "codex-only", "driver": "codex", "account_home": "isolated", "account": "codex-only", "models": ["gpt-5"]}),
    )
    .await
    .unwrap();
    common::rank_every_role(&mut c, &[("codex-only", "")]).await;
    c.call(
        "brain.configure",
        json!({"brain_url": mock.url(), "tamma_ai_enabled": true}),
    )
    .await
    .unwrap();
    c.call("brain.workflow_consent", json!({})).await.unwrap();
    c.call(
        "brain.auth.set_session",
        json!({"seat_jwt": fixture, "auto_register_device": true}),
    )
    .await
    .unwrap();

    let run = c
        .call(
            "brain.run.start",
            json!({
                "workflow_id": "provider_turn.v1",
                "issue": {"title": "Plan on Codex only", "summary": "Should surface restrictions error"},
                "wait": true,
            }),
        )
        .await
        .unwrap();
    assert_eq!(run["status"], "failed", "{run}");
    assert_eq!(
        run["last_error_code"], "BRAIN.RESTRICTIONS_UNENFORCED",
        "{run}"
    );
    assert_eq!(
        mock.receipts().last().unwrap()["notes"],
        "provider_turn.restrictions_unenforced"
    );
    assert_eq!(factory.account("codex-only").counters().turns, 0);
    d.shutdown().await;
}

/// The roles a Tamma AI run's steps run as on this computer are exactly the canonical roles the
/// Brain's v1 step roles route as (`planner` is `architect`, `implementer` and `repairer` are
/// `developer`).
#[test]
fn tamma_ai_routing_roles_are_the_brain_protocols_roles() {
    use tamma_brain_client::protocol::Role;
    // Exhaustive: a new protocol role does not compile here until it is placed.
    let v1 = |r: Role| match r {
        Role::Planner
        | Role::Implementer
        | Role::Tester
        | Role::Repairer
        | Role::Reviewer
        | Role::Orchestrator => true,
        Role::ProductOwner
        | Role::Developer
        | Role::Devops
        | Role::Sre
        | Role::Architect
        | Role::Pentester
        | Role::TechWriter
        | Role::UxDesigner
        | Role::Researcher
        | Role::Dba
        | Role::ScrumMaster
        | Role::Support => false,
    };
    let mut routed: Vec<&str> = Vec::new();
    for r in [
        Role::Planner,
        Role::Implementer,
        Role::Tester,
        Role::Repairer,
        Role::Reviewer,
        Role::Orchestrator,
    ] {
        assert!(v1(r));
        let canonical = r.canonical().as_str();
        if !routed.contains(&canonical) {
            routed.push(canonical);
        }
    }
    assert_eq!(
        routed.as_slice(),
        tamma_providers::roles::TAMMA_AI_ROUTING_ROLES
    );
}

/// With only the orchestrator ranked, neither a `tamma-ai.*` workflow nor `brain.run.start` reaches Tamma
/// AI: both need the roles its steps run as, and name the missing ones. Once those are ranked
/// (and nothing else), both start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tamma_ai_work_needs_the_roles_its_steps_run_as() {
    let claims = tamma_brain_client::device::b64e(br#"{"seat_tier":"team"}"#);
    let fixture = ["h.", claims.as_str(), ".s"].concat();
    let mock = MockBrain::start(&fixture, MARKER).await.unwrap();
    let home = Home::new();
    let factory = ScriptedFactory::new();
    let d = daemon_with_providers(&home, &factory).await;
    let mut c = client(&d).await;
    register_an_account(&mut c).await;
    let rank = |roles: &[&str]| {
        let roles: Vec<Value> = roles
            .iter()
            .map(|r| json!({"role": r, "entries": [{"instance_id": "ranked", "model": ""}]}))
            .collect();
        json!({"roles": roles})
    };
    c.call("provider.roles.set", rank(&["orchestrator"]))
        .await
        .unwrap();
    let repo = init_git_repo(&home.dir.path().join("shop"));
    c.call(
        "thread.create",
        json!({"project_id": "shop", "repo_path": repo, "title": "shop", "command_id": "bind-shop"}),
    )
    .await
    .unwrap();
    c.call(
        "brain.configure",
        json!({"brain_url": mock.url(), "tamma_ai_enabled": true}),
    )
    .await
    .unwrap();
    c.call("brain.workflow_consent", json!({})).await.unwrap();
    c.call(
        "brain.auth.set_session",
        json!({"seat_jwt": fixture, "auto_register_device": true}),
    )
    .await
    .unwrap();
    c.call("governance.dial.set", json!({"value": 100}))
        .await
        .unwrap();
    let before = mock.request_count();
    let start = json!({
        "definition_id": "tamma-ai.issue-to-pr",
        "project_id": "shop",
        "brief": "Fix the retry bug",
        "wait": false,
    });

    let missing = |e: &ClientError| {
        let ClientError::Rpc(rpc) = e else {
            panic!("{e:?}")
        };
        let data = rpc.data.clone().unwrap();
        assert_eq!(data["code"], "ROLES.NEEDS_RANKING", "{rpc:?}");
        let mut roles: Vec<String> = data["roles"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r.as_str().unwrap().to_owned())
            .collect();
        roles.sort();
        roles
    };
    let e = c.call("workflow.start", start.clone()).await.unwrap_err();
    assert_eq!(
        missing(&e),
        ["architect", "developer", "reviewer", "tester"]
    );
    let e = c
        .call("brain.run.start", start_params(false))
        .await
        .unwrap_err();
    assert_eq!(
        missing(&e),
        ["architect", "developer", "reviewer", "tester"]
    );
    assert_eq!(mock.request_count(), before, "nothing reached Tamma AI");
    assert_eq!(factory.account("ranked").counters().turns, 0);

    // The roles its steps run as, and nothing else (the other canonical roles stay
    // unranked): both start.
    c.call(
        "provider.roles.set",
        rank(&[
            "orchestrator",
            "developer",
            "tester",
            "architect",
            "reviewer",
        ]),
    )
    .await
    .unwrap();
    let started = c.call("workflow.start", start).await.unwrap();
    assert!(started["workflow_id"].is_string(), "{started}");
    c.call("brain.run.start", start_params(false))
        .await
        .unwrap();
    d.shutdown().await;
}

// ── The test command stage before a standalone run ──────────────────────────────────────

/// A signed-in paid seat with a workspace folder whose files suggest `npm run test`, and no
/// confirmed test command yet.
async fn paid_without_test_command(
    home: &Home,
) -> (MockBrain, RunningDaemon, Client, std::path::PathBuf) {
    let claims = tamma_brain_client::device::b64e(br#"{"seat_tier":"pro"}"#);
    let fixture = ["h.", claims.as_str(), ".s"].concat();
    let mock = MockBrain::start(&fixture, MARKER).await.unwrap();
    // Shaped like the benchmark's roombook project: start, test and lint scripts, a `src/`
    // folder and no lockfile.
    let ws = home.dir.path().join("workspace");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::write(ws.join("src").join("server.js"), "").unwrap();
    std::fs::write(
        ws.join("package.json"),
        r#"{"scripts": {"start": "node src/server.js", "test": "node --test", "lint": "node scripts/lint.mjs"}}"#,
    )
    .unwrap();
    let d = daemon_unconfirmed(home).await;
    let mut c = client(&d).await;
    c.call(
        "brain.configure",
        json!({"brain_url": mock.url(), "tamma_ai_enabled": true}),
    )
    .await
    .unwrap();
    c.call("brain.workflow_consent", json!({})).await.unwrap();
    c.call(
        "brain.auth.set_session",
        json!({"seat_jwt": fixture, "auto_register_device": true}),
    )
    .await
    .unwrap();
    rank_an_account(&mut c).await;
    (mock, d, c, tamma_core::paths::canonicalize(ws).unwrap())
}

fn with(mut params: Value, key: &str, value: Value) -> Value {
    params[key] = value;
    params
}

/// The pending test command cards.
async fn test_command_cards(c: &mut Client) -> Vec<Value> {
    let inbox = c.call("task.inbox", json!({})).await.unwrap();
    inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["kind"] == "test_command" && t["state"] == "pending")
        .cloned()
        .collect()
}

async fn respond(c: &mut Client, task: &Value, response: &str, extra: Value) -> Value {
    let mut p = json!({
        "task_id": task["task_id"],
        "expected_revision": task["revision"],
        "command_id": tamma_core::CommandId::generate().to_string(),
        "response": response,
    });
    if let (Some(o), Value::Object(e)) = (p.as_object_mut(), extra) {
        o.extend(e);
    }
    c.call("task.respond", p).await.unwrap()
}

fn starts(mock: &MockBrain) -> usize {
    mock.count("/v1/workflows/start") + mock.count("/v1/lite/workflows/start")
}

/// Events never carry the command, a file name or the folder.
async fn no_command_in_events(c: &mut Client, ws: &std::path::Path) {
    let events = all_events(c).await;
    for banned in ["node --test", "\"npm", "package.json", ws.to_str().unwrap()] {
        assert!(!events.contains(banned), "{banned} in events");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_standalone_run_asks_for_the_test_command_once_and_starts_once_the_person_confirms() {
    let home = Home::new();
    let (mock, d, mut c, ws) = paid_without_test_command(&home).await;
    let db = rusqlite::Connection::open(home.root.path().join("threads/threads.sqlite")).unwrap();
    db.execute_batch("ALTER TABLE config_runtime RENAME TO offline_settings")
        .unwrap();
    let failure = c
        .call("brain.run.start", start_params(false))
        .await
        .unwrap_err();
    assert!(
        failure
            .rpc()
            .unwrap()
            .message
            .contains("thread store error"),
        "{failure}"
    );
    assert_eq!(starts(&mock), 0);
    db.execute_batch("ALTER TABLE offline_settings RENAME TO config_runtime")
        .unwrap();

    let first = c
        .call("brain.run.start", start_params(false))
        .await
        .unwrap();
    assert_eq!(first["status"], "awaiting_test_command", "{first}");
    let task_id = first["test_command"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Asked once: a second start waits on the same card.
    let second = c
        .call("brain.run.start", start_params(false))
        .await
        .unwrap();
    assert_eq!(second["test_command"]["task_id"], task_id.as_str());
    let cards = test_command_cards(&mut c).await;
    assert_eq!(cards.len(), 1, "{cards:?}");
    let candidates = cards[0]["subject"]["candidates"].as_array().unwrap();
    let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
    assert_eq!(
        cards[0]["subject"]["candidates"],
        json!([[npm, "run", "test"], [npm, "run", "lint"]]),
        "{cards:?}"
    );
    assert_eq!(starts(&mock), 0, "nothing starts before the person answers");

    // The person confirms the found command: it is stored for the project and the waiting
    // runs start.
    // The person confirms the command shown (a confirm always sends it).
    let shown = candidates[0]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect::<Vec<_>>()
        .join(" ");
    // If the catalog cannot save the answer the workflow must leave the same card pending.
    db.execute_batch(
        "CREATE TRIGGER deny_fixture_command BEFORE INSERT ON config_runtime
        BEGIN SELECT RAISE(ABORT, 'fixture settings unavailable'); END",
    )
    .unwrap();
    let request = json!({"task_id":task_id,"expected_revision":cards[0]["revision"],
        "command_id":tamma_core::CommandId::generate().to_string(),"response":"accept","feedback":shown});
    assert!(c
        .call("task.respond", request.clone())
        .await
        .unwrap_err()
        .rpc()
        .is_some());
    assert_eq!(
        test_command_cards(&mut c).await[0]["revision"],
        cards[0]["revision"]
    );
    assert_eq!(starts(&mock), 0);
    db.execute_batch("DROP TRIGGER deny_fixture_command")
        .unwrap();
    let r = c.call("task.respond", request).await.unwrap();
    assert_eq!(r["test_command"]["answer"], "confirmed", "{r}");
    let project = c
        .call(
            "config.resolve",
            json!({"repo_path": ws, "section": "project"}),
        )
        .await
        .unwrap();
    assert_eq!(project["value"]["test_command"], candidates[0], "{project}");
    let mut progress = Progress::new();
    while starts(&mock) < 2 {
        progress
            .ensure_moving(
                &mut c,
                &[mock.requests().len()],
                "the waiting runs never started",
            )
            .await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Never asked again: the next run starts at once.
    let run = c.call("brain.run.start", start_params(true)).await.unwrap();
    assert!(run["run_id"].is_string(), "{run}");
    assert!(test_command_cards(&mut c).await.is_empty());
    wait_for_events(&mut c, "TEST_COMMAND.CARD.ANSWERED").await;
    let events = all_events(&mut c).await;
    assert_eq!(events.matches("TEST_COMMAND.CARD.ASKED").count(), 1);
    no_command_in_events(&mut c, &ws).await;
    d.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edited_test_command_is_stored_and_a_waiting_run_goes_on() {
    let home = Home::new();
    let (mock, d, mut c, ws) = paid_without_test_command(&home).await;
    let mut caller = client(&d).await;
    let waiting = tokio::spawn(async move {
        caller
            .call("brain.run.start", start_params(true))
            .await
            .unwrap()
    });
    let mut progress = Progress::new();
    let card = loop {
        let cards = bounded(test_command_cards(&mut c))
            .await
            .unwrap_or_else(|| panic!("the test-command cards did not answer within {WAIT:?}"));
        if let Some(card) = cards.into_iter().last() {
            break card;
        }
        progress
            .ensure_moving(
                &mut c,
                &[mock.requests().len()],
                "no test-command card appeared",
            )
            .await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(starts(&mock), 0);
    let r = respond(
        &mut c,
        &card,
        "request_revision",
        json!({"feedback": "git diff --check"}),
    )
    .await;
    assert_eq!(r["test_command"]["answer"], "edited", "{r}");
    let run = tokio::time::timeout(Duration::from_secs(30), waiting)
        .await
        .unwrap()
        .unwrap();
    assert!(run["run_id"].is_string(), "{run}");
    let project = c
        .call(
            "config.resolve",
            json!({"repo_path": ws, "section": "project"}),
        )
        .await
        .unwrap();
    assert_eq!(
        project["value"]["test_command"],
        json!(["git", "diff", "--check"])
    );
    no_command_in_events(&mut c, &ws).await;
    d.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_declined_test_command_ends_runs_not_done_without_asking_again() {
    let home = Home::new();
    let (mock, d, mut c, ws) = paid_without_test_command(&home).await;
    let first = c
        .call("brain.run.start", start_params(false))
        .await
        .unwrap();
    assert_eq!(first["status"], "awaiting_test_command");
    let card = test_command_cards(&mut c).await.pop().unwrap();
    let r = respond(&mut c, &card, "reject", json!({})).await;
    assert_eq!(r["test_command"]["answer"], "declined", "{r}");

    let run = c.call("brain.run.start", start_params(true)).await.unwrap();
    assert_eq!(run["status"], "not_done", "{run}");
    assert_eq!(run["failed_checks"], json!(["test_command"]));
    assert!(test_command_cards(&mut c).await.is_empty());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(starts(&mock), 0, "a declined project starts nothing");
    wait_for_events(&mut c, "TEST_COMMAND.RUN.NOT_DONE").await;
    let events = all_events(&mut c).await;
    assert_eq!(events.matches("TEST_COMMAND.CARD.ASKED").count(), 1);
    assert!(events.contains("TEST_COMMAND.CARD.ANSWERED"));
    no_command_in_events(&mut c, &ws).await;
    d.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_nobody_to_answer_a_run_without_a_test_command_ends_not_done() {
    let home = Home::new();
    let (mock, d, mut c, _ws) = paid_without_test_command(&home).await;
    // Unattended (`person: false`): no card, not done.
    let run = c
        .call(
            "brain.run.start",
            with(start_params(true), "person", json!(false)),
        )
        .await
        .unwrap();
    assert_eq!(run["status"], "not_done", "{run}");
    assert_eq!(run["failed_checks"], json!(["test_command"]));
    assert!(test_command_cards(&mut c).await.is_empty());

    // An agent's run: the card is opened for the person, the run ends not done, and the
    // agent cannot answer the card.
    let agent = d.agent_pids().register(std::process::id());
    let run = c.call("brain.run.start", start_params(true)).await.unwrap();
    assert_eq!(run["status"], "not_done", "{run}");
    let card = test_command_cards(&mut c)
        .await
        .pop()
        .expect("the person's card");
    assert_eq!(run["test_command"]["task_id"], card["task_id"]);
    let e = c
        .call(
            "task.respond",
            json!({
                "task_id": card["task_id"],
                "expected_revision": card["revision"],
                "command_id": tamma_core::CommandId::generate().to_string(),
                "response": "accept",
            }),
        )
        .await
        .unwrap_err();
    assert!(code_of(&e).contains("AGENT_FORBIDDEN"), "{e:?}");
    drop(agent);
    assert_eq!(
        test_command_cards(&mut c).await.len(),
        1,
        "still the person's"
    );
    assert_eq!(starts(&mock), 0);
    d.shutdown().await;
}

#[path = "brain/human_answer.rs"]
mod human_answer;

/// Issues #197 / #298: with the OS keychain locked, signing in fails closed with the daemon's
/// keychain code (`tamma` exit 14), writes no file, and works once the keychain opens.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_locked_keychain_fails_sign_in_closed_with_the_keychain_code() {
    use tamma_brain_client::seat_vault::{DEVICE_SEED_ITEM, SESSION_ITEM};
    let fixture = ["h.", "e30", ".locked-seat"].concat();
    let home = Home::new();
    let vault = Arc::new(tamma_brain_client::MemorySeatVault::new());
    let mut cfg = home.config();
    cfg.brain.vault = vault.clone();
    // Locked from the start (a sign-in once read is kept in memory). The daemon still starts.
    vault.set_locked(true);
    let d = tammad::start(cfg).await.unwrap();
    let mut c = client(&d).await;
    let st = c
        .call("brain.configure", json!({"tamma_ai_enabled": true}))
        .await
        .unwrap();
    assert_eq!(st["keychain_unavailable"], true);
    assert_eq!(st["signed_in"], false);
    for (method, params) in [
        ("brain.auth.set_session", json!({"seat_jwt": fixture})),
        ("brain.auth.clear_session", json!({})),
    ] {
        let e = c.call(method, params).await.unwrap_err();
        assert_eq!(code_of(&e), tammad::CODE_KEYCHAIN_UNAVAILABLE, "{method}");
        assert!(!format!("{e:?}").contains("locked-seat"));
    }
    let brain_dir = home.root.path().join("brain");
    for name in ["session.dat", "device.key", "device.json"] {
        assert!(!brain_dir.join(name).exists(), "{name} must not be written");
    }
    assert!(!vault.contains(SESSION_ITEM) && !vault.contains(DEVICE_SEED_ITEM));

    vault.set_locked(false);
    let st = c
        .call("brain.auth.set_session", json!({"seat_jwt": fixture}))
        .await
        .unwrap();
    assert_eq!(st["signed_in"], true);
    assert!(vault.contains(SESSION_ITEM));
    assert!(!brain_dir.join("session.dat").exists());
    d.shutdown().await;
}

/// D15-1 (CT-2): Settings → Roles lists exactly the roles the active tier's implemented flows
/// run AI turns as, and says which tier that is: local with Tamma AI off, Lite on a free seat
/// (or signed out), Full on a paid seat.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_roles_are_the_roles_of_the_active_tiers_flows() {
    use tamma_providers::roles::Tier;
    let claims = tamma_brain_client::device::b64e(br#"{"seat_tier":"pro"}"#);
    let fixture = ["h.", claims.as_str(), ".s"].concat();
    let mock = MockBrain::start(&fixture, MARKER).await.unwrap();
    let home = Home::new();
    let d = daemon(&home).await;
    let mut c = client(&d).await;
    let listed = |v: &Value| -> Vec<String> {
        v["roles"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let want = |tier: Tier| -> Vec<String> {
        tammad::flow_roles::settings_roles(tier)
            .iter()
            .map(|r| r.as_str().to_owned())
            .collect()
    };

    let v = c.call("provider.roles.get", json!({})).await.unwrap();
    assert_eq!(v["tier"], "local", "{v}");
    assert_eq!(listed(&v), want(Tier::Local));
    assert!(!listed(&v).iter().any(|r| r == "triager" || r == "chat"));

    c.call(
        "brain.configure",
        json!({"brain_url": mock.url(), "tamma_ai_enabled": true}),
    )
    .await
    .unwrap();
    let v = c.call("provider.roles.get", json!({})).await.unwrap();
    assert_eq!(v["tier"], "lite", "{v}");
    assert_eq!(listed(&v), want(Tier::Lite));

    c.call("brain.workflow_consent", json!({})).await.unwrap();
    c.call(
        "brain.auth.set_session",
        json!({"seat_jwt": fixture, "auto_register_device": true}),
    )
    .await
    .unwrap();
    let v = c.call("provider.roles.get", json!({})).await.unwrap();
    assert_eq!(v["tier"], "full", "{v}");
    assert_eq!(listed(&v), want(Tier::Full));
    d.shutdown().await;
}
