//! `tammad store-smoke` against a store folder made here: what CI runs on every pull request,
//! without the network. The release workflow runs the same mode against the live store.
//!
//! Every prompt entry below is in the hashed form the live index uses
//! (`prompts/<role>/<action>/<sha256>.md`, STORE.md). The texts are made up: prompts live only
//! in Tam-ma/flows, never in this repository.
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ed25519_dalek::{Signer as _, SigningKey};
use serde_json::json;
use sha2::{Digest as _, Sha256};
use tamma_workflows::flow_store::TrustedKey;
use tamma_workflows::ports::{Agent, AgentOutput, AgentRequest, PortError, ScriptedAgent};
use tamma_workflows::role_prompts::{stage_prompt, STAGE_PROMPTS};
use tammad::flow_store::FlowStoreConfig;
use tammad::store_smoke::{self, SmokeConfig};

const FLOW: &str = "sample.smoke";

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// A signed store in a folder named for its channel, and the key that signed it.
struct Store {
    dir: tempfile::TempDir,
    key: SigningKey,
}

impl Store {
    /// `prompts` as `(key, text, path)`; `None` for the path STORE.md names.
    fn publish(prompts: &[(&str, &str, Option<&str>)]) -> Store {
        let seed = Sha256::digest(uuid::Uuid::new_v4().as_bytes());
        let store = Store {
            dir: tempfile::tempdir().unwrap(),
            key: SigningKey::from_bytes(&seed.into()),
        };
        let mut files = BTreeMap::new();
        let flow = serde_json::to_vec(&json!({
            "id": FLOW, "version": "1.0.0", "requires": {"engine": ">=1"},
            "title": "Sample", "description": "A made-up flow for a test.",
            "triggers": {"person-request": {}},
            "stages": [{
                "kind": "action", "stage_id": "find", "action": "repos.find",
                "params": {"roots": ["."], "max_depth": 1, "skip": [], "skip_case": "platform",
                           "descend_into_repos": false, "max_entries": 10, "deadline_ms": 100}
            }],
        }))
        .unwrap();
        let flow_path = format!("flows/{FLOW}/1.0.0.json");
        let flows = json!({FLOW: {"source": "shared", "active": "1.0.0", "versions": {
            "1.0.0": {"path": flow_path, "sha256": sha(&flow), "size": flow.len(),
                      "requires": {"engine": ">=1"}}}}});
        files.insert(flow_path, flow);
        let mut listed = json!({});
        for (key, text, path) in prompts {
            let sha256 = sha(text.as_bytes());
            let path = path.map_or_else(|| format!("prompts/{key}/{sha256}.md"), str::to_owned);
            listed[*key] =
                json!({"path": path, "sha256": sha256, "size": text.len(), "version": 1});
            files.insert(path, text.as_bytes().to_vec());
        }
        let payload = serde_json::to_vec(&json!({
            "schema": "tamma.flow-index.v1", "target": "desktop", "channel": "production",
            "seq": 1, "commit": "0", "flows": flows, "prompts": listed,
        }))
        .unwrap();
        let covered = [b"tamma-flow-index.v1\n".as_slice(), &payload].concat();
        let sig = URL_SAFE_NO_PAD.encode(store.key.sign(&covered).to_bytes());
        let index = serde_json::to_vec(&json!({
            "schema": "tamma.signed-flow-index.v1",
            "payload": URL_SAFE_NO_PAD.encode(payload),
            "signatures": [{"key_id": "test-a", "sig": sig}],
        }))
        .unwrap();
        files.insert("index.json".into(), index);
        for (path, bytes) in files {
            // A path this reader refuses is still a file the store serves.
            let file = store.root().join(path.trim_start_matches('/'));
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, bytes).unwrap();
        }
        store
    }

    fn root(&self) -> std::path::PathBuf {
        self.dir.path().join("production")
    }

    fn config(&self, home: &Path) -> SmokeConfig {
        let mut cfg = SmokeConfig::new(
            home.to_path_buf(),
            FlowStoreConfig {
                address: self.root().to_string_lossy().into_owned(),
                keys: vec![TrustedKey {
                    key_id: "test-a".into(),
                    public_key: self.key.verifying_key().to_bytes(),
                }],
                request_timeout: Duration::from_secs(10),
            },
        );
        cfg.store_wait = Duration::from_secs(60);
        cfg.turn_wait = Duration::from_secs(60);
        cfg
    }
}

/// The plan stage's own prompt and its role's `_system` prompt, as store keys.
fn plan_keys() -> (String, String) {
    let stage = stage_prompt("plan", false).unwrap();
    (
        format!("{}/{}", stage.role, stage.action),
        format!("{}/_system", stage.role),
    )
}

