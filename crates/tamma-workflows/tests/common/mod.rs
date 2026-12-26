//! Deterministic harness: scripted ports, a manual clock, an in-memory event log and real
//! temporary SQLite / Git state. "Restarting" reopens the same state directory.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_providers::clock::ManualClock;
use tamma_workflows::ports::{
    ChatModel, ChatReply, ChatRequest, EffectRequest, Forge, PortError, RecordingForge,
    ScriptedAgent, ScriptedChat, ScriptedImplementer, ScriptedRunner,
};
use tamma_workflows::{Faults, Ports, WorkflowEvent, Workflows, WorkflowsConfig};

/// 2026-11-28T00:00:00Z.
pub const T0: i64 = 1_795_824_000_000;

/// A local merge: a real `git merge --ff-only` into the base branch.
#[derive(Debug)]
pub struct LocalMergeForge;

impl Forge for LocalMergeForge {
    fn skip(&self, req: &EffectRequest) -> Result<Option<Value>, PortError> {
        if matches!(
            req.action_key.as_str(),
            "effect:git.push" | "effect:forge.pr.create"
        ) {
            return Ok(Some(
                json!({"mode": "local", "skipped": req.action_key, "reason": "no remote"}),
            ));
        }
        Ok(None)
    }

    fn reconcile(&self, _effect_key: &str) -> Option<Value> {
        None
    }

    fn perform(&self, req: &EffectRequest) -> Result<Value, PortError> {
        let repo = req.repo_path.as_deref().unwrap();
        let head = req.head.as_deref().unwrap();
        // Match the real forge: materialize the sealed commit on the managed branch
        // before merging so the next generation can safely retire that checkout.
        let state = repo.parent().unwrap().join("state").join("worktrees");
        let workspace = tamma_git::Workspace::open(tamma_git::WorkspaceConfig::new(state)).unwrap();
        let tree = git(repo, &["rev-parse", &format!("{head}^{{tree}}")]);
        workspace
            .materialize_commit(req.worktree_id.as_deref().unwrap(), head, &tree)
            .unwrap();
        git(repo, &["merge", "--ff-only", head]);
        Ok(json!({"mode": "local", "merged": true, "base": "main", "head": head}))
    }
}

/// Wraps [`ScriptedChat`] in the integration test harness so `visual_verify` interactive flow
/// turns get valid JSON flow instructions that click a real interactive control on the page
/// (then report `done: true, passed: true`), without consuming queued orchestrator chat replies or
/// faking passes on pages that have no interactive controls.
#[derive(Debug)]
struct FlowAwareHarnessChat {
    inner: Arc<ScriptedChat>,
}

impl FlowAwareHarnessChat {
    fn visual_flow_reply(req: &ChatRequest) -> Option<String> {
        if !req.text.starts_with("Visual flow check (turn ") {
            return None;
        }
        let state_line = req.prompt.split_once("\n\nState:\n")?.1.lines().next()?;
        let state: Value = serde_json::from_str(state_line).ok()?;
        let has_succeeded_action = state["history"].as_array().is_some_and(|turns| {
            turns.iter().any(|t| {
                t["outcomes"].as_array().is_some_and(|outcomes| {
                    outcomes.iter().any(|o| {
                        o["ok"] == true
                            && matches!(o["kind"].as_str(), Some("click" | "type" | "select"))
                    })
                })
            })
        });
        if has_succeeded_action {
            return Some(
                json!({
                    "done": true,
                    "passed": true,
                    "summary": "Clicked primary button and verified interactive flow."
                })
                .to_string(),
            );
        }
        let controls = state["page"]["controls"].as_array()?;
        let control = controls
            .iter()
            .find(|c| c["role"].as_str() == Some("button"))
            .or_else(|| {
                controls.iter().find(|c| {
                    c["ref"].as_str().is_some_and(|s| !s.is_empty())
                        || c["name"].as_str().is_some_and(|s| !s.is_empty())
                })
            })?;
        let mut action = json!({"kind": "click"});
        if let Some(r) = control["ref"].as_str().filter(|s| !s.is_empty()) {
            action["ref"] = json!(r);
        }
        if let Some(name) = control["name"].as_str().filter(|s| !s.is_empty()) {
            action["target"] = json!(name);
        }
        Some(
            json!({
                "done": false,
                "label": "click-primary-button",
                "actions": [action],
            })
            .to_string(),
        )
    }
}

impl ChatModel for FlowAwareHarnessChat {
    fn next_model(&self, req: &ChatRequest) -> Option<tamma_providers::hub::ModelPin> {
        self.inner.next_model(req)
    }

    fn forget_turn(&self, req: &ChatRequest) {
        self.inner.forget_turn(req);
    }

