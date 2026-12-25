//! `tammad store-smoke`: the release gate against the live flow store.
//!
//! v0.1.70 shipped with a store reader that refused all 403 of the store's prompts without a
//! word, so no planning could start; nothing before the release had started the app against the
//! store. This runs the shipped daemon on a fresh home against the store it would use and fails
//! unless:
//!
//! 1. the daemon's own first check takes a signed index (built-in keys, target `desktop`, the
//!    address's channel) and every file it lists;
//! 2. every prompt entry is taken, loaded and its text matches its sha256, and every flow meant
//!    for this version loads ([`judge_store`]);
//! 3. the first turn of a planning run that takes a role prompt reaches the agent with exactly
//!    the app's rendering of the store's text for that stage's role and action.
//!
//! The run is the app's own built-in `adl.plan` (or `--flow`): no flow from the store is executed.
//! The store's flows are only taken, verified and loaded, as the app does for new runs.
//!
//! The agent is the workflows' scripted agent ([`ScriptedAgent`], unless the caller gives
//! another): no account, no model, no
//! network but the store's. Everything printed is counts, keys, codes and digests: the store is
//! public, but CI logs are too, so no path, address from the environment or prompt text
//! ([`report`] says it).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{json, Value};
use sha2::Digest as _;
use tamma_core::StateRoot;
use tamma_threads::config::role_prompts as prompt_layers;
use tamma_workflows::flow_store::Chosen;
use tamma_workflows::ports::{Agent, AgentOutput, AgentRequest, PortError, ScriptedAgent};
use tamma_workflows::role_prompts::{issue_is_bug, stage_prompt, StagePrompt, STAGE_PROMPTS};

use crate::flow_store::{open_saved, probe_index, FlowStoreConfig, IndexProbe};
use crate::{Client, DaemonConfig};

/// The planning flow a run starts unless told another.
pub const DEFAULT_FLOW: &str = "adl.plan";
/// How long the daemon's first store check may take to bring every file.
pub const DEFAULT_STORE_WAIT: Duration = Duration::from_secs(600);
/// How long, once the run starts, its first turn with a role prompt may take to come.
pub const DEFAULT_TURN_WAIT: Duration = Duration::from_secs(120);
/// How often the saved store and the run are looked at.
const POLL: Duration = Duration::from_millis(500);
/// The longest one call to the daemon may take.
const CALL_WAIT: Duration = Duration::from_secs(30);
/// The longest the daemon may take to stop.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(60);

/// The made-up issue the run plans. Not a bug, so the stages take their feature prompts.
const ISSUE_ID: &str = "SMOKE-1";
const ISSUE_TITLE: &str = "Add a greeting to the README";
const ISSUE_BRIEF: &str = "Add one line that greets the reader to README.md.";

/// What one smoke run uses.
#[derive(Debug, Clone)]
pub struct SmokeConfig {
    /// A home that is empty or not there yet: it is the daemon's `TAMMA_HOME`.
    pub home: PathBuf,
    pub store: FlowStoreConfig,
    /// The workflow definition the run starts.
    pub flow: String,
    pub store_wait: Duration,
    pub turn_wait: Duration,
    /// What answers the run's turns: the scripted agent.
    pub agent: Arc<dyn Agent>,
}

impl SmokeConfig {
    pub fn new(home: PathBuf, store: FlowStoreConfig) -> SmokeConfig {
        SmokeConfig {
            home,
            store,
            flow: DEFAULT_FLOW.to_owned(),
            store_wait: DEFAULT_STORE_WAIT,
            turn_wait: DEFAULT_TURN_WAIT,
            agent: ScriptedAgent::new(),
        }
    }
}

/// `inner`, keeping each turn once `inner` has answered it: a turn counts as reached when the
/// agent took it.
#[derive(Debug)]
pub(crate) struct Recorded {
    inner: Arc<dyn Agent>,
    calls: Mutex<Vec<AgentRequest>>,
}

impl Recorded {
    /// `inner`, with no turn taken yet.
    #[cfg(test)]
    pub(crate) fn new(inner: Arc<dyn Agent>) -> Recorded {
        Recorded {
            inner,
            calls: Mutex::default(),
        }
    }