/// Every other stage's own prompt and its role's `_system` prompt (the gate wants each stage's),
/// as `(key, text)`: all but `plan_keys`.
fn other_stages() -> Vec<(String, String)> {
    let (own, system) = plan_keys();
    let mut keys: Vec<(String, String)> = STAGE_PROMPTS
        .iter()
        .flat_map(|s| {
            [
                (format!("{}/_system", s.role), format!("Be a {}.\n", s.role)),
                (
                    format!("{}/{}", s.role, s.action),
                    format!("Do {}.\n", s.action),
                ),
            ]
        })
        .filter(|(k, _)| *k != own && *k != system)
        .collect();
    keys.sort();
    keys.dedup();
    keys
}

/// `plan` (the plan stage's two prompts, each with its path) and every other stage's, in the
/// form [`Store::publish`] takes.
fn with_other_stages<'a>(
    plan: &[(&'a str, &'a str, Option<&'a str>)],
    others: &'a [(String, String)],
) -> Vec<(&'a str, &'a str, Option<&'a str>)> {
    let mut all = plan.to_vec();
    all.extend(others.iter().map(|(k, t)| (k.as_str(), t.as_str(), None)));
    all
}

/// A home with a short path: the daemon's socket lives in it.
fn home() -> tempfile::TempDir {
    tempfile::Builder::new().prefix("ts").tempdir().unwrap()
}

async fn smoke(
    cfg: SmokeConfig,
) -> (
    Result<store_smoke::Passed, Vec<store_smoke::Failure>>,
    Vec<String>,
) {
    let lines = Mutex::new(Vec::new());
    let result = store_smoke::run(cfg, &|l| lines.lock().unwrap().push(l.to_owned())).await;
    (result, lines.into_inner().unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_gate_passes_when_every_prompt_is_taken_and_the_plan_turn_gets_the_stores_text() {
    let (own, system) = plan_keys();
    let others = other_stages();
    let store = Store::publish(&with_other_stages(
        &[
            (
                &system,
                "---\nversion: 1\n---\nYou design systems for {{role}}.\n",
                None,
            ),
            (
                &own,
                "---\nversion: 1\n---\nPlan the design. {{conventions}}\n",
                None,
            ),
        ],
        &others,
    ));
    let listed = others.len() + 2;
    let home = home();
    let (result, lines) = smoke(store.config(home.path())).await;
    let passed = result.unwrap_or_else(|f| panic!("{f:?}\n{}", lines.join("\n")));
    assert_eq!(passed.store.seq, Some(1));
    assert_eq!(
        (passed.store.prompts_listed, passed.store.prompts_taken),
        (listed, listed)
    );
    assert_eq!(passed.store.prompts_refused, 0);
    assert_eq!(passed.store.flows, [format!("{FLOW}@1.0.0")]);
    assert_eq!(passed.turn.stage, "plan");
    assert_eq!(passed.turn.prompt_key, own);
    let own_text = "---\nversion: 1\n---\nPlan the design. {{conventions}}\n";
    assert_eq!(passed.turn.prompt_sha256, sha(own_text.as_bytes()));
    // What is printed is counts, keys, codes and digests: no prompt text, no path.
    let printed = lines.join("\n");
    assert!(
        printed.contains(&format!(
            "prompts listed {listed}, taken {listed}, refused 0"
        )),
        "{printed}"
    );
    for secret_ish in [
        "Plan the design",
        "You design systems",
        &home.path().to_string_lossy(),
    ] {
        assert!(!printed.contains(secret_ish), "{printed}");
    }
}

/// v0.1.70: the index came, and the reader refused every prompt in it. The gate names each
/// refusal and shows what it did to the run: planning cannot start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_gate_fails_when_the_reader_refuses_the_stores_prompts() {
    let (own, system) = plan_keys();
    let others = other_stages();
    let (system_path, own_path) = (
        format!("prompts/{system}/latest.md"),
        format!("prompts/{own}/latest.md"),
    );
    let store = Store::publish(&with_other_stages(
        &[
            (&system, "You design systems.\n", Some(&system_path)),
            (&own, "Plan the design.\n", Some(&own_path)),
        ],
        &others,
    ));
    let home = home();
    let (result, lines) = smoke(store.config(home.path())).await;
    let failures = result.expect_err("a store whose prompts are refused must fail the gate");
    let codes: Vec<&str> = failures.iter().map(|f| f.code).collect();
    assert_eq!(
        codes,
        ["prompts.refused", "prompts.refused", "run.stopped"],
        "{}",
        lines.join("\n")
    );
    assert!(
        failures[0].detail.ends_with("path_not_for_key_and_sha256"),
        "{failures:?}"
    );
    assert!(
        failures[2].detail.contains("PROMPT.NOT_FOUND"),
        "{failures:?}"
    );
}

/// An index no built-in key signed is refused by every check: the gate says so at once instead
/// of waiting out the store wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_gate_fails_at_once_on_an_index_this_app_refuses() {
    let (own, system) = plan_keys();
    let others = other_stages();
    let store = Store::publish(&with_other_stages(
        &[
            (&system, "You design systems.\n", None),
            (&own, "Plan the design.\n", None),
        ],
        &others,
    ));
    let home = home();
    let mut cfg = store.config(home.path());
    // Another key than the one that signed it.
    let stranger = Store::publish(&[]);
    cfg.store.keys[0].public_key = stranger.key.verifying_key().to_bytes();
    cfg.store_wait = Duration::from_secs(600);
    let started = std::time::Instant::now();
    let (result, lines) = smoke(cfg).await;
    let failures = result.expect_err("an index no trusted key signed must fail the gate");
    let codes: Vec<&str> = failures.iter().map(|f| f.code).collect();
    assert_eq!(codes, ["store.index_refused"], "{}", lines.join("\n"));
    assert_eq!(failures[0].detail, "no built-in key signed it");
    assert!(
        started.elapsed() < Duration::from_secs(300),
        "the gate waited out the store wait"
    );
}

/// The longest any one smoke here may take: a wait that never ends fails the test, not CI.
const TEST_BOUND: Duration = Duration::from_secs(240);

async fn bounded_smoke(
    cfg: SmokeConfig,
) -> (
    Result<store_smoke::Passed, Vec<store_smoke::Failure>>,
    Vec<String>,
) {
    tokio::time::timeout(TEST_BOUND, smoke(cfg))
        .await
        .expect("the smoke's own waits must end it")
}

/// A store whose index lists a prompt file that is not there: at the store wait's end the gate
/// judges what came (the prompt is still downloading), and the daemon never hands its prompts
/// to the prompt layers, so the run cannot start either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_listed_prompt_that_never_comes_ends_the_store_wait_as_not_loaded() {
    let (own, system) = plan_keys();
    let others = other_stages();
    let store = Store::publish(&with_other_stages(
        &[
            (&system, "You design systems.\n", None),
            (&own, "Plan the design.\n", None),
        ],
        &others,
    ));
    let (gone, text) = &others[0];
    std::fs::remove_file(
        store
            .root()
            .join(format!("prompts/{gone}/{}.md", sha(text.as_bytes()))),
    )
    .unwrap();
    let home = home();
    let mut cfg = store.config(home.path());
    cfg.store_wait = Duration::from_secs(10);
    cfg.turn_wait = Duration::from_secs(3);
    let (result, lines) = bounded_smoke(cfg).await;
    let failures = result.expect_err("a store missing a listed prompt must fail the gate");
    let codes: Vec<&str> = failures.iter().map(|f| f.code).collect();
    assert_eq!(
        codes,
        ["prompts.not_loaded", "prompts.not_published"],
        "{}",
        lines.join("\n")
    );
    let listed = others.len() + 2;
    assert_eq!(
        failures[0].detail,
        format!(
            "{} of {listed} listed prompts loaded (0 refused, 1 downloading)",
            listed - 1
        )
    );
}