    fn cancel_turn(&self, req: &ChatRequest) {
        self.inner.cancel_turn(req);
    }

    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        if let Some(text) = Self::visual_flow_reply(req) {
            let instance = req
                .model
                .as_ref()
                .map_or_else(|| "scripted".to_owned(), |p| p.instance_id.clone());
            return Ok(ChatReply {
                models: Default::default(),
                text,
                tool_calls: Vec::new(),
                provider_instance_id: Some(instance),
                output_tokens: 16,
            });
        }
        self.inner.reply(req)
    }
}

/// How long [`Harness::wait_for_events`] waits for the events it needs.
#[allow(dead_code)]
pub const EVENT_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

pub struct Harness {
    pub tmp: tempfile::TempDir,
    pub base: PathBuf,
    pub agent: Arc<ScriptedAgent>,
    pub implementer: Arc<ScriptedImplementer>,
    pub runner: Arc<ScriptedRunner>,
    pub forge: Arc<RecordingForge>,
    pub chat: Arc<ScriptedChat>,
    pub clock: Arc<ManualClock>,
    pub faults: Arc<Faults>,
    pub events: Arc<Mutex<Vec<WorkflowEvent>>>,
    /// Notified each time `events` gains one (see [`Harness::wait_for_events`]).
    pub events_changed: Arc<std::sync::Condvar>,
    pub workspace: Option<Arc<tamma_git::Workspace>>,
    pub native: Option<Arc<tamma_computer_use::NativeRuntime>>,
    /// Debug and coding stage turns (`None`: implement stages keep their own loop).
    pub dev_agent: Option<Arc<tamma_workflows::devruns::stages::ScriptedDevAgent>>,
    /// A runner that replaces `runner` (test output with counts).
    pub test_runner: Option<Arc<dyn tamma_workflows::ports::CommandRunner>>,
}

impl Harness {
    pub fn new() -> Harness {
        let tmp = tempfile::tempdir().unwrap();
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        Harness {
            tmp,
            base,
            agent: ScriptedAgent::new(),
            implementer: ScriptedImplementer::new(),
            runner: ScriptedRunner::new(),
            forge: RecordingForge::new(),
            chat: ScriptedChat::new(),
            clock: Arc::new(ManualClock::new(T0)),
            faults: Faults::new(),
            events: Arc::new(Mutex::new(Vec::new())),
            events_changed: Arc::new(std::sync::Condvar::new()),
            workspace: None,
            native: None,
            dev_agent: None,
            test_runner: None,
        }
    }

    pub fn with_native(mut self, native: Arc<tamma_computer_use::NativeRuntime>) -> Self {
        self.native = Some(native);
        self
    }

    /// Adds a real daemon-managed Git workspace and a source repository.
    pub fn with_git(mut self) -> (Harness, PathBuf) {
        let repo = self.base.join("repo");
        write_template_git_repo(&repo);
        let ws = tamma_git::Workspace::open(tamma_git::WorkspaceConfig::new(
            self.base.join("state").join("worktrees"),
        ))
        .unwrap();
        self.workspace = Some(Arc::new(ws));
        (self, repo)
    }

    pub fn config(&self) -> WorkflowsConfig {
        let agent_pids = tamma_core::agent_pids::AgentPidRegistry::new();
        let mut cfg = WorkflowsConfig::new(
            self.base.join("state").join("workflows"),
            agent_pids.clone(),
        );
        cfg.state_root = Some(self.base.join("state"));
        cfg.ports = Ports {
            agent: self.agent.clone(),
            implementer: self.implementer.clone(),
            runner: self
                .test_runner
                .clone()
                .unwrap_or_else(|| self.runner.clone()),
            forge: self.forge.clone(),
            chat: Arc::new(FlowAwareHarnessChat {
                inner: self.chat.clone(),
            }),
            workspace: self.workspace.clone(),
            hub: None,
            native: self.native.clone(),
            dev_agent: self.dev_agent.clone().map(|a| {
                let a: Arc<dyn tamma_workflows::devruns::stages::DevAgent> = a;
                a
            }),
            ..Ports::with_agent_pids(agent_pids)
        };
        cfg.clock = self.clock.clone();
        cfg.faults = self.faults.clone();
        // Most tests are about what runs after requirements; tests/requirements.rs turns it on.
        cfg.requirements.gate_work = false;
        // Most tests exercise the full planning stages; tests/fast_path_brief.rs turns it on.
        cfg.fast_path = false;
        cfg
    }

    /// Opens (or reopens, simulating a daemon restart) the runtime on the same state, as a
    /// person who has finished the automation tutorial (most tests are about what runs).
    pub fn open(&self) -> Workflows {
        let wf = self.open_before_tutorial();
        self.seed_finished_tutorial();
        wf
    }

    /// Writes a finished-tutorial record straight into the database, without the events or
    /// the level change that finishing it in the app makes.
    pub fn seed_finished_tutorial(&self) {
        seed_finished_tutorial_at(&self.config().dir);
    }

    /// Opens the runtime as it is before the person has finished the automation tutorial.
    pub fn open_before_tutorial(&self) -> Workflows {
        let wf = self.open_without_confirmed_test_commands();
        // Store-less tests stand in for a person who already confirmed the test command
        // they pass; the real daemon never confirms one this way.
        wf.confirm_caller_test_commands_for_tests();
        wf
    }