    pub(crate) fn calls(&self) -> Vec<AgentRequest> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Agent for Recorded {
    fn ready(&self, project_id: &str, routing_roles: &[&str]) -> tamma_workflows::Result<()> {
        self.inner.ready(project_id, routing_roles)
    }
    fn outstanding(&self, workflow: &str) -> (bool, bool) {
        self.inner.outstanding(workflow)
    }
    fn begin_drive(&self, workflow: &str) {
        self.inner.begin_drive(workflow);
    }
    fn end_drive(&self, workflow: &str) {
        self.inner.end_drive(workflow);
    }
    fn cancel(&self, workflow: &str) {
        self.inner.cancel(workflow);
    }
    fn has_eligible_account(&self, req: &AgentRequest) -> bool {
        self.inner.has_eligible_account(req)
    }
    fn run(&self, req: &AgentRequest) -> Result<AgentOutput, PortError> {
        let out = self.inner.run(req);
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(req.clone());
        out
    }
}

/// One reason the gate fails: a stable code and what it is about (keys, counts, codes only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub code: &'static str,
    pub detail: String,
    /// For a refused prompt entry, the reader's code for why (`PromptRefusal::code`).
    pub refusal: Option<&'static str>,
}

impl Failure {
    fn new(code: &'static str, detail: impl Into<String>) -> Failure {
        Failure {
            code,
            detail: detail.into(),
            refusal: None,
        }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.detail)
    }
}

/// What a store check gave, in counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreCounts {
    pub seq: Option<u64>,
    pub prompts_listed: usize,
    pub prompts_taken: usize,
    pub prompts_refused: usize,
    /// `id@version` of each flow a new run can start: not one the store switched off, nor one
    /// that starts such a flow.
    pub flows: Vec<String>,
    /// The ids of the flows the store switched off: kept for runs already going, never started.
    pub turned_off: Vec<String>,
}

/// The first prompted turn, as it should be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Turn {
    pub stage: String,
    pub prompt_key: String,
    /// The store's sha256 of the stage's own prompt text.
    pub prompt_sha256: String,
    /// The sha256 of the role prompt the agent got.
    pub received_sha256: String,
}

/// What a passing run saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Passed {
    pub store: StoreCounts,
    pub turn: Turn,
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(sha2::Sha256::digest(bytes))
}