/// Answers every turn as the scripted agent does, but holds a turn that takes a role prompt
/// until its run is cancelled (or a bound passes), so the run never gets one.
#[derive(Debug, Default)]
struct HoldsPromptedTurns {
    inner: Arc<ScriptedAgent>,
    cancelled: Mutex<bool>,
    told: Condvar,
}

impl Agent for HoldsPromptedTurns {
    fn cancel(&self, workflow: &str) {
        *self.cancelled.lock().unwrap() = true;
        self.told.notify_all();
        self.inner.cancel(workflow);
    }
    fn run(&self, req: &AgentRequest) -> Result<AgentOutput, PortError> {
        let prompted = req
            .stage_id
            .as_deref()
            .is_some_and(|s| stage_prompt(s, false).is_some());
        if !prompted {
            return self.inner.run(req);
        }
        let held = self.cancelled.lock().unwrap();
        let _ = self
            .told
            .wait_timeout_while(held, Duration::from_secs(30), |cancelled| !*cancelled)
            .unwrap();
        Err(
            serde_json::from_value(json!({"message": "held by the test", "retryable": false}))
                .unwrap(),
        )
    }
}

/// A run that never reaches a turn with a role prompt ends the gate at the turn wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_that_never_gets_a_prompted_turn_times_out() {
    let (own, system) = plan_keys();
    let others = other_stages();
    let store = Store::publish(&with_other_stages(
        &[
            (&system, "You design systems.\n", None),
            (&own, "Plan the design.\n", None),
        ],
        &others,
    ));
    let home = home();
    let mut cfg = store.config(home.path());
    cfg.turn_wait = Duration::from_secs(5);
    let held = Arc::new(HoldsPromptedTurns {
        inner: ScriptedAgent::new(),
        ..HoldsPromptedTurns::default()
    });
    let agent: Arc<dyn Agent> = held;
    cfg.agent = agent;
    let (result, lines) = bounded_smoke(cfg).await;
    let failures = result.expect_err("a run with no prompted turn must fail the gate");
    let codes: Vec<&str> = failures.iter().map(|f| f.code).collect();
    assert_eq!(codes, ["turn.timeout"], "{}", lines.join("\n"));
    assert!(
        failures[0]
            .detail
            .starts_with("no turn with a role prompt within 5s"),
        "{failures:?}"
    );
}