    /// Opens the runtime as the daemon would without a test-command card store, before the
    /// tutorial: a test command passed by the caller is never treated as confirmed.
    pub fn open_without_confirmed_test_commands(&self) -> Workflows {
        let events = self.events.clone();
        let changed = self.events_changed.clone();
        let wf = Workflows::open(
            self.config(),
            Arc::new(move |e: &WorkflowEvent| {
                events.lock().unwrap().push(e.clone());
                changed.notify_all();
                Ok(())
            }),
        )
        .unwrap();
        wf
    }

    pub fn event_types(&self) -> Vec<String> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.event_type.clone())
            .collect()
    }

    /// Waits until the recorded events satisfy `done`; returns its value. Woken by each new
    /// event; gives up after [`EVENT_WAIT`] with the events recorded so far, so a wait that is
    /// never met fails and says where it stood instead of hanging the run.
    #[allow(dead_code)]
    pub fn wait_for_events<T>(&self, done: impl Fn(&[WorkflowEvent]) -> Option<T>) -> T {
        let give_up = std::time::Instant::now() + EVENT_WAIT;
        let mut events = self.events.lock().unwrap();
        loop {
            if let Some(found) = done(&events) {
                return found;
            }
            let left = give_up.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                let seen: Vec<String> = events
                    .iter()
                    .map(|e| match e.payload["outcome"].as_str() {
                        Some(outcome) => format!("{} ({outcome})", e.event_type),
                        None => e.event_type.clone(),
                    })
                    .collect();
                panic!("the awaited events never came within {EVENT_WAIT:?}; recorded: {seen:#?}");
            }
            events = self.events_changed.wait_timeout(events, left).unwrap().0;
        }
    }

    /// What the run's last `cloud_backoff` wait said it waits on: `(waiting_on` of the wait,
    /// `status` and `waitingOn` of the first `SUBTHREAD.STATUS.CHANGED` of `workflow_id` after
    /// it`)`.
    #[allow(dead_code)]
    pub fn cloud_backoff_wait(&self, workflow_id: &str) -> (Value, Value, Value) {
        let events = self.events.lock().unwrap();
        let of_run = |e: &&WorkflowEvent| {
            e.payload["workflow_id"] == workflow_id || e.payload["workflowId"] == workflow_id
        };
        let wait = events
            .iter()
            .rposition(|e| {
                e.event_type == "WORKFLOW.RUN.WAITING"
                    && of_run(&e)
                    && e.payload["gate"] == "cloud_backoff"
            })
            .expect("a cloud_backoff wait");
        let sub = events[wait..]
            .iter()
            .find(|e| e.event_type == "SUBTHREAD.STATUS.CHANGED" && of_run(e))
            .expect("the stage sub-thread after the cloud_backoff wait");
        (
            events[wait].payload["waiting_on"].clone(),
            sub.payload["status"].clone(),
            sub.payload["waitingOn"].clone(),
        )
    }

    pub fn events_of(&self, ty: &str) -> Vec<Value> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.event_type == ty)
            .map(|e| e.payload.clone())
            .collect()
    }
}

/// Opens the runtime like [`Workflows::open`], as a person who has finished the automation
/// tutorial.
pub fn open_after_tutorial(
    cfg: WorkflowsConfig,
    sink: tamma_workflows::EventSink,
) -> tamma_workflows::Result<Workflows> {
    let dir = cfg.dir.clone();
    let wf = Workflows::open(cfg, sink)?;
    wf.confirm_caller_test_commands_for_tests();
    seed_finished_tutorial_at(&dir);
    Ok(wf)
}

/// Writes a finished-tutorial record into the workflow database under `dir`.
pub fn seed_finished_tutorial_at(dir: &Path) {
    tamma_workflows::tutorial::testing::seed_finished(dir).unwrap();
}

pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

enum TemplateEntry {
    Dir(PathBuf),
    File {
        rel: PathBuf,
        bytes: Vec<u8>,
        #[cfg(unix)]
        mode: u32,
    },
    Symlink {
        rel: PathBuf,
        target: PathBuf,
        #[cfg(windows)]
        target_is_dir: bool,
    },
}