/// The home must be one nothing has used: the smoke never runs on a person's Tamma folder.
pub fn check_fresh(home: &Path) -> Result<(), Failure> {
    match std::fs::read_dir(home).map(|mut entries| entries.next().is_none()) {
        Ok(true) => Ok(()),
        Ok(false) => Err(Failure::new(
            "home.not_fresh",
            "the home folder is not empty; give a new one (mktemp -d)",
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Failure::new("home.unreadable", e.kind().to_string())),
    }
}

/// The counts of `chosen`.
pub fn counts(chosen: &Chosen) -> StoreCounts {
    StoreCounts {
        seq: chosen.prompts.seq,
        prompts_listed: chosen.prompts.listed,
        prompts_taken: chosen.prompts.prompts.len(),
        prompts_refused: chosen.refused_prompts.len(),
        flows: chosen
            .loaded
            .all_startable()
            .into_iter()
            .map(|f| format!("{}@{}", f.id, f.version))
            .collect(),
        turned_off: chosen.loaded.turned_off.iter().cloned().collect(),
    }
}

/// Whether the saved store is the whole of what its index lists: nothing left to download.
fn settled(chosen: &Chosen) -> bool {
    !chosen.prompts.no_index && chosen.wanted.is_empty() && chosen.wanted_prompts.is_empty()
}

/// Everything wrong with the saved store for this app: refused prompts or ones still not
/// downloaded, a stage whose own prompt it lacks or cannot render, no flow for this version, a
/// flow meant for this version that does not load, or a notice the person would be given. Empty
/// when the store is fit for this release. (Every text taken already matched its sha256: the
/// reader takes no other.)
pub fn judge_store(chosen: &Chosen) -> Vec<Failure> {
    let mut out = Vec::new();
    if chosen.prompts.no_index {
        out.push(Failure::new(
            "store.no_index",
            "no signed index was taken (the daemon's log names why)",
        ));
        return out;
    }
    if let Some(notice) = chosen.notice() {
        out.push(Failure::new(
            notice.kind(),
            "the person would be told no flow can run",
        ));
    }
    for r in &chosen.refused_prompts {
        out.push(Failure {
            refusal: Some(r.reason.code()),
            ..Failure::new("prompts.refused", format!("{} {}", r.key, r.reason.code()))
        });
    }
    let p = &chosen.prompts;
    if p.listed == 0 {
        out.push(Failure::new(
            "prompts.none_listed",
            "the index lists no prompt",
        ));
    }
    if p.prompts.len() + p.refused.len() != p.listed {
        out.push(Failure::new(
            "prompts.not_loaded",
            format!(
                "{} of {} listed prompts loaded ({} refused, {} downloading)",
                p.prompts.len(),
                p.listed,
                p.refused.len(),
                p.downloading.len()
            ),
        ));
    }
    // Every stage's own prompt, bug and feature alike, renders from the store's texts. One the
    // index lists but this app refused or has not downloaded is named above already, and so is
    // the role's `_system` prompt still downloading, which the stage waits for as well.
    for stage in STAGE_PROMPTS {
        let key = format!("{}/{}", stage.role, stage.action);
        let system = format!("{}/{}", stage.role, prompt_layers::SYSTEM_ACTION);
        if p.refused.contains(&key)
            || p.downloading.contains(&key)
            || p.downloading.contains(&system)
        {
            continue;
        }
        if let Err(f) = expected_role_prompt(chosen, *stage) {
            out.push(f);
        }
    }
    let loaded = &chosen.loaded;
    if loaded.flows.is_empty() && loaded.broken.is_empty() && loaded.downloading.is_empty() {
        let newer = chosen.skipped.iter().filter(|s| s.for_newer_app).count();
        out.push(Failure::new(
            "flows.none_listed",
            format!("the index lists no flow this version runs ({newer} versions for a newer app)"),
        ));
    } else if !loaded.flows.is_empty() && loaded.all_startable().is_empty() {
        // No flow that loaded can start (switched off in the store, starting one that is, nested
        // too deep, or a version of it broken): the person could start none. One flow off among
        // others that start is the store's choice, not this release's defect: it is listed in
        // the counts as off. Each is named with why, by its code.
        let ids: std::collections::BTreeSet<&str> =
            loaded.flows.iter().map(|f| f.id.as_str()).collect();
        let why: Vec<String> = ids
            .into_iter()
            .map(|id| {
                let code = match loaded.start_refused(id) {
                    Some(refused) => refused.reason(),
                    None => tamma_workflows::shared_flows::DISABLED,
                };
                format!("{id} {code}")
            })
            .collect();
        out.push(Failure::new(
            "flows.none_startable",
            format!("no loaded flow can start: {}", why.join(", ")),
        ));
    }
    for b in &chosen.loaded.broken {
        out.push(Failure::new(
            "flows.broken",
            format!("{}: {}", b.id, b.reason),
        ));
    }
    for s in chosen.skipped.iter().filter(|s| !s.for_newer_app) {
        out.push(Failure::new(
            "flows.skipped",
            format!("{}@{}: {}", s.id, s.version, s.reason),
        ));
    }
    for id in &chosen.loaded.downloading {
        out.push(Failure::new("flows.downloading", id.clone()));
    }
    out
}

/// The role prompt the app gives `stage` from the store's verified texts in `chosen`, and the
/// store key and sha256 of the stage's own prompt. A stage whose own prompt is not in the store
/// fails: the role's `_system` prompt standing in for it is not what the store meant.
pub fn expected_role_prompt(
    chosen: &Chosen,
    stage: StagePrompt,
) -> Result<(String, String, String), Failure> {
    let key = format!("{}/{}", stage.role, stage.action);
    let Some(own) = chosen.prompts.prompts.get(&key) else {
        return Err(Failure::new("role_prompt.not_in_store", key));
    };
    let layers = prompt_layers::Layers::load(None, &[], chosen.prompts.to_role_map()).with_store(
        prompt_layers::StoreStatus {
            downloaded: true,
            listed: chosen.prompts.listed,
            refused: chosen.prompts.refused.clone(),
            downloading: chosen.prompts.downloading.clone(),
            off: chosen.prompts.store_off,
        },
    );
    // The stage's own text must say something once rendered: `_system` alone is not it.
    let own_text = prompt_layers::render_template(
        &tamma_workflows::stage_prompts::cut_standalone_section(&own.raw),
        stage.role,
    )
    .map_err(|e| Failure::new("role_prompt.render", format!("{key}: {e}")))?;
    if own_text.trim().is_empty() {
        return Err(Failure::new("role_prompt.empty", key));
    }
    let rendered = prompt_layers::render(&layers, stage.role, stage.action)
        .map_err(|e| Failure::new("role_prompt.render", e.to_string()))?;
    Ok((rendered, key, own.sha256.clone()))
}

/// Whether `req`, a turn of a run planning a bug (`bug`) or a feature, got exactly the app's
/// rendering of the store's text for its stage's role and action. `None` when its stage takes
/// no role prompt.
pub fn judge_turn(req: &AgentRequest, chosen: &Chosen, bug: bool) -> Option<Result<Turn, Failure>> {
    let stage_id = req.stage_id.as_deref()?;
    let stage = stage_prompt(stage_id, bug)?;
    Some(
        expected_role_prompt(chosen, stage).and_then(|(expected, key, sha)| {
            // A turn given no role prompt got nothing like the store's text: a mismatch too.
            let received = req.role_prompt.as_deref().unwrap_or_default();
            let received_sha = sha256_hex(received.as_bytes());
            if received != expected {
                return Err(Failure::new(
                    "role_prompt.mismatch",
                    format!(
                    "stage {stage_id} got sha256 {received_sha}, the store's {key} renders to {}",
                    sha256_hex(expected.as_bytes())
                ),
                ));
            }
            Ok(Turn {
                stage: stage_id.to_owned(),
                prompt_key: key,
                prompt_sha256: sha,
                received_sha256: received_sha,
            })
        }),
    )
}

/// Prints every failure with its detail, then one JSON line of the result: counts, codes and
/// digests. `home` (a runner's temporary folder) is printed as `<home>`. Whether the gate passed.
pub fn report(result: &Result<Passed, Vec<Failure>>, home: &Path, say: &dyn Fn(&str)) -> bool {
    let homes: Vec<String> = [Some(home.to_path_buf()), std::fs::canonicalize(home).ok()]
        .into_iter()
        .flatten()
        .map(|h| h.display().to_string())
        .collect();
    let without_home = |line: &str| {
        homes.iter().fold(line.to_owned(), |line, h| {
            line.replace(h.as_str(), "<home>")
        })
    };
    // A failure's detail may quote the daemon: scrubbed. The result line is codes, counts and
    // digests only, kept as they are for the CI report that reads it.
    let fail = |f: &Failure| {
        say(&crate::logging::scrub_text(&without_home(&format!(
            "FAIL {f}"
        ))))
    };
    let result_line = |v: Value| say(&without_home(&v.to_string()));
    match result {
        Ok(passed) => {
            result_line(json!({
                "status": "passed",
                "seq": passed.store.seq,
                "prompts_listed": passed.store.prompts_listed,
                "prompts_taken": passed.store.prompts_taken,
                "flows": passed.store.flows,
                "turned_off": passed.store.turned_off,
                "stage": passed.turn.stage,
                "prompt": passed.turn.prompt_key,
                "prompt_sha256": passed.turn.prompt_sha256,
                "received_sha256": passed.turn.received_sha256,
            }));
            true
        }
        Err(failures) => {
            let mut refusals = std::collections::BTreeMap::<&str, usize>::new();
            for f in failures {
                fail(f);
                if let Some(code) = f.refusal {
                    *refusals.entry(code).or_default() += 1;
                }
            }
            let codes: Vec<&str> = failures.iter().map(|f| f.code).collect();
            result_line(json!({"status": "failed", "failures": codes, "refusals": refusals}));
            false
        }
    }
}

/// Runs the gate on `cfg.home`, which the caller made sure was fresh ([`check_fresh`]) before
/// anything (its log, say) went into it. `say` gets each line to print. Every failure found is
/// returned, not only the first: a store whose prompts are refused also shows what that does to
/// the run.
pub async fn run(cfg: SmokeConfig, say: &(dyn Fn(&str) + Sync)) -> Result<Passed, Vec<Failure>> {
    let root = StateRoot::open(&cfg.home)
        .map_err(|e| vec![Failure::new("home.unusable", e.to_string())])?;
    let repo = make_repo(&cfg.home.join("smoke-repo")).map_err(|f| vec![f])?;

    let agent = Arc::new(Recorded {
        inner: cfg.agent.clone(),
        calls: Mutex::default(),
    });
    let mut config = DaemonConfig::hermetic(root);
    config.flow_store = Some(cfg.store.clone());
    config.inject_tamma_mcp = false;
    config.workflows.ports = tamma_workflows::Ports {
        agent: agent.clone(),
        ..tamma_workflows::Ports::with_agent_pids(tamma_core::agent_pids::AgentPidRegistry::new())
    };
    config.workflow_ports_injected = true;
    // The run goes straight to planning: the requirements stage in front of work, and the
    // one-step brief that may stand in for planning, are not what this checks.
    config.workflows.requirements.gate_work = false;
    config.workflows.fast_path = false;

    let daemon = tammad_start(config).await.map_err(|f| vec![f])?;
    let result = drive(&cfg, &daemon, &agent, &repo, say).await;
    if tokio::time::timeout(SHUTDOWN_WAIT, daemon.shutdown())
        .await
        .is_ok()
    {
        return result;
    }
    let late = Failure::new(
        "daemon.shutdown",
        format!(
            "the daemon did not stop within {}s",
            SHUTDOWN_WAIT.as_secs()
        ),
    );
    let mut failures = result.err().unwrap_or_default();
    failures.push(late);
    Err(failures)
}

async fn tammad_start(config: DaemonConfig) -> Result<crate::RunningDaemon, Failure> {
    crate::start(config)
        .await
        .map_err(|e| Failure::new("daemon.start", crate::logging::scrub_text(&e.to_string())))
}

async fn drive(
    cfg: &SmokeConfig,
    daemon: &crate::RunningDaemon,
    agent: &Recorded,
    repo: &Path,
    say: &(dyn Fn(&str) + Sync),
) -> Result<Passed, Vec<Failure>> {
    // 1. The daemon's own first check, read back as the daemon reads it.
    let chosen = wait_for_store(cfg, say).await.map_err(|f| vec![f])?;
    let got = counts(&chosen);
    say(&format!(
        "store: index seq {} taken; prompts listed {}, taken {}, refused {}; flows {} [{}]; turned off {} [{}]",
        got.seq.map_or("-".into(), |s| s.to_string()),
        got.prompts_listed,
        got.prompts_taken,
        got.prompts_refused,
        got.flows.len(),
        got.flows.join(", "),
        got.turned_off.len(),
        got.turned_off.join(", "),
    ));
    // 2. Fit for this release.
    let mut failures = judge_store(&chosen);
    if chosen.prompts.no_index {
        return Err(failures);
    }
    if failures.is_empty() {
        say(&format!(
            "store: every listed prompt taken ({}) and every stage's own prompt renders",
            got.prompts_taken
        ));
    }

    // 3. A planning run's first prompted turn.
    let mut c = Client::connect_with_user_session(
        daemon.endpoint(),
        "tammad-store-smoke",
        tamma_core::UserSessionAuth::Capability {
            secret: daemon.user_session_secret().to_owned(),
        },
    )
    .await
    .map_err(|e| {
        let why = crate::logging::scrub_text(&e.to_string());
        failures.push(Failure::new("ipc.connect", why));
        std::mem::take(&mut failures)
    })?;
    let mut run_id = None;
    let turn = plan_turn(cfg, &mut c, agent, repo, &chosen, &mut run_id, say).await;
    // The run stops here, before the daemon does.
    if let Some(id) = run_id {
        let reason = "the store smoke has seen its first prompted turn";
        let cancelled = call(
            &mut c,
            "workflow.cancel",
            json!({"workflow_id": id, "reason": reason}),
        );
        if let Err(f) = cancelled.await {
            say(&format!("run: not cancelled ({f})"));
        }
    }
    match turn {
        Ok(turn) if failures.is_empty() => Ok(Passed { store: got, turn }),
        Ok(_) => Err(failures),
        Err(f) => {
            failures.push(f);
            Err(failures)
        }
    }
}

/// Waits until the daemon's check has brought everything its index lists, and gives what the
/// saved store holds then, or at `cfg.store_wait` whatever it holds ([`judge_store`] names what
/// is missing). An index this app refuses fails at once: no later check takes it.
async fn wait_for_store(cfg: &SmokeConfig, say: &(dyn Fn(&str) + Sync)) -> Result<Chosen, Failure> {
    let deadline = tokio::time::Instant::now() + cfg.store_wait;
    match probe_index(&cfg.store, cfg.home.join("smoke-index")).await {
        Ok(()) => {}
        Err(IndexProbe::Refused(why)) => return Err(Failure::new("store.index_refused", why)),
        // The daemon's checks try again; the wait below says how that went.
        Err(IndexProbe::NotTaken(why)) => {
            say(&format!("store: the index did not come yet ({why})"))
        }
    }
    let (store, flows) = (cfg.store.clone(), cfg.home.join("flows"));
    loop {
        let (store, flows) = (store.clone(), flows.clone());
        let chosen = tokio::task::spawn_blocking(move || {
            open_saved(&store, &flows).map(|(saved, _channel)| saved.choose())
        })
        .await
        .map_err(|_| Failure::new("store.read", "reading the saved store panicked"))?
        .map_err(|reason| Failure::new("store.address", reason))?;
        if settled(&chosen) || tokio::time::Instant::now() >= deadline {
            return Ok(chosen);
        }
        tokio::time::sleep(POLL).await;
    }
}

async fn call(c: &mut Client, method: &str, params: Value) -> Result<Value, Failure> {
    let Ok(answer) = tokio::time::timeout(CALL_WAIT, c.call(method, params)).await else {
        return Err(Failure::new(
            "ipc.timeout",
            format!("{method} got no answer within {}s", CALL_WAIT.as_secs()),
        ));
    };
    answer.map_err(|e| {
        // The daemon's own error code and message (a frame over the ceiling, say), scrubbed.
        let why = match e.rpc() {
            Some(r) => {
                let code = r.data.as_ref().and_then(|d| d["code"].as_str());
                format!("{} {}: {}", r.code, code.unwrap_or("-"), r.message)
            }
            None => e.to_string(),
        };
        Failure::new(
            "ipc.call",
            crate::logging::scrub_text(&format!("{method} failed ({why})")),
        )
    })
}

/// Finishes the tutorial as Desktop does, adds `repo` as a project, starts `cfg.flow` for the
/// made-up issue (its id goes in `run_id`) and waits for its first turn that takes a role
/// prompt, judged by [`judge_turn`].
async fn plan_turn(
    cfg: &SmokeConfig,
    c: &mut Client,
    agent: &Recorded,
    repo: &Path,
    chosen: &Chosen,
    run_id: &mut Option<String>,
    say: &(dyn Fn(&str) + Sync),
) -> Result<Turn, Failure> {
    // The published prompts reach the app's prompt layers before the run starts.
    let deadline = tokio::time::Instant::now() + cfg.turn_wait;
    loop {
        let listed = call(c, "config.prompts", json!({})).await?;
        let published = listed["seq"].as_u64() == chosen.prompts.seq
            && listed["downloading"].as_array().is_some_and(Vec::is_empty);
        if published {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(Failure::new(
                "prompts.not_published",
                "the daemon did not hand the store's prompts to its prompt layers",
            ));
        }
        tokio::time::sleep(POLL).await;
    }

    let now = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(|e| Failure::new("clock", e.to_string()))?;
    let level = tamma_workflows::tutorial::levels_json()["dial"]["default"].clone();
    let ticks: Vec<Value> = tamma_workflows::tutorial::STATEMENTS
        .iter()
        .map(|(screen, statement)| json!({"screen": screen, "statement": statement, "at": now}))
        .collect();
    call(
        c,
        "governance.tutorial.complete",
        json!({"version": tamma_workflows::tutorial::TUTORIAL_VERSION,
               "level": level, "ticks": ticks}),
    )
    .await?;
    let added = call(c, "project.add", json!({"path": repo})).await?;
    let project = added["project_id"].as_str().unwrap_or_default().to_owned();
    let params = json!({
        "definition_id": cfg.flow,
        "project_id": project,
        "repo_path": repo,
        "issue_id": ISSUE_ID,
        "title": ISSUE_TITLE,
        "brief": ISSUE_BRIEF,
        "wait": false,
    });
    let bug = issue_is_bug(&params);
    let started = call(c, "workflow.start", params).await?;
    let id = started["workflow_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    *run_id = Some(id.clone());
    say(&format!("run: {} started", cfg.flow));

    let deadline = tokio::time::Instant::now() + cfg.turn_wait;
    loop {
        let calls = agent.calls();
        if let Some(verdict) = calls.iter().find_map(|req| judge_turn(req, chosen, bug)) {
            let turn = verdict?;
            say(&format!(
                "turn: stage {} got {} (store sha256 {}); received role prompt sha256 {} is the app's rendering of it",
                turn.stage, turn.prompt_key, turn.prompt_sha256, turn.received_sha256
            ));
            return Ok(turn);
        }
        let status = call(c, "workflow.status", json!({"workflow_id": id})).await?;
        if stopped(&status) {
            let inbox = call(c, "task.inbox", json!({"workflow_id": id})).await?;
            return Err(Failure::new("run.stopped", why_stopped(&status, &inbox)));
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(Failure::new(
                "turn.timeout",
                format!(
                    "no turn with a role prompt within {}s; the run is {}",
                    cfg.turn_wait.as_secs(),
                    status["status"].as_str().unwrap_or("unknown")
                ),
            ));
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Whether a run that has not reached its first prompted turn never will: it ended, or it
/// waits for the person (a failed step asks for help).
fn stopped(status: &Value) -> bool {
    let waits_for_person = status["pending_tasks"]
        .as_array()
        .is_some_and(|t| !t.is_empty());
    match status["status"].as_str() {
        Some("running") => false,
        Some("waiting") => waits_for_person,
        _ => true,
    }
}

/// A stopped run as one line: its status, its escalation's code and message, and each open
/// task's kind, reason and summary, scrubbed.
fn why_stopped(status: &Value, inbox: &Value) -> String {
    let mut parts = vec![format!(
        "the run is {}",
        status["status"].as_str().unwrap_or("unknown")
    )];
    for k in ["code", "message"] {
        if let Some(v) = status["escalation"][k].as_str() {
            parts.push(format!("escalation {k}: {v}"));
        }
    }
    for t in inbox["tasks"].as_array().into_iter().flatten() {
        parts.push(format!(
            "open task {} ({}): {}",
            t["kind"].as_str().unwrap_or("-"),
            t["reason"].as_str().unwrap_or("-"),
            t["summary"].as_str().unwrap_or("-"),
        ));
    }
    crate::logging::scrub_text(&parts.join("; "))
}

/// A new Git repository with one commit, for the run's project.
pub(crate) fn make_repo(dir: &Path) -> Result<PathBuf, Failure> {
    std::fs::create_dir_all(dir).map_err(|e| Failure::new("repo.create", e.kind().to_string()))?;
    std::fs::write(dir.join("README.md"), "# Smoke\n")
        .map_err(|e| Failure::new("repo.create", e.kind().to_string()))?;
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["add", "-A"],
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--no-verify",
            "-m",
            "init",
        ],
    ] {
        let out = tamma_core::process::Cmd::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Tamma smoke")
            .env("GIT_AUTHOR_EMAIL", "smoke@example.invalid")
            .env("GIT_COMMITTER_NAME", "Tamma smoke")
            .env("GIT_COMMITTER_EMAIL", "smoke@example.invalid")
            .env_remove("GIT_DIR")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_WORK_TREE")
            .output()
            .map_err(|e| Failure::new("repo.git", e.kind().to_string()))?;
        if !out.status.success() {
            return Err(Failure::new(
                "repo.git",
                format!("git {} failed", args.join(" ")),
            ));
        }
    }
    Ok(dir.to_path_buf())
}

#[cfg(test)]
mod tests;
