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
//! The agent is the workflows' scripted agent ([`ScriptedAgent`]): no account, no model, no
//! network but the store's. Everything printed is counts, keys, codes and digests: the store is
//! public, but CI logs are too, so no path, address from the environment or prompt text.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use sha2::Digest as _;
use tamma_core::StateRoot;
use tamma_threads::config::role_prompts as prompt_layers;
use tamma_workflows::flow_store::Chosen;
use tamma_workflows::ports::{AgentRequest, ScriptedAgent};
use tamma_workflows::role_prompts::{issue_is_bug, stage_prompt, StagePrompt};

use crate::flow_store::{open_saved, FlowStoreConfig};
use crate::{Client, DaemonConfig};

/// The planning flow a run starts unless told another.
pub const DEFAULT_FLOW: &str = "adl.plan";
/// How long the daemon's first store check may take to bring every file.
pub const DEFAULT_STORE_WAIT: Duration = Duration::from_secs(600);
/// How long, once the run starts, its first turn with a role prompt may take to come.
pub const DEFAULT_TURN_WAIT: Duration = Duration::from_secs(120);
/// How often the saved store and the run are looked at.
const POLL: Duration = Duration::from_millis(500);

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
}

impl SmokeConfig {
    pub fn new(home: PathBuf, store: FlowStoreConfig) -> SmokeConfig {
        SmokeConfig {
            home,
            store,
            flow: DEFAULT_FLOW.to_owned(),
            store_wait: DEFAULT_STORE_WAIT,
            turn_wait: DEFAULT_TURN_WAIT,
        }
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
    /// `id@version` of each flow new runs use.
    pub flows: Vec<String>,
}

/// What a passing run saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Passed {
    pub store: StoreCounts,
    pub stage: String,
    pub prompt_key: String,
    /// The store's sha256 of the stage's own prompt text.
    pub prompt_sha256: String,
    /// The sha256 of the role prompt the agent got.
    pub received_sha256: String,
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
            .flows
            .iter()
            .map(|f| format!("{}@{}", f.id, f.version))
            .collect(),
    }
}

/// Whether the saved store is the whole of what its index lists: nothing left to download.
fn settled(chosen: &Chosen) -> bool {
    !chosen.prompts.no_index && chosen.wanted.is_empty() && chosen.wanted_prompts.is_empty()
}

/// Everything wrong with a settled store for this app: refused or missing prompts, a text whose
/// sha256 is not its entry's, a flow meant for this version that does not load, or a notice the
/// person would be given. Empty when the store is fit for this release.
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
    for (key, stored) in &p.prompts {
        if sha256_hex(stored.raw.as_bytes()) != stored.sha256 {
            out.push(Failure::new("prompts.sha256", key.clone()));
        }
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
        },
    );
    let rendered = prompt_layers::render(&layers, stage.role, stage.action)
        .map_err(|e| Failure::new("role_prompt.render", e.to_string()))?;
    Ok((rendered, key, own.sha256.clone()))
}

/// The first turn in `calls` whose stage takes a role prompt, with that stage's prompt.
fn first_prompted_turn(calls: &[AgentRequest], bug: bool) -> Option<(&AgentRequest, StagePrompt)> {
    calls.iter().find_map(|c| {
        let stage = stage_prompt(c.stage_id.as_deref()?, bug)?;
        Some((c, stage))
    })
}

/// Runs the gate on `cfg.home`, which the caller made sure was fresh ([`check_fresh`]) before
/// anything (its log, say) went into it. `say` gets each line to print. Every failure found is
/// returned, not only the first: a store whose prompts are refused also shows what that does to
/// the run.
pub async fn run(cfg: SmokeConfig, say: &(dyn Fn(&str) + Sync)) -> Result<Passed, Vec<Failure>> {
    let root = StateRoot::open(&cfg.home)
        .map_err(|e| vec![Failure::new("home.unusable", e.to_string())])?;
    let repo = make_repo(&cfg.home.join("smoke-repo")).map_err(|f| vec![f])?;

    let agent = ScriptedAgent::new();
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
    daemon.shutdown().await;
    result
}

async fn tammad_start(config: DaemonConfig) -> Result<crate::RunningDaemon, Failure> {
    crate::start(config)
        .await
        .map_err(|e| Failure::new("daemon.start", crate::logging::scrub_text(&e.to_string())))
}