fn snapshot_dir_recursive(root: &Path, dir: &Path, out: &mut Vec<TemplateEntry>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let ty = entry.file_type().unwrap();
        let path = entry.path();
        let rel = path.strip_prefix(root).unwrap().to_path_buf();
        if ty.is_symlink() {
            let target = std::fs::read_link(&path).unwrap();
            #[cfg(windows)]
            let target_is_dir = std::fs::metadata(&path)
                .map(|m| m.is_dir())
                .unwrap_or(false);
            out.push(TemplateEntry::Symlink {
                rel,
                target,
                #[cfg(windows)]
                target_is_dir,
            });
        } else if ty.is_dir() {
            out.push(TemplateEntry::Dir(rel));
            snapshot_dir_recursive(root, &path, out);
        } else {
            // Git can remove transient files (locks, temp objects) after it exits; a file that
            // vanished between listing and reading is not part of the template.
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => panic!("read template file {}: {e}", path.display()),
            };
            #[cfg(unix)]
            let mode = {
                use std::os::unix::fs::PermissionsExt;
                match std::fs::metadata(&path) {
                    Ok(meta) => meta.permissions().mode() & 0o7777,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => panic!("stat template file {}: {e}", path.display()),
                }
            };
            out.push(TemplateEntry::File {
                rel,
                bytes,
                #[cfg(unix)]
                mode,
            });
        }
    }
}

/// Builds a single 1-commit `main` repository once per test binary, snapshots its contents
/// (preserving symlinks without dereferencing) in memory, and drops the temporary directory
/// immediately so zero template directories leak on disk.
fn template_git_entries() -> &'static [TemplateEntry] {
    static TEMPLATE: std::sync::OnceLock<Vec<TemplateEntry>> = std::sync::OnceLock::new();
    TEMPLATE.get_or_init(|| {
        let root = tempfile::TempDir::new().unwrap();
        let repo = root.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        // Files keep the bytes the test wrote, whatever the machine's core.autocrlf.
        git(&repo, &["config", "core.autocrlf", "false"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "user.email", "test@example.invalid"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        // No background gc or maintenance may rewrite .git while it is being snapshotted.
        git(&repo, &["config", "gc.auto", "0"]);
        git(&repo, &["config", "maintenance.auto", "false"]);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "--no-verify", "-m", "init"]);
        let mut entries = Vec::new();
        snapshot_dir_recursive(&repo, &repo, &mut entries);
        entries
    })
}

fn write_template_git_repo(dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in template_git_entries() {
        match entry {
            TemplateEntry::Dir(rel) => {
                std::fs::create_dir_all(dst.join(rel)).unwrap();
            }
            TemplateEntry::File {
                rel,
                bytes,
                #[cfg(unix)]
                mode,
            } => {
                let path = dst.join(rel);
                std::fs::write(&path, bytes).unwrap();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(*mode))
                        .unwrap();
                }
            }
            TemplateEntry::Symlink {
                rel,
                target,
                #[cfg(windows)]
                target_is_dir,
            } => {
                let path = dst.join(rel);
                #[cfg(unix)]
                std::os::unix::fs::symlink(target, &path).unwrap();
                #[cfg(windows)]
                if *target_is_dir {
                    std::os::windows::fs::symlink_dir(target, &path).unwrap();
                } else {
                    std::os::windows::fs::symlink_file(target, &path).unwrap();
                }
            }
        }
    }
}

/// The first pending task of a workflow.
pub fn pending_task(wf: &Workflows, workflow_id: &str) -> Value {
    let inbox = wf.task_inbox(json!({"workflow_id": workflow_id})).unwrap();
    inbox["tasks"][0].clone()
}

pub fn respond(wf: &Workflows, task: &Value, response: &str, extra: Value) -> Value {
    let mut p = json!({
        "task_id": task["task_id"],
        "expected_revision": task["revision"],
        "command_id": format!("cmd-{}-{response}", task["task_id"].as_str().unwrap()),
        "response": response,
    });
    if let (Some(o), Value::Object(e)) = (p.as_object_mut(), extra) {
        o.extend(e);
    }
    wf.task_respond(p, "local:test").unwrap()
}

pub fn status(wf: &Workflows, id: &str) -> Value {
    wf.workflow_status(json!({"workflow_id": id})).unwrap()
}

/// A run that went through all its stages ends `completed` only when its completion check
/// verified it all done (or it has nothing to check); otherwise it is held as not done:
/// `escalated`, waiting for the person, and its escalation says "Not done: …".
#[allow(dead_code)]
pub fn assert_ended(run: &Value) {
    let verdict = &run["completion_check"]["verdict"];
    if verdict.is_null() || verdict == "all_done" {
        assert_eq!(run["status"], "completed", "{run}");
    } else {
        assert_eq!(run["status"], "escalated", "{run}");
        assert_eq!(run["escalation"]["code"], "not_done", "{run}");
        assert!(
            run["escalation"]["message"]
                .as_str()
                .is_some_and(|m| m.starts_with("Not done: ")),
            "{run}"
        );
    }
}

/// Drives a run and checks it ended (see [`assert_ended`]); returns its status.
#[allow(dead_code)]
pub fn drive_to_end(wf: &Workflows, id: &str) -> Value {
    let driven = wf.drive(id).unwrap();
    let run = status(wf, id);
    assert_eq!(run["status"], driven.as_str(), "{run}");
    assert_ended(&run);
    run
}

impl Harness {
    pub fn clock_now(&self) -> i64 {
        use tamma_providers::clock::Clock;
        self.clock.now_ms()
    }
}

/// A complete design brief grounded in the `ux_designer` fixture project (`src/theme.css` and
/// `src/FixtureButton.svelte`).
pub fn design_brief() -> Value {
    let states = || {
        json!({
            "empty": {"description": "Show the saved-preferences explanation and one clear action."},
            "loading": {"description": "Keep the layout stable with labelled loading rows."},
            "error": {"description": "Show an inline error and a keyboard-focusable retry action."},
            "longContent": {"description": "Wrap labels and keep actions reachable without horizontal scrolling."},
            "rtl": {"description": "Mirror the layout while preserving the reading and focus order."}
        })
    };
    json!({
        "screens": [{
            "id": "settings",
            "name": "Preferences",
            "purpose": "Review and save project preferences.",
            "layout": "A single settings column with section headings and a sticky save row.",
            "components": ["FixtureButton"],
            "copy": "Preferences, Save changes, Changes saved, Try again.",
            "states": states(),
            "accessibility": "The heading receives focus on entry; every control has a visible focus indicator."
        }],
        "flows": [{
            "id": "save",
            "name": "Save preferences",
            "steps": [{"screenId": "settings", "action": "Change a preference and activate Save changes."}]
        }],
        "designSystem": {
            "summary": "Reuse the fixture accent and the existing compact button treatment.",
            "sourceFiles": ["src/theme.css", "src/FixtureButton.svelte"],
            "tokens": [{"name": "--fixture-accent", "value": "#315b7d"}],
            "components": ["FixtureButton"]
        },
        "accessibility": {
            "contrast": "Text and controls meet WCAG AA contrast in every state.",
            "focusOrder": "Focus follows the heading, fields, save action, then status message.",
            "keyboard": "Tab and Shift+Tab traverse controls; Enter and Space activate buttons."
        },
        "responsive": {
            "breakpoints": [{
                "name": "compact",
                "range": "below 720px",
                "layout": "Use one column and full-width actions without truncating copy."
            }]
        },
        "avoid": [
            "Do not introduce purple gradients.",
            "Do not use emoji as interface icons.",
            "Do not add a centred marketing hero."
        ],
        "checkableItems": [
            {"id": "check-token", "section": "design_system", "expectation": "The accent resolves to the fixture token value #315b7d."},
            {"id": "check-layout", "section": "layout", "screenId": "settings", "expectation": "The settings column and sticky save row match the brief."},
            {"id": "check-empty", "section": "empty", "screenId": "settings", "expectation": "The empty explanation and action are visible."},
            {"id": "check-loading", "section": "loading", "screenId": "settings", "expectation": "Loading rows preserve the layout."},
            {"id": "check-error", "section": "error", "screenId": "settings", "expectation": "The inline error exposes a focusable retry action."},
            {"id": "check-long", "section": "long_content", "screenId": "settings", "expectation": "Long copy wraps without horizontal scrolling."},
            {"id": "check-rtl", "section": "rtl", "screenId": "settings", "expectation": "RTL mirrors layout without reversing focus order."},
            {"id": "check-copy", "section": "copy", "screenId": "settings", "expectation": "The specified labels and feedback copy appear verbatim."},
            {"id": "check-a11y", "section": "accessibility", "screenId": "settings", "expectation": "AA contrast, focus order and keyboard activation are observable."},
            {"id": "check-responsive", "section": "responsive", "screenId": "settings", "expectation": "Below 720px the compact layout uses full-width actions."}
        ]
    })
}

/// A complete design brief for an interface project that has no design system yet: it cites
/// the package manifest and proposes every component as new, with a reason.
pub fn new_project_design_brief() -> Value {
    let mut brief = design_brief();
    brief["designSystem"] = json!({
        "summary": "The project has no styles or components yet, so the brief starts a small, plain system.",
        "sourceFiles": ["package.json"],
        "tokens": [],
        "components": []
    });
    brief["screens"][0]["components"] = json!([{
        "name": "SettingsPanel",
        "new": true,
        "reason": "The project has no reusable components yet."
    }]);
    brief["checkableItems"][0]["expectation"] =
        json!("Colours and spacing are consistent across the settings screen.");
    brief
}

/// A provider hub on one scripted account (`a`, model `m`) ranked for the planner and
/// implementer routing roles, and the provider events it records.
pub fn scripted_hub(
    dir: &Path,
) -> (
    Arc<tamma_providers::ProviderHub>,
    Arc<Mutex<Vec<tamma_providers::ProviderEvent>>>,
) {
    let (hub, events, _) = scripted_hub_with_factory(dir);
    (hub, events)
}