async fn drive(
    cfg: &SmokeConfig,
    daemon: &crate::RunningDaemon,
    agent: &Arc<ScriptedAgent>,
    repo: &Path,
    say: &(dyn Fn(&str) + Sync),
) -> Result<Passed, Vec<Failure>> {
    // 1. The daemon's own first check, read back as the daemon reads it.
    let chosen = wait_for_store(cfg).await.map_err(|f| vec![f])?;
    let got = counts(&chosen);
    say(&format!(
        "store: index seq {} taken; prompts listed {}, taken {}, refused {}; flows {} [{}]",
        got.seq.map_or("-".into(), |s| s.to_string()),
        got.prompts_listed,
        got.prompts_taken,
        got.prompts_refused,
        got.flows.len(),
        got.flows.join(", "),
    ));
    // 2. Fit for this release.
    let mut failures = judge_store(&chosen);
    for f in &failures {
        say(&format!("FAIL {f}"));
    }
    if chosen.prompts.no_index {
        return Err(failures);
    }
    if failures.is_empty() {
        say(&format!(
            "store: every prompt's text matches its sha256 ({})",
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
    .map_err(|e| vec![Failure::new("ipc.connect", e.to_string())])?;
    let turn = plan_turn(cfg, &mut c, agent, repo, &chosen, say).await;
    match turn {
        Ok((stage, key, prompt_sha256, received_sha256)) if failures.is_empty() => Ok(Passed {
            store: got,
            stage,
            prompt_key: key,
            prompt_sha256,
            received_sha256,
        }),
        Ok(_) => Err(failures),
        Err(f) => {
            say(&format!("FAIL {f}"));
            failures.push(f);
            Err(failures)
        }
    }
}

/// Waits until the daemon's check has brought everything its index lists, and gives what the
/// saved store holds then.
async fn wait_for_store(cfg: &SmokeConfig) -> Result<Chosen, Failure> {
    let deadline = tokio::time::Instant::now() + cfg.store_wait;
    let (store, flows) = (cfg.store.clone(), cfg.home.join("flows"));
    loop {
        let (store, flows) = (store.clone(), flows.clone());
        let chosen = tokio::task::spawn_blocking(move || {
            open_saved(&store, &flows).map(|(saved, _channel)| saved.choose())
        })
        .await
        .map_err(|_| Failure::new("store.read", "reading the saved store panicked"))?
        .map_err(|reason| Failure::new("store.address", reason))?;
        if settled(&chosen) {
            return Ok(chosen);
        }
        if tokio::time::Instant::now() >= deadline {
            if chosen.prompts.no_index {
                return Ok(chosen);
            }
            return Err(Failure::new(
                "store.not_settled",
                format!(
                    "after {}s, {} flow versions and {} prompts were still not downloaded (the daemon's log names why)",
                    cfg.store_wait.as_secs(),
                    chosen.wanted.len(),
                    chosen.wanted_prompts.len()
                ),
            ));
        }
        tokio::time::sleep(POLL).await;
    }
}

async fn call(c: &mut Client, method: &str, params: Value) -> Result<Value, Failure> {
    c.call(method, params).await.map_err(|e| {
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
/// made-up issue and waits for its first turn that takes a role prompt. Gives the stage, the
/// store key and sha256 of its prompt, and the sha256 of what the agent got.
async fn plan_turn(
    cfg: &SmokeConfig,
    c: &mut Client,
    agent: &Arc<ScriptedAgent>,
    repo: &Path,
    chosen: &Chosen,
    say: &(dyn Fn(&str) + Sync),
) -> Result<(String, String, String, String), Failure> {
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
    say(&format!("run: {} started", cfg.flow));

    let deadline = tokio::time::Instant::now() + cfg.turn_wait;
    loop {
        let calls = agent.calls();
        if let Some((req, stage)) = first_prompted_turn(&calls, bug) {
            let stage_id = req.stage_id.clone().unwrap_or_default();
            let (expected, key, sha) = expected_role_prompt(chosen, stage)?;
            let received = req.role_prompt.clone().unwrap_or_default();
            let received_sha = sha256_hex(received.as_bytes());
            if received.trim().is_empty() {
                return Err(Failure::new(
                    "role_prompt.empty",
                    format!("stage {stage_id} got no role prompt"),
                ));
            }
            if received != expected {
                return Err(Failure::new(
                    "role_prompt.mismatch",
                    format!(
                        "stage {stage_id} got sha256 {received_sha}, the store's {key} renders to {}",
                        sha256_hex(expected.as_bytes())
                    ),
                ));
            }
            say(&format!(
                "turn: stage {stage_id} got {key} (store sha256 {sha}); received role prompt sha256 {received_sha} is the app's rendering of it"
            ));
            return Ok((stage_id, key, sha, received_sha));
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
fn make_repo(dir: &Path) -> Result<PathBuf, Failure> {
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