/// [`scripted_hub`], with the scripted factory behind account `a` (to script its turns).
#[allow(dead_code)]
pub fn scripted_hub_with_factory(
    dir: &Path,
) -> (
    Arc<tamma_providers::ProviderHub>,
    Arc<Mutex<Vec<tamma_providers::ProviderEvent>>>,
    Arc<tamma_providers::drivers::ScriptedFactory>,
) {
    let events: Arc<Mutex<Vec<tamma_providers::ProviderEvent>>> = Arc::default();
    let sink = events.clone();
    let factory = tamma_providers::drivers::ScriptedFactory::new();
    let mut config = tamma_providers::HubConfig::new(dir.join("providers"));
    config.factory = factory.clone();
    config.clock = Arc::new(tamma_providers::clock::SystemClock);
    config.ambient =
        tamma_providers::AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]);
    let hub = Arc::new(
        tamma_providers::ProviderHub::open(
            config,
            Arc::new(move |e| sink.lock().unwrap().push(e)),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
        serde_json::from_value(v).unwrap()
    }
    hub.register(spec(json!({
        "instance_id": "a", "driver": "claude", "account": "a@example.com",
        "account_home": "isolated", "display_name": "Tool", "models": ["m"],
    })))
    .unwrap();
    for role in ["planner", "implementer"] {
        hub.set_chain(spec(json!({"chain": {
            "id": role, "scope": {"role": role},
            "entries": [{"instance_id": "a", "model": "m"}],
        }})))
        .unwrap();
    }
    (hub, events, factory)
}

/// The roles and steps the hub recorded turns for, in order.
pub fn recorded_roles(
    events: &Mutex<Vec<tamma_providers::ProviderEvent>>,
) -> Vec<(String, String)> {
    events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e.event_type == tamma_providers::events::TURN_USAGE_RECORDED)
        .map(|e| {
            let s = |k: &str| e.payload[k].as_str().unwrap_or_default().to_owned();
            (s("role"), s("step_id"))
        })
        .collect()
}

/// A made-up flow that finds, records and reports repositories.
#[allow(dead_code)]
pub const SAMPLE_SCAN: &str = "sample.repos.scan";

/// The sample flows' folder, and `more` (`(id, definition)`), loaded as the host provides them.
#[allow(dead_code)]
pub fn sample_flows(more: &[(&str, &Value)]) -> tamma_workflows::shared_flows::Loaded {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample-flows");
    let mut flows = tamma_workflows::shared_flows::load_dir(&dir);
    for (id, def) in more {
        let one = tamma_workflows::shared_flows::load(&[(*id, &def.to_string())]);
        assert!(one.broken.is_empty(), "{:?}", one.broken);
        flows.flows.extend(one.flows);
    }
    flows
}

/// A made-up stop flow (the app ships no definition).
#[allow(dead_code)]
pub fn sample_stop() -> Value {
    json!({
        "id": tamma_workflows::processes::STOP_FLOW,
        "version": "1.0.0",
        "requires": {"engine": ">=2"},
        "title": "Sample stop",
        "description": "A sample flow for tests.",
        "triggers": {"run-ended": {}, "person-request": {}, "load-leftovers": {}},
        "stages": [
            {"kind": "action", "stage_id": "a", "action": "processes.list",
             "params": {"kinds": ["preview", "browser", "test_runner"], "max_processes": 7,
                        "kept_by_thread": ["preview"]}},
            {"kind": "action", "stage_id": "b", "action": "processes.stop",
             "params": {"grace_ms": 300, "kill_after_grace": true, "kill_confirm_ms": 400,
                        "unverifiable_max_age_ms": 7_200_000, "max_passes": 2,
                        "total_wait_ms": 9_000}},
            {"kind": "action", "stage_id": "c", "action": "processes.report", "params": {}}
        ]
    })
}

/// A made-up load check (the app ships no definition). Its steps are named as their actions'
/// last part.
#[allow(dead_code)]
pub fn sample_check() -> Value {
    json!({
        "id": tamma_workflows::machine::CHECK_FLOW,
        "version": "1.0.0",
        "requires": {"engine": ">=2", "flows": {tamma_workflows::processes::STOP_FLOW: "^1.0"}},
        "title": "Sample load check",
        "description": "A sample flow for tests.",
        "triggers": {"person-request": {}, "project-opened": {}, "status-request": {}},
        "stages": [
            {"kind": "action", "stage_id": "read", "action": "load.read",
             "params": {"top_processes": 6, "volumes": ["tamma_home", "project"],
                        "read_timeout_ms": 1_500, "cpu_window_ms": 60_000}},
            {"kind": "action", "stage_id": "judge", "action": "load.judge",
             "params": {
                "max_load_per_cpu": 2.5, "max_cpu_percent": 90, "min_free_memory_mb": 700, "min_free_disk_mb": 1_500,
                "max_heavy_steps": 5,
                "heavy": {"test_run": {"max": 4}, "build": {"max": 3},
                          "mutation_run": {"max": 2}, "browser": {"max": 3}},
                "checks": {"tests": "test_run", "lint": "test_run"},
                "queue_wait_ms": 90_000, "recheck_ms": 3_000,
                "on_unknown": {"cpu": "proceed", "memory": "proceed", "disk": "proceed"},
                "on_timeout": {"cpu": "proceed", "memory": "proceed", "disk": "fail",
                               "heavy_steps": "proceed"}}},
            {"kind": "action", "stage_id": "leftovers", "action": "load.leftovers",
             "params": {"flow": tamma_workflows::processes::STOP_FLOW,
                        "stop_on": ["person-request", "heavy-hold"]}},
            {"kind": "action", "stage_id": "report", "action": "load.report", "params": {}}
        ]
    })
}

/// A machine the load gate reads as calm, with room on every volume it asks for.
#[derive(Debug)]
pub struct CalmMachine;

impl tamma_workflows::machine::LoadSource for CalmMachine {
    fn read(
        &self,
        volumes: &[(tamma_workflows::machine::VolumeRole, PathBuf)],
        _processes: tamma_workflows::machine::ProcessAsk,
    ) -> tamma_workflows::machine::LoadReading {
        const MB: u64 = 1024 * 1024;
        tamma_workflows::machine::LoadReading {
            cpus: 8,
            cpu_share: Ok(10.0),
            load_1m: Ok(1.0),
            memory: Ok(tamma_workflows::machine::Memory {
                total_bytes: 16_384 * MB,
                available_bytes: 8_192 * MB,
            }),
            volumes: volumes
                .iter()
                .map(|(role, _)| {
                    (
                        *role,
                        Ok(tamma_workflows::machine::VolumeFree {
                            free_bytes: 100_000 * MB,
                            total_bytes: 500_000 * MB,
                        }),
                    )
                })
                .collect(),
            busiest: Ok(Vec::new()),
        }
    }
}

/// A calm machine that closes the load gate, as a shutdown does, while the gate reads it for
/// the `at`th heavy step (counted from 1): that step and every one after it are turned away.
pub struct ClosingMachine {
    reads: std::sync::atomic::AtomicUsize,
    at: usize,
    wf: Mutex<Option<Workflows>>,
}

impl std::fmt::Debug for ClosingMachine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClosingMachine")
            .field("at", &self.at)
            .finish()
    }
}

impl ClosingMachine {
    /// Installs it as `wf`'s load gate.
    pub fn install(wf: &Workflows, at: usize) -> Arc<ClosingMachine> {
        let machine = Arc::new(ClosingMachine {
            reads: std::sync::atomic::AtomicUsize::new(0),
            at,
            wf: Mutex::new(Some(wf.clone())),
        });
        wf.set_load_gate(machine.clone());
        machine
    }

    /// Lets go of the workflows it would close (they hold it as their gate's source: kept,
    /// the two would never be dropped, nor their database and folder).
    pub fn disarm(&self) {
        self.wf.lock().unwrap().take();
    }

    /// How many heavy steps the gate read for.
    pub fn reads(&self) -> usize {
        self.reads.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl tamma_workflows::machine::LoadSource for ClosingMachine {
    fn read(
        &self,
        volumes: &[(tamma_workflows::machine::VolumeRole, PathBuf)],
        processes: tamma_workflows::machine::ProcessAsk,
    ) -> tamma_workflows::machine::LoadReading {
        let n = self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        if n == self.at {
            if let Some(wf) = self.wf.lock().unwrap().take() {
                wf.close_load_gate();
            }
        }
        tamma_workflows::machine::LoadSource::read(&CalmMachine, volumes, processes)
    }
}

/// The prompt store while it downloads, answering as the daemon's resolver does for a stage: a
/// lookup of a role+action waits (`PROMPT.DOWNLOADING`, with the store keys it waits for) while
/// the action's prompt or its role's `_system` prompt may still come (no index yet, or listed
/// and not downloaded); then it answers `ROLE PROMPT <role>/<action>`. One the index stopped
/// listing, or any still missing once no store answers, is `PROMPT.NOT_FOUND`. The index, once
/// here, is as the live one gives it (`seq` 96, 403 entries listed, keys `<wire role>/<action>`).
#[derive(Clone, Default)]
pub struct DownloadingStore {
    state: Arc<Mutex<StoreState>>,
}

#[derive(Default)]
struct StoreState {
    no_index: bool,
    off: bool,
    downloading: std::collections::BTreeSet<String>,
    unlisted: std::collections::BTreeSet<String>,
}

impl DownloadingStore {
    /// Installs the store on `wf`, its index here, with `keys` still downloading.
    pub fn install(wf: &Workflows, keys: &[&str]) -> DownloadingStore {
        Self::installed(wf, keys, false)
    }

    /// Installs the store on `wf` before its index came; `keys` are what the index will list
    /// as still downloading when it comes.
    pub fn install_without_index(wf: &Workflows, keys: &[&str]) -> DownloadingStore {
        Self::installed(wf, keys, true)
    }

    fn installed(wf: &Workflows, keys: &[&str], no_index: bool) -> DownloadingStore {
        let store = DownloadingStore::default();
        {
            let mut state = store.state.lock().unwrap();
            state.no_index = no_index;
            state
                .downloading
                .extend(keys.iter().map(|k| (*k).to_owned()));
        }
        let source = store.clone();
        wf.set_role_prompts(Arc::new(move |_, role, action| {
            source.resolve(role, action)
        }));
        wf.set_store_prompts(store.loaded());
        store
    }

    /// As the threads resolver answers a stage: it waits while the action's prompt or the
    /// role's general one (`_system`) may still come; then the action's answers, else the
    /// role's general one, else `PROMPT.NOT_FOUND`.
    pub fn resolve(&self, role: &str, action: &str) -> tamma_workflows::Result<String> {
        let state = self.state.lock().unwrap();
        let needed = [format!("{role}/{action}"), format!("{role}/_system")];
        let coming = |k: &String| !state.off && (state.no_index || state.downloading.contains(k));
        let here = |k: &String| {
            !state.no_index && !state.downloading.contains(k) && !state.unlisted.contains(k)
        };
        let keys: Vec<String> = needed.iter().filter(|k| coming(k)).cloned().collect();
        if !keys.is_empty() {
            return Err(tamma_workflows::WorkflowError::new(
                tamma_core::ErrorCode::Conflict,
                format!("the prompt for role `{role}` action `{action}` is still downloading"),
            )
            .with_data(json!({"code": "PROMPT.DOWNLOADING", "keys": keys})));
        }
        match needed.iter().find(|k| here(k)) {
            Some(k) => Ok(format!("ROLE PROMPT {k}")),
            None => Err(tamma_workflows::WorkflowError::coded(
                tamma_core::ErrorCode::Internal,
                "PROMPT.NOT_FOUND",
                format!("no prompt for role `{role}` action `{action}`"),
            )),
        }
    }

    /// What the daemon publishes: the index's prompts, `downloading` still to come.
    pub fn loaded(&self) -> tamma_workflows::flow_store::LoadedPrompts {
        let state = self.state.lock().unwrap();
        tamma_workflows::flow_store::LoadedPrompts {
            downloading: if state.no_index {
                Default::default()
            } else {
                state.downloading.clone()
            },
            no_index: state.no_index,
            seq: (!state.no_index).then_some(96),
            listed: if state.no_index { 0 } else { 403 },
            store_off: state.off,
            ..Default::default()
        }
    }

    /// The index came, listing what is still downloading.
    pub fn index_came(&self, wf: &Workflows) {
        self.state.lock().unwrap().no_index = false;
        wf.set_store_prompts(self.loaded());
    }

    /// `keys` came: the daemon publishes the store's prompts again, as after each file.
    pub fn arrive(&self, wf: &Workflows, keys: &[&str]) {
        {
            let mut state = self.state.lock().unwrap();
            for k in keys {
                state.downloading.remove(*k);
            }
        }
        wf.set_store_prompts(self.loaded());
    }

    /// A new index lists `keys` again, with new files still to come.
    pub fn relist(&self, wf: &Workflows, keys: &[&str]) {
        {
            let mut state = self.state.lock().unwrap();
            state
                .downloading
                .extend(keys.iter().map(|k| (*k).to_owned()));
        }
        wf.set_store_prompts(self.loaded());
    }

    /// A new index no longer lists `keys`: they will not come.
    pub fn unlist(&self, wf: &Workflows, keys: &[&str]) {
        {
            let mut state = self.state.lock().unwrap();
            for k in keys {
                state.downloading.remove(*k);
                state.unlisted.insert((*k).to_owned());
            }
        }
        wf.set_store_prompts(self.loaded());
    }

    /// No store answers on this computer any more, as the daemon says when it has none.
    pub fn turn_off(&self, wf: &Workflows) {
        self.state.lock().unwrap().off = true;
        wf.set_prompt_store_off();
    }
}

/// Records each background drive asked for, as the daemon's kicker would start it.
pub fn record_kicks(wf: &Workflows) -> Arc<Mutex<Vec<String>>> {
    let kicks: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = kicks.clone();
    wf.set_kicker(Arc::new(move |id: String| log.lock().unwrap().push(id)));
    kicks
}

/// Drives each run a background drive was asked for, as the daemon's kicker does, until none is
/// asked for any more. The ids driven, in order.
pub fn drive_kicked(wf: &Workflows, kicks: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    let mut driven = Vec::new();
    loop {
        let next: Vec<String> = std::mem::take(&mut *kicks.lock().unwrap());
        if next.is_empty() {
            return driven;
        }
        for id in next {
            let _ = wf.drive(&id);
            driven.push(id);
        }
    }
}

/// The chat lines said while runs waited for prompts, as `(kind, text)`.
pub fn prompt_lines(h: &Harness) -> Vec<(String, String)> {
    h.events_of("ORC.MESSAGE.APPENDED")
        .into_iter()
        .filter(|p| {
            p["kind"]
                .as_str()
                .is_some_and(|k| k.starts_with("prompts."))
        })
        .map(|p| {
            (
                p["kind"].as_str().unwrap().to_owned(),
                p["text"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}
