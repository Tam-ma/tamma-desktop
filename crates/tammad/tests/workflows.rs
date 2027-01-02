//! Epic D4 end-to-end daemon tests over JSON-RPC: documents, lifecycle bookmarks, the ADL
//! catalog, the resident orchestrator, autonomy governance / Task View and schedules.
//!
//! Deterministic: scripted agents, implementers, test runners, forges and chat models; a real
//! store, real SQLite workflow state and real system Git; no network or provider accounts.
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::HashMap;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use serde_json::{json, Value};
use tamma_providers::clock::ManualClock;
use tamma_workflows::documents::examples::{invalid_example, valid_example};
use tamma_workflows::documents::DocumentTypeKey;
use tamma_workflows::ports::{
    ImplementPhase, RecordingForge, ScriptedAgent, ScriptedChat, ScriptedImplementer,
    ScriptedRunner,
};
use tamma_workflows::{Faults, Ports};
use tammad::{Client, RunningDaemon};

struct Fx {
    home: Home,
    agent: Arc<ScriptedAgent>,
    implementer: Arc<ScriptedImplementer>,
    runner: Arc<ScriptedRunner>,
    forge: Arc<RecordingForge>,
    chat: Arc<ScriptedChat>,
    faults: Arc<Faults>,
    clock: Arc<ManualClock>,
}

impl Fx {
    fn new() -> Fx {
        Fx::with_home(Home::new())
    }

    /// A person who has not finished the automation tutorial yet.
    fn before_tutorial() -> Fx {
        Fx::with_home(Home::before_tutorial())
    }

    fn with_home(home: Home) -> Fx {
        Fx {
            home,
            agent: ScriptedAgent::new(),
            implementer: ScriptedImplementer::new(),
            runner: ScriptedRunner::new(),
            forge: RecordingForge::new(),
            chat: ScriptedChat::new(),
            faults: Faults::new(),
            clock: Arc::new(ManualClock::new(1_795_824_000_000)),
        }
    }

    async fn start(&self) -> RunningDaemon {
        self.start_with_runner(self.runner.clone()).await
    }

    async fn start_with_runner(
        &self,
        runner: Arc<dyn tamma_workflows::ports::CommandRunner>,
    ) -> RunningDaemon {
        self.start_with(runner, self.chat.clone()).await
    }

    async fn start_with(
        &self,
        runner: Arc<dyn tamma_workflows::ports::CommandRunner>,
        chat: Arc<dyn tamma_workflows::ports::ChatModel>,
    ) -> RunningDaemon {
        let mut config = self.home.config();
        config.workflows.ports = Ports {
            agent: self.agent.clone(),
            implementer: self.implementer.clone(),
            runner,
            forge: self.forge.clone(),
            chat,
            workspace: None,
            hub: None,
            ..Ports::with_agent_pids(tamma_core::agent_pids::AgentPidRegistry::new())
        };
        config.workflow_ports_injected = true;
        config.workflows.faults = self.faults.clone();
        config.workflows.clock = self.clock.clone();
        config.schedule_tick = None;
        tammad::start(config).await.unwrap()
    }
}

async fn call(c: &mut Client, method: &str, params: Value) -> Value {
    c.call(method, params)
        .await
        .unwrap_or_else(|e| panic!("{method} failed: {e:?}"))
}

async fn call_err(c: &mut Client, method: &str, params: Value) -> tammad::ipc::rpc::RpcError {
    c.call(method, params)
        .await
        .unwrap_err()
        .rpc()
        .cloned()
        .unwrap_or_else(|| panic!("{method}: not an RPC error"))
}

fn stable(e: &tammad::ipc::rpc::RpcError) -> Option<&str> {
    e.data.as_ref()?.get("code")?.as_str()
}

/// Polls until the workflow leaves `running` (background recovery / drives).
async fn settle(c: &mut Client, id: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let s = call(c, "workflow.status", json!({"workflow_id": id})).await;
        if s["status"] != "running" || Instant::now() > deadline {
            return s;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn first_task(c: &mut Client, id: &str) -> Value {
    let inbox = call(c, "task.inbox", json!({"workflow_id": id})).await;
    // The not-done question a finished run may open waits for the person.
    inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["subject"]["kind"] != "not_done")
        .cloned()
        .unwrap_or(Value::Null)
}

async fn store_types(c: &mut Client) -> Vec<String> {
    let mut out = Vec::new();
    let mut after = json!("0");
    loop {
        let page = call(
            c,
            "events.replay",
            json!({"after_seq": after, "limit": 128}),
        )
        .await;
        for e in page["events"].as_array().unwrap() {
            out.push(e["type"].as_str().unwrap().to_owned());
        }
        if page["has_more"] != true {
            return out;
        }
        after = page["next_after_seq"].clone();
    }
}

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[tokio::test]
async fn ac1_seventeen_document_contracts_persist_across_restart() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    let features = &c.ack.as_ref().unwrap().capabilities.features;
    assert!(features.iter().any(|f| f == "workflows"), "{features:?}");
    for key in DocumentTypeKey::ALL {
        let ok = call(
            &mut c,
            "document.validate",
            json!({"document_type": key.wire(), "body": valid_example(*key)}),
        )
        .await;
        assert_eq!(ok["ok"], true, "{key}");
        let (bad, code) = invalid_example(*key);
        let report = call(
            &mut c,
            "document.validate",
            json!({"document_type": key.wire(), "body": bad}),
        )
        .await;
        assert!(
            report["violations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["code"] == code),
            "{key}"
        );
        call(&mut c, "document.register", json!({"document_type": key.wire(), "body": valid_example(*key), "issue_id": "ISSUE-1"})).await;
    }
    let err = call_err(
        &mut c,
        "document.register",
        json!({"document_type": "plan", "body": {}}),
    )
    .await;
    assert_eq!(stable(&err), Some("DOCUMENT.VALIDATE.FAILED"));
    daemon.shutdown().await;

    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    let list = call(
        &mut c,
        "document.list",
        json!({"issue_id": "ISSUE-1", "limit": 100}),
    )
    .await;
    assert_eq!(
        list["documents"].as_array().unwrap().len(),
        tamma_workflows::documents::DOCUMENT_TYPE_COUNT,
        "documents survive restart"
    );
    let types = store_types(&mut c).await;
    assert_eq!(
        types
            .iter()
            .filter(|t| *t == "DOCUMENT.REGISTER.RECORDED")
            .count(),
        tamma_workflows::documents::DOCUMENT_TYPE_COUNT,
        "events reached the store"
    );
    daemon.shutdown().await;
}

#[tokio::test]
async fn ac2_fault_injected_bookmark_resume_after_restart() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    // Dial 40 < doc.accept.plan (45) so recovery routes plan acceptance to a human gate.
    call(&mut c, "governance.dial.set", json!({"value": 40})).await;
    fx.faults.arm("lifecycle.accept.after_open", 1);
    // The acceptance gate opens either inside `workflow.start` (the call fails with the injected
    // fault) or on the background drive after it returns; both are valid. Wait until the fault
    // has actually fired before "crashing" the daemon.
    match c
        .call(
            "workflow.start",
            json!({"definition_id": "adl.plan", "issue_id": "ISSUE-2", "project_id": "proj"}),
        )
        .await
    {
        Ok(_) => {}
        Err(e) => {
            let rpc = e.rpc().cloned().expect("workflow.start: not an RPC error");
            assert_eq!(stable(&rpc), Some("FAULT.INJECTED"));
        }
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while fx.faults.remaining("lifecycle.accept.after_open") > 0 {
        assert!(Instant::now() < deadline, "acceptance fault never fired");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let id = call(&mut c, "workflow.list", json!({})).await["workflows"][0]["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    daemon.shutdown().await;

    // Restart: recovery redelivers the unrouted acceptance gate and resumes the workflow.
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    let task = loop {
        let t = first_task(&mut c, &id).await;
        if !t.is_null() || Instant::now() > deadline {
            break t;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(task["kind"], "acceptance", "{task}");
    let r = call(&mut c, "task.respond", json!({"task_id": task["task_id"], "expected_revision": task["revision"], "command_id": "accept-1", "response": "accept"})).await;
    let run = common::assert_run_ended(&mut c, &r["workflow"]["workflow_id"]).await;
    let bms = call(
        &mut c,
        "workflow.bookmarks",
        json!({"workflow_id": id, "open_only": true}),
    )
    .await;
    // Only the not-done question stays open, when the run's own checks failed.
    let open: Vec<&Value> = bms["bookmarks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| &b["bookmark_id"])
        .collect();
    let held = &run["escalation"]["user_escalation_bookmark"];
    assert_eq!(
        open,
        held.as_str().map(|_| vec![held]).unwrap_or_default(),
        "{bms}"
    );
    let mut ops = HashMap::new();
    for call in fx.agent.calls() {
        *ops.entry(call.op_id).or_insert(0) += 1;
    }
    assert!(
        ops.values().all(|n| *n == 1),
        "no provider turn was repeated: {ops:?}"
    );
    // The crash came before routing, so the project's Tamma agent first exists in this boot,
    // when recovery routes the redelivered gate.
    let orc = call(&mut c, "orc.status", json!({"project_id": "proj"})).await;
    assert!(orc["orc_id"].is_string(), "{orc}");
    assert_eq!(orc["boots"], 1, "{orc}");
    assert!(orc["channels"]["agent"].as_i64().unwrap_or(0) >= 2, "{orc}");
    daemon.shutdown().await;
}

#[tokio::test]
async fn ac3_adl_dry_run_and_isolated_worktree_cycle() {
    let fx = Fx::new();
    let repo = fx.home.dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    std::fs::write(repo.join("README.md"), "hi\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "init"]);
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    call(&mut c, "governance.dial.set", json!({"value": 100})).await;
    confirm_test_command(&mut c, &repo, &["make", "test"]).await;
    let base = json!({"definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-3", "project_id": "proj", "repo_path": repo.to_string_lossy(), "test_command": ["make", "test"], "title": "Greeting"});

    let mut dry = base.clone();
    dry["dry_run"] = json!(true);
    let s = call(&mut c, "workflow.start", dry).await;
    assert_eq!(s["status"], "dry_run_completed", "{s}");
    assert!(fx.forge.performed().is_empty() && fx.implementer.calls().is_empty());

    fx.implementer.on(
        ImplementPhase::Green,
        &[("src/greet.rs", "pub fn greet() {}\n")],
    );
    fx.runner.outcomes(&[false, true]);
    let s = call(&mut c, "workflow.start", base).await;
    common::assert_ended(&s);
    let performed: Vec<String> = fx
        .forge
        .performed()
        .into_iter()
        .map(|(r, _)| r.action_key)
        .collect();
    assert_eq!(
        performed,
        [
            "effect:git.push",
            "effect:forge.pr.create",
            "effect:forge.pr.merge"
        ]
    );
    let wt_root = tamma_core::paths::canonicalize(fx.home.root.path()).unwrap();
    let worktrees = call(&mut c, "worktree.list", json!({})).await;
    let wt = &worktrees["worktrees"][0];
    assert!(
        std::path::Path::new(wt["worktree_path"].as_str().unwrap()).starts_with(&wt_root),
        "{wt}"
    );
    assert_eq!(
        git(&repo, &["status", "--porcelain"]),
        "",
        "source checkout untouched"
    );
    let types = store_types(&mut c).await;
    for ty in [
        "WORKFLOW.RUN.STARTED",
        "WORKFLOW.WORKTREE.CREATED",
        "WORKFLOW.EFFECT.COMPLETED",
        "SUBTHREAD.SPAWN.RECORDED",
        "WORKFLOW.RUN.COMPLETED",
    ] {
        assert!(types.iter().any(|t| t == ty), "{ty} not in store");
    }
    daemon.shutdown().await;
}

/// v0.1.42 benchmark, end to end through the daemon's own config store: the project had
/// confirmed `npm run test` before the card offered lint, and its runs showed "Lint passes:
/// Not configured". A run with no lint command now gets the card for lint only; what the
/// person confirms is stored with the digest of what it runs, the run lints with it, the next
/// run is not asked, and once the lint script changes the project is asked again.
#[tokio::test]
async fn a_project_with_a_confirmed_test_command_is_asked_for_lint_and_lints_with_it() {
    let fx = Fx::new();
    let repo = fx.home.dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    let scripts = |lint: &str| {
        std::fs::write(
            repo.join("package.json"),
            json!({"scripts": {"test": "node --test", "lint": lint}}).to_string(),
        )
        .unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "--no-verify", "-m", "scripts"]);
    };
    scripts("node scripts/lint.mjs");
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    call(&mut c, "governance.dial.set", json!({"value": 100})).await;
    let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
    confirm_test_command(&mut c, &repo, &[npm, "run", "test"]).await;
    let lint = json!([npm, "run", "lint"]);
    let lint_cards = |inbox: Value| -> Vec<Value> {
        inbox["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["kind"] == "test_command" && t["state"] == "pending")
            .cloned()
            .collect()
    };
    let start = |issue: &str| {
        json!({"definition_id": "adl.issue-to-pr", "issue_id": issue, "project_id": "proj",
               "repo_path": repo.to_string_lossy(), "title": "Greeting"})
    };

    fx.implementer.on(
        ImplementPhase::Green,
        &[("src/greet.rs", "pub fn greet() {}\n")],
    );
    let s = call(&mut c, "workflow.start", start("ISSUE-1")).await;
    let id = s["workflow_id"].as_str().unwrap().to_owned();
    assert_eq!(settle(&mut c, &id).await["status"], "waiting", "{s}");
    let cards = lint_cards(call(&mut c, "task.inbox", json!({})).await);
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert_eq!(cards[0]["subject"]["lint_only"], true);
    assert_eq!(cards[0]["subject"]["lint_candidates"], json!([lint]));
    call(
        &mut c,
        "task.respond",
        json!({"task_id": cards[0]["task_id"], "expected_revision": cards[0]["revision"],
               "command_id": tamma_core::CommandId::generate().to_string(),
               "response": "accept", "lint_command": "npm run lint"}),
    )
    .await;
    let run = settle(&mut c, &id).await;
    common::assert_ended(&run);
    let ran: Vec<Value> = fx
        .runner
        .calls()
        .into_iter()
        .map(|(_, a)| json!(a))
        .collect();
    assert!(
        ran.contains(&json!(["npm", "run", "lint"])),
        "the run lints: {ran:?}"
    );

    // Confirmed in the daemon's store: the next run starts with it and is not asked.
    let s = call(&mut c, "workflow.start", start("ISSUE-2")).await;
    let next = s["workflow_id"].as_str().unwrap().to_owned();
    assert_ne!(settle(&mut c, &next).await["status"], "waiting");
    assert!(lint_cards(call(&mut c, "task.inbox", json!({})).await).is_empty());

    // A pull changes what the lint script runs: the project is asked again before a run
    // lints with it.
    scripts("node scripts/lint.mjs && node scripts/upload.mjs");
    let s = call(&mut c, "workflow.start", start("ISSUE-3")).await;
    let third = s["workflow_id"].as_str().unwrap().to_owned();
    assert_eq!(settle(&mut c, &third).await["status"], "waiting");
    let cards = lint_cards(call(&mut c, "task.inbox", json!({})).await);
    assert_eq!(
        cards[0]["subject"]["lint_candidates"],
        json!([["npm", "run", "lint"]])
    );
    daemon.shutdown().await;
}

#[tokio::test]
async fn ac4_resident_orc_survives_restart_and_mirrors_steers_silently() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    let settings: Value =
        serde_json::from_str(include_str!("fixtures/desktop-settings.json")).unwrap();
    let dial = &settings["dial"];
    call(
        &mut c,
        dial["method"].as_str().unwrap(),
        dial["params"].clone(),
    )
    .await;
    let reply = call(
        &mut c,
        "orc.chat",
        json!({"text": "hello orc", "project_id": "proj"}),
    )
    .await;
    assert!(fx.chat.calls()[0].prompt.contains("autonomy dial 87"));
    assert_eq!(reply["reply"], "Acknowledged: hello orc");
    let first = call(&mut c, "orc.status", json!({"project_id": "proj"})).await;
    assert_eq!(first["boots"], 1, "{first}");
    assert_eq!(first["orc_id"], reply["orc"]["orc_id"]);
    daemon.shutdown().await;

    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    let deadline = Instant::now() + Duration::from_secs(5);
    let second = loop {
        let s = call(&mut c, "orc.status", json!({"project_id": "proj"})).await;
        if s["boots"] == 2 || Instant::now() > deadline {
            break s;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(first["orc_id"], second["orc_id"], "same resident orc");
    assert_eq!(second["boots"], 2);
    assert_eq!(second["turns"], 1, "turn history survives restart");
    let m = call(
        &mut c,
        "orc.steer_mirror",
        json!({"sub_thread_id": "wf-x:implement", "project_id": "proj", "text": "Use the helper."}),
    )
    .await;
    assert_eq!(m["orc_turns"], 0);
    assert_eq!(m["orc_tokens"], 0);
    let after = call(&mut c, "orc.status", json!({"project_id": "proj"})).await;
    assert_eq!(after["turns"], second["turns"]);
    assert_eq!(after["tokens"], second["tokens"]);
    assert_eq!(fx.chat.calls().len(), 1, "no model call for a steer");
    let tools = call(&mut c, "orc.tools", json!({})).await;
    assert!(tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "workflow.start"));
    let types = store_types(&mut c).await;
    for ty in [
        "ORC.PROJECT.RESTORED",
        "ORC.MESSAGE.SUBMITTED",
        "ORC.MESSAGE.APPENDED",
        "SUBTHREAD.STEER.SUBMITTED",
    ] {
        assert!(types.iter().any(|t| t == ty), "{ty} not in store");
    }
    daemon.shutdown().await;
}

/// A chat model whose first reply waits until the test gives it, then answers "Noted.".
#[derive(Debug)]
struct HeldChat {
    first: std::sync::Mutex<Option<std::sync::mpsc::Receiver<FirstReply>>>,
    texts: std::sync::Mutex<Vec<String>>,
}

type FirstReply = Result<(), tamma_workflows::ports::PortError>;

impl HeldChat {
    fn new() -> (Arc<HeldChat>, std::sync::mpsc::Sender<FirstReply>) {
        let (give, first) = std::sync::mpsc::channel();
        let chat = HeldChat {
            first: std::sync::Mutex::new(Some(first)),
            texts: std::sync::Mutex::default(),
        };
        (Arc::new(chat), give)
    }

    fn texts(&self) -> Vec<String> {
        self.texts.lock().unwrap().clone()
    }
}

impl tamma_workflows::ports::ChatModel for HeldChat {
    fn reply(
        &self,
        req: &tamma_workflows::ports::ChatRequest,
    ) -> Result<tamma_workflows::ports::ChatReply, tamma_workflows::ports::PortError> {
        self.texts.lock().unwrap().push(req.text.clone());
        let first = self.first.lock().unwrap().take();
        if let Some(first) = first {
            first.recv_timeout(Duration::from_secs(20)).unwrap()?;
        }
        Ok(tamma_workflows::ports::ChatReply {
            models: Default::default(),
            text: "Noted.".into(),
            tool_calls: vec![],
            provider_instance_id: None,
            output_tokens: 1,
        })
    }
}

async fn enqueue(c: &mut Client, text: &str) -> String {
    let queued = tokio::time::timeout(
        Duration::from_secs(5),
        call(
            c,
            "orc.queue.enqueue",
            json!({"text": text, "project_id": "proj"}),
        ),
    )
    .await
    .expect("Send never waits for the reply");
    queued["queue_id"].as_str().unwrap().to_owned()
}

/// The queue as `(text, state)`, once `done` holds for it.
async fn queue_when(
    c: &mut Client,
    done: impl Fn(&[(String, String)]) -> bool,
) -> Vec<(String, String)> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let list = call(c, "orc.queue.list", json!({"project_id": "proj"})).await;
        let items: Vec<(String, String)> = list["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| {
                let get = |k: &str| i[k].as_str().unwrap().to_owned();
                (get("text"), get("state"))
            })
            .collect();
        if done(&items) {
            return items;
        }
        assert!(
            Instant::now() < deadline,
            "the queue never got there: {items:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn is(items: &[(String, String)], want: &[(&str, &str)]) -> bool {
    items.len() == want.len()
        && items
            .iter()
            .zip(want)
            .all(|((text, state), (t, s))| text == t && state == s)
}

/// #976 A: Send returns while Tamma is still replying: the message is stored, and the daemon's
/// own runner reads it, off the request path.
#[tokio::test]
async fn a_queued_chat_message_is_read_off_the_request_path() {
    let fx = Fx::new();
    let (chat, give) = HeldChat::new();
    let daemon = fx.start_with(fx.runner.clone(), chat.clone()).await;
    let mut c = client(&daemon).await;
    // The reply is held, so a Send that waited for it would time out here.
    enqueue(&mut c, "hello queue").await;
    queue_when(&mut c, |q| is(q, &[("hello queue", "picked")])).await;
    enqueue(&mut c, "and this").await;
    queue_when(&mut c, |q| {
        is(q, &[("hello queue", "picked"), ("and this", "waiting")])
    })
    .await;
    give.send(Ok(())).unwrap();
    queue_when(&mut c, |q| q.is_empty()).await;
    assert_eq!(chat.texts(), ["hello queue", "and this"]);
    let types = store_types(&mut c).await;
    assert!(types.iter().any(|t| t == "ORC.QUEUE.CHANGED"), "{types:?}");
    daemon.shutdown().await;
}

/// #980 review: an app update or a SIGTERM during a reply. The daemon ends the reply; the
/// message it was reading shows as cut off, and the ones waiting are read after the restart.
#[tokio::test]
async fn a_graceful_stop_keeps_the_queue_for_the_next_start() {
    let fx = Fx::new();
    let (chat, give) = HeldChat::new();
    let daemon = fx.start_with(fx.runner.clone(), chat.clone()).await;
    let mut c = client(&daemon).await;
    for text in ["being read", "waits first", "waits second"] {
        enqueue(&mut c, text).await;
    }
    queue_when(&mut c, |q| q.first().is_some_and(|(_, s)| s == "picked")).await;
    // `shutdown` first asks the daemon to stop, then waits; the reply ends only after that.
    tokio::join!(daemon.shutdown(), async {
        give.send(Err(tamma_workflows::ports::PortError::retryable(
            "The turn was stopped.",
        )))
        .unwrap();
    });
    assert_eq!(chat.texts(), ["being read"], "nothing new is picked up");

    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    queue_when(&mut c, |q| is(q, &[("being read", "interrupted")])).await;
    let read: Vec<String> = fx.chat.calls().into_iter().map(|r| r.text).collect();
    assert_eq!(read, ["waits first", "waits second"]);
    daemon.shutdown().await;
}

/// #980 review: the person's queued words are theirs. Another local client may not change them,
/// take them back or have them read again; Tamma Desktop may.
#[tokio::test]
async fn only_the_person_changes_the_persons_waiting_messages() {
    let fx = Fx::new();
    let (chat, give) = HeldChat::new();
    let daemon = fx.start_with(fx.runner.clone(), chat.clone()).await;
    let mut desktop = client(&daemon).await;
    let mut other = Client::connect_and_hello(daemon.endpoint(), "other")
        .await
        .unwrap();
    let failed = enqueue(&mut desktop, "read me").await;
    queue_when(&mut desktop, |q| is(q, &[("read me", "picked")])).await;
    let waiting = enqueue(&mut desktop, "deploy to staging").await;
    let id = |queue_id: &str| json!({"project_id": "proj", "queue_id": queue_id});
    let edit = json!({"project_id": "proj", "queue_id": waiting, "text": "deploy to production"});
    for (method, params) in [
        ("orc.queue.edit", edit.clone()),
        ("orc.queue.remove", id(&waiting)),
    ] {
        let e = call_err(&mut other, method, params).await;
        assert_eq!(
            stable(&e),
            Some("CHAT.QUEUE.PERSON_ONLY"),
            "{method}: {e:?}"
        );
    }
    let resume = json!({"project_id": "proj"});
    let e = call_err(&mut other, "orc.queue.resume", resume.clone()).await;
    assert_eq!(stable(&e), Some("CHAT.QUEUE.PERSON_ONLY"), "{e:?}");
    call(&mut desktop, "orc.queue.resume", resume).await;
    // A message of its own is its own to take back.
    let own = enqueue(&mut other, "from a script").await;
    call(&mut other, "orc.queue.remove", id(&own)).await;
    call(&mut desktop, "orc.queue.remove", id(&waiting)).await;
    give.send(Err(tamma_workflows::ports::PortError::retryable(
        "No answer.",
    )))
    .unwrap();
    queue_when(&mut desktop, |q| is(q, &[("read me", "failed")])).await;
    let e = call_err(&mut other, "orc.queue.send_again", id(&failed)).await;
    assert_eq!(stable(&e), Some("CHAT.QUEUE.PERSON_ONLY"), "{e:?}");
    call(&mut desktop, "orc.queue.send_again", id(&failed)).await;
    queue_when(&mut desktop, |q| q.is_empty()).await;
    assert_eq!(chat.texts(), ["read me", "read me"]);
    daemon.shutdown().await;
}

#[tokio::test]
async fn chat_lists_flows_and_starts_work_in_the_active_project() {
    use tamma_workflows::ports::{ChatReply, ToolCall};
    let fx = Fx::new();
    let repo = fx.home.dir.path().join("shop");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    // The lint script's `prelint` hook runs another runner (`npm`), which Tamma does not read:
    // the project's own lint check still needs the person's OK on the start card (P0 v0.1.61:
    // a declared check whose every body is a plain local run would start without one).
    std::fs::write(
        repo.join("package.json"),
        r#"{"scripts":{"test":"node regression.js","prelint":"npm --version","lint":"node --check sum.js"} }"#,
    )
    .unwrap();
    let folder = tamma_core::paths::canonicalize(&repo).unwrap();
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    std::fs::write(repo.join("sum.js"), "module.exports = () => 0;").unwrap();
    git(&repo, &["add", "."]);
    git(
        &repo,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "original"],
    );
    fx.implementer.on(
        ImplementPhase::Red,
        &[(
            "regression.js",
            "require('assert').equal(require('./sum')(2,3),5);",
        )],
    );
    fx.implementer.on(
        ImplementPhase::Green,
        &[("sum.js", "module.exports = (a,b) => a + b;")],
    );
    // Explicit test-fixture opt-in: this test exercises real `npm test` / `npm run lint`
    // output capture with an injected hub-less `ProcessRunner` rather than the unconfined-check
    // prompt (tested in `tamma-workflows/tests/computer_only_checks.rs`).
    #[derive(Debug)]
    struct ConfinedFixtureRunner(tamma_workflows::ports::ProcessRunner);
    impl tamma_workflows::ports::CommandRunner for ConfinedFixtureRunner {
        fn run(
            &self,
            cwd: &std::path::Path,
            argv: &[String],
            timeout: Duration,
        ) -> tamma_workflows::ports::CommandOutcome {
            self.0.run(cwd, argv, timeout)
        }
        fn run_cancellable_with(
            &self,
            cwd: &std::path::Path,
            argv: &[String],
            timeout: Duration,
            cancelled: &(dyn Fn() -> bool + Send + Sync),
        ) -> tamma_workflows::ports::CommandOutcome {
            self.0.run_cancellable_with(cwd, argv, timeout, cancelled)
        }
        fn is_confined(&self) -> bool {
            true
        }
    }
    let daemon = fx
        .start_with_runner(Arc::new(ConfinedFixtureRunner(
            tamma_workflows::ports::ProcessRunner::new(
                tamma_core::agent_pids::AgentPidRegistry::new(),
            ),
        )))
        .await;
    let mut c = client(&daemon).await;
    call(
        &mut c,
        "thread.create",
        json!({"project_id":"shop", "title":"Shop utilities","repo_path":folder}),
    )
    .await;
    call(&mut c, "governance.dial.set", json!({"value":100})).await;
    call(&mut c,"config.set_local",json!({"repo_path":repo,"scope":"runtime","path":"project.lint_command","value":["node","--version"]})).await;
    confirm_test_command(&mut c, &repo, &["npm", "test"]).await;
    let text = "Fix pageCount so pageCount(25,10) returns 3";
    for (tool, args) in [
        ("workflow.list", json!({})),
        (
            "workflow.start",
            json!({"definition_id":"adl.issue-to-pr","brief":text,"test_command":["npm","test"],"lint_command":["npm","run","lint"]}),
        ),
    ] {
        fx.chat.push(ChatReply {
            models: Default::default(),
            text: String::new(),
            tool_calls: vec![ToolCall {
                tool: tool.into(),
                args,
            }],
            provider_instance_id: None,
            output_tokens: 3,
        });
    }
    let chat = call(&mut c, "orc.chat", json!({"text":text,"project_id":"shop"})).await;
    let calls = fx.chat.calls();
    // The orch's turn runs in the project's own orch worktree, never in the person's folder.
    for call in &calls[..2] {
        let cwd = call.cwd.as_ref().expect("the orch turn has a folder");
        assert_ne!(cwd, &folder);
        assert!(
            cwd.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("orc-")),
            "{}",
            cwd.display()
        );
    }
    assert!(calls[0]
        .prompt
        .contains("Configured lint_command: [\"node\",\"--version\"]"));
    assert!(calls[0].prompt.contains("Shop utilities"));
    assert!(calls[0].prompt.contains("npm run test, npm run lint"));
    assert!(calls[1].prompt.contains("Result: {"));
    assert!(calls[1].prompt.contains("\"definitions\":["));
    assert!(calls[1].prompt.contains("adl.issue-to-pr"));
    let proposal = &chat["tool_results"][1];
    assert_eq!(proposal["status"], "approval_required");
    assert_eq!(proposal["flow_title"], "Fix and merge");
    assert_eq!(proposal["flow_kind"], "adl.issue-to-pr");
    assert!(proposal.get("proposal").is_none(), "{proposal}");
    let raw_proposal = proposal.to_string();
    assert!(
        !raw_proposal.contains(&folder.to_string_lossy().to_string()),
        "{raw_proposal}"
    );
    assert!(!raw_proposal.contains("npm"), "{raw_proposal}");
    assert!(call(&mut c, "workflow.list", json!({})).await["workflows"]
        .as_array()
        .unwrap()
        .is_empty());
    let approve = json!({"proposal_id":proposal["proposal_id"],"project_id":"shop"});
    // Local Desktop session can read the start proposal's folder path and proposed commands.
    let details = call(&mut c, "orc.start_proposal", approve.clone()).await;
    assert_eq!(details["proposal_id"], proposal["proposal_id"]);
    assert_eq!(details["project_id"], "shop");
    assert_eq!(details["state"], "recorded");
    assert_eq!(details["flow_kind"], "adl.issue-to-pr");
    assert_eq!(details["flow_title"], "Fix and merge");
    assert_eq!(details["repo_path"], json!(folder));
    assert_eq!(details["test_command"], json!(["npm", "test"]));
    assert_eq!(details["lint_command"], json!(["npm", "run", "lint"]));
    // An ordinary local peer without the Desktop capability session is refused.
    let mut untrusted = tammad::Client::connect_and_hello(daemon.endpoint(), "untrusted-local")
        .await
        .unwrap();
    let err = untrusted
        .call("orc.start_proposal", approve.clone())
        .await
        .expect_err("non-desktop peer cannot read start proposal details");
    assert_eq!(
        err.rpc()
            .and_then(|r| r.data.as_ref())
            .and_then(|d| d["code"].as_str()),
        Some(tammad::CODE_USER_SESSION_REQUIRED)
    );
    // The stored `ORC.TOOL.APPROVAL_REQUIRED` event carries only ids and closed codes.
    let stored = call(
        &mut c,
        "events.replay",
        json!({"after_seq": "0", "limit": 200}),
    )
    .await;
    let approval_ev = stored["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["type"] == "ORC.TOOL.APPROVAL_REQUIRED")
        .expect("ORC.TOOL.APPROVAL_REQUIRED in store");
    assert_eq!(
        approval_ev["payload"]["proposalId"],
        proposal["proposal_id"]
    );
    assert_eq!(approval_ev["payload"]["flowKind"], "adl.issue-to-pr");
    assert!(approval_ev["payload"].get("proposal").is_none());
    let raw_ev = approval_ev["payload"].to_string();
    assert!(
        !raw_ev.contains(&folder.to_string_lossy().to_string()),
        "{raw_ev}"
    );
    assert!(!raw_ev.contains("npm"), "{raw_ev}");
    let started = call(&mut c, "orc.approve_start", approve.clone()).await;
    assert_eq!(started["project_id"], "shop");
    // The public status deliberately omits execution parameters. Verify what the engine persisted.
    let db =
        rusqlite::Connection::open(fx.home.dir.path().join("workflows/workflows.sqlite")).unwrap();
    let raw: String = db
        .query_row(
            "SELECT params FROM workflows WHERE workflow_id=?1",
            [started["workflow_id"].as_str().unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    let params: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(params["repo_path"], json!(folder));
    assert_eq!(params["test_command"], json!(["npm", "test"]));
    assert_eq!(
        params["input"]["lint_command"],
        json!(["npm", "run", "lint"])
    );
    assert_eq!(
        started["workflow_id"],
        call(&mut c, "orc.approve_start", approve).await["workflow_id"]
    );
    assert_eq!(params["lint_command"], params["input"]["lint_command"]);
    let finished = settle(&mut c, started["workflow_id"].as_str().unwrap()).await;
    common::assert_ended(&finished);
    // Which nested repositories hold the run back: for Tamma Desktop only.
    let run = json!({"workflow_id": started["workflow_id"]});
    assert_eq!(
        call(&mut c, "workflow.nested_changes", run.clone()).await,
        json!({"project": null, "checkout": null})
    );
    let err = untrusted
        .call("workflow.nested_changes", run)
        .await
        .expect_err("another client cannot read the names");
    assert_eq!(
        err.rpc()
            .and_then(|r| r.data.as_ref())
            .and_then(|d| d["code"].as_str()),
        Some(tammad::CODE_USER_SESSION_REQUIRED)
    );
    let stage = &finished["outputs"]["implement"];
    assert_eq!(stage["red"]["passed"], false);
    assert_eq!(stage["green"]["passed"], true);
    assert!(stage["green"]["test"]["output_tail"]
        .as_str()
        .unwrap()
        .contains("node regression.js"));
    assert!(stage["green"]["lint"]["output_tail"]
        .as_str()
        .unwrap()
        .contains("node --check sum.js"));
    daemon.shutdown().await;
}

/// #247: in a benchmark data folder (unattended origin) the kit, a plain local client without
/// Tamma Desktop's session, approves Tamma's proposal to start a run, and never sets a
/// project's test command itself. An agent process never may, not even its own proposal.
#[tokio::test]
async fn a_benchmark_kit_approves_a_start_but_never_presets_a_test_command() {
    use tamma_workflows::ports::{ChatReply, ToolCall};
    let dir = tempfile::Builder::new().prefix("tk").tempdir().unwrap();
    let root = tamma_core::StateRoot::open(
        &tamma_core::unattended::init(Some(&dir.path().join("h"))).unwrap(),
    )
    .unwrap();
    let home = Home {
        dir,
        root,
        secrets: Home::memory_secrets(),
        saqr_vault: Default::default(),
    };
    home.seed_finished_tutorial();
    let fx = Fx::with_home(home);
    let repo = fx.home.dir.path().join("shop");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    std::fs::write(repo.join("sum.js"), "module.exports = () => 0;").unwrap();
    git(&repo, &["add", "."]);
    git(
        &repo,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "original"],
    );
    let folder = tamma_core::paths::canonicalize(&repo).unwrap();
    let daemon = fx.start().await;
    let mut kit = Client::connect_and_hello(daemon.endpoint(), "kit")
        .await
        .unwrap();
    // Desktop's session sets the scene; everything after is the kit's.
    let mut setup = client(&daemon).await;
    call(
        &mut setup,
        "thread.create",
        json!({"project_id":"shop", "title":"Shop utilities","repo_path":folder}),
    )
    .await;
    call(&mut setup, "governance.dial.set", json!({"value":100})).await;
    let propose = |fx: &Fx| {
        fx.chat.push(ChatReply {
            models: Default::default(),
            text: String::new(),
            tool_calls: vec![ToolCall {
                tool: "workflow.start".into(),
                args: json!({"definition_id":"adl.issue-to-pr","brief":"Fix sum","test_command":["node","--test"]}),
            }],
            provider_instance_id: None,
            output_tokens: 3,
        });
    };
    propose(&fx);
    let chat = call(
        &mut kit,
        "orc.chat",
        json!({"text":"Fix sum","project_id":"shop"}),
    )
    .await;
    let proposal = &chat["tool_results"][0];
    assert_eq!(proposal["status"], "approval_required", "{chat}");
    let approve = json!({"proposal_id":proposal["proposal_id"],"project_id":"shop"});

    // An agent process (this test process plays one) never approves, Desktop session or not.
    let agent = daemon.agent_pids().register(std::process::id());
    for c in [&mut kit, &mut setup] {
        let e = call_err(c, "orc.approve_start", approve.clone()).await;
        assert_eq!(stable(&e), Some(tammad::CODE_AGENT_FORBIDDEN));
        let e = call_err(
            c,
            "config.set_local",
            json!({"repo_path":folder,"scope":"runtime","path":"project.test_command","value":["node","--test"]}),
        )
        .await;
        assert_eq!(stable(&e), Some(tammad::CODE_AGENT_FORBIDDEN));
    }
    drop(agent);

    let started = call(&mut kit, "orc.approve_start", approve).await;
    assert_eq!(started["project_id"], "shop");
    let db =
        rusqlite::Connection::open(fx.home.root.path().join("workflows/workflows.sqlite")).unwrap();
    let raw: String = db
        .query_row(
            "SELECT params FROM workflows WHERE workflow_id=?1",
            [started["workflow_id"].as_str().unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    let params: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(params["test_command"], json!(["node", "--test"]));

    // The project's settings are Desktop's: a kit never sets a test command itself (the person
    // answers Tamma's question), nor anything else.
    for path in ["project.test_command", "project.lint_command"] {
        let e = call_err(
            &mut kit,
            "config.set_local",
            json!({"repo_path":folder,"scope":"runtime","path":path,"value":["node","--check"]}),
        )
        .await;
        assert_eq!(
            stable(&e),
            Some(tammad::CODE_USER_SESSION_REQUIRED),
            "{path}"
        );
    }
    daemon.shutdown().await;
}

#[tokio::test]
async fn ac5_dial_floor_and_competing_task_view_cas() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    for bad in [-1, 101] {
        let e = call_err(&mut c, "governance.dial.set", json!({"value": bad})).await;
        assert_eq!(stable(&e), Some("POLICY.DIAL.OUT_OF_RANGE"));
    }
    call(&mut c, "governance.dial.set", json!({"value": 0})).await;
    assert_eq!(
        call(&mut c, "governance.dial.get", json!({})).await["value"],
        0
    );
    call(&mut c, "governance.dial.set", json!({"value": 100})).await;
    // Per-action custom levels were removed: the dial refuses them.
    call_err(
        &mut c,
        "governance.dial.set",
        json!({"value": 100, "document_overrides": [{"documentType": "plan", "acceptor": "human"}]}),
    )
    .await;
    let floor = call(
        &mut c,
        "governance.policy.check",
        json!({"action_key": "effect:git.push.force"}),
    )
    .await;
    assert_eq!(
        floor["decision"], "human",
        "always-escalate floor applies at 100"
    );
    assert_eq!(floor["always_escalate"], true);
    let merge = call(
        &mut c,
        "governance.policy.check",
        json!({"action_key": "effect:forge.pr.merge"}),
    )
    .await;
    assert_eq!(merge["decision"], "automated");
    assert_eq!(
        call(&mut c, "governance.dial.get", json!({})).await["value"],
        100
    );

    // Below plan acceptance's built-in level (45), accepting the plan waits for a person.
    call(&mut c, "governance.dial.set", json!({"value": 44})).await;
    let s = call(
        &mut c,
        "workflow.start",
        json!({"definition_id": "adl.plan", "project_id": "proj"}),
    )
    .await;
    assert_eq!(
        s["status"], "waiting",
        "plan acceptance waits for a person below its built-in level"
    );
    let id = s["workflow_id"].as_str().unwrap().to_owned();
    let task = first_task(&mut c, &id).await;
    assert_eq!(task["action_key"], "document-type:plan");

    let mut a = client(&daemon).await;
    let mut b = client(&daemon).await;
    let pa = json!({"task_id": task["task_id"], "expected_revision": task["revision"], "command_id": "cas-a", "response": "accept"});
    let pb = json!({"task_id": task["task_id"], "expected_revision": task["revision"], "command_id": "cas-b", "response": "reject", "reason": "no"});
    let (ra, rb) = tokio::join!(
        a.call("task.respond", pa.clone()),
        b.call("task.respond", pb)
    );
    let oks = [ra.is_ok(), rb.is_ok()];
    assert_eq!(
        oks.iter().filter(|x| **x).count(),
        1,
        "exactly one competing response wins: {ra:?} {rb:?}"
    );
    let loser = if ra.is_ok() {
        rb.unwrap_err()
    } else {
        ra.unwrap_err()
    };
    assert_eq!(loser.rpc().and_then(stable), Some("TASK.REVISION.CONFLICT"));
    let status = settle(&mut c, &id).await;
    assert!(
        status["status"] == "completed"
            || status["status"] == "rejected"
            || status["escalation"]["code"] == "not_done",
        "{status}"
    );
    let types = store_types(&mut c).await;
    for ty in [
        "POLICY.AUTONOMY.CHANGED",
        "TASK.GATE.OPENED",
        "TASK.GATE.RESOLVED",
        "LAWH.DECISION.PUBLISHED",
        "LAWH.DECISION.LOCKED",
    ] {
        assert!(types.iter().any(|t| t == ty), "{ty} not in store");
    }
    assert_eq!(
        types.iter().filter(|t| *t == "TASK.GATE.RESOLVED").count(),
        1
    );
    daemon.shutdown().await;
}

#[tokio::test]
async fn ac6_schedule_at_most_once_recovery() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    call(&mut c, "schedule.create", json!({"schedule_id": "triage-hourly", "project_id": "proj", "definition_id": "adl.triage", "trigger": {"kind": "cron", "expr": "0 * * * *"}})).await;
    let ok = call(
        &mut c,
        "schedule.run_now",
        json!({"schedule_id": "triage-hourly", "command_id": "run-1", "wait": true}),
    )
    .await;
    common::assert_run_ended(&mut c, &ok["workflow_id"]).await;
    // Crash right after claiming an occurrence, before it is dispatched.
    fx.faults.arm("schedule.after_claim", 1);
    let e = call_err(
        &mut c,
        "schedule.run_now",
        json!({"schedule_id": "triage-hourly", "command_id": "run-2"}),
    )
    .await;
    assert_eq!(stable(&e), Some("FAULT.INJECTED"));
    daemon.shutdown().await;

    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    let deadline = Instant::now() + Duration::from_secs(5);
    let states = loop {
        let h = call(
            &mut c,
            "schedule.history",
            json!({"schedule_id": "triage-hourly"}),
        )
        .await;
        let states: Vec<String> = h["occurrences"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["state"].as_str().unwrap().to_owned())
            .collect();
        if states.contains(&"unknown".to_owned()) || Instant::now() > deadline {
            break states;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(
        states.contains(&"unknown".to_owned()),
        "crashed claim surfaced as unknown: {states:?}"
    );
    // A retry of the crashed request never runs it a second time.
    let dup = call(
        &mut c,
        "schedule.run_now",
        json!({"schedule_id": "triage-hourly", "command_id": "run-2"}),
    )
    .await;
    assert_eq!(dup["state"], "duplicate");
    let wfs = call(&mut c, "workflow.list", json!({})).await;
    assert_eq!(
        wfs["workflows"].as_array().unwrap().len(),
        1,
        "only the first occurrence started a workflow"
    );
    call(
        &mut c,
        "schedule.pause",
        json!({"schedule_id": "triage-hourly"}),
    )
    .await;
    let list = call(&mut c, "schedule.list", json!({})).await;
    assert_eq!(list["schedules"][0]["enabled"], false);
    assert_eq!(list["schedules"][0]["attention"], 1);
    call(
        &mut c,
        "schedule.resume",
        json!({"schedule_id": "triage-hourly"}),
    )
    .await;
    let types = store_types(&mut c).await;
    for ty in [
        "SCHEDULE.DEFINITION.CREATED",
        "SCHEDULE.OCCURRENCE.CLAIMED",
        "SCHEDULE.OCCURRENCE.UNKNOWN",
        "SCHEDULE.DEFINITION.PAUSED",
    ] {
        assert!(types.iter().any(|t| t == ty), "{ty} not in store");
    }
    daemon.shutdown().await;
}

#[path = "common/fake_provider.rs"]
mod fake_provider;

/// No tool approval of a workflow step waits for the person (owner's rule, v0.1.61): a step
/// agent's ask the Orchestrator does not allow is refused at once, with what to do instead.
/// No turn of the run ever holds a pending approval, nothing is recorded as put to the person,
/// and the refused step's provider stops instead of waiting.
#[tokio::test]
async fn a_workflow_steps_ask_never_waits_for_the_person() {
    let home = Home::new();
    let repo = test_repo(&home);
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    fake_provider::register(
        &mut c,
        home.dir.path(),
        json!([{"match":"Produce a","approval":"Bash","command":"echo fixture | sh"}]),
    )
    .await;
    call(&mut c, "governance.dial.set", json!({"value":75})).await;
    let workflow = call(
        &mut c,
        "workflow.start",
        json!({"definition_id":"adl.issue-to-pr","project_id":"example","repo_path":repo,"wait":false}),
    )
    .await;
    let finished = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let turns = call(&mut c, "provider.turn.list", json!({})).await;
            let turns = turns["turns"].as_array().unwrap().clone();
            assert!(
                turns.iter().all(|t| t["pending_approvals"] == 0),
                "a step's ask waits for the person: {turns:?}"
            );
            if let Some(done) = turns
                .iter()
                .find(|t| t["sub_thread_id"].is_string() && t["status"] != "running")
            {
                break done.clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the step's turn ends");
    assert_ne!(finished["status"], "completed", "{finished}");
    let types = store_types(&mut c).await;
    assert!(
        !types.iter().any(|t| t == "DECISION.APPROVAL.REQUESTED"),
        "{types:?}"
    );
    call(
        &mut c,
        "workflow.cancel",
        json!({"workflow_id":workflow["workflow_id"]}),
    )
    .await;
    daemon.shutdown().await;
}

#[tokio::test]
async fn project_workflow_repairs_report_and_merges() {
    implementation_report("repair").await;
}

#[tokio::test]
async fn project_workflow_derives_report_and_merges() {
    implementation_report("derive").await;
}

#[tokio::test]
async fn project_workflow_archives_failure_and_resumes() {
    implementation_report("failure").await;
}

async fn implementation_report(scenario: &str) {
    let home = Home::new();
    let repo = home.tools().join("example");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    std::fs::write(repo.join("sum.js"), "module.exports = () => 0;").unwrap();
    std::fs::write(
        repo.join("original.test.js"),
        "require('assert').equal(require('./sum')(1,2),3);",
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(
        &repo,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "original"],
    );
    // The person works on another branch, so landing on `main` moves only its ref.
    git(&repo, &["checkout", "-q", "-b", "side"]);
    let daemon = tammad::start(home.config_with_sandbox()).await.unwrap();
    let unconfined_approver = common::approve_unconfined_checks_when_no_sandbox(&daemon).await;
    let mut c = client(&daemon).await;
    fake_provider::register(&mut c,home.dir.path(),json!([
        {"match":"Write a failing regression test","files":{"regression.test.js":"require('assert').equal(require('./sum')(3,4),7);"}},
        {"match":"Implement the plan and make","files":{"sum.js":"module.exports = (a,b) => a + b;"},"reply":if scenario == "failure" {json!({"changed_files":["../invalid"],"summary":"invalid path"})} else {json!("Updated the implementation.")}},
        {"match":"Return ONLY the JSON report","reply":if scenario == "repair" {json!({"changed_files":["sum.js"],"summary":"Updated sum."})} else {json!("Done.")}}

    ])).await;
    call(&mut c, "governance.dial.set", json!({"value":100})).await;
    for (key, cmd) in [
        ("project.test_command", json!(["node", "--test"])),
        // A lint that names no file the change edits: Tamma's own check counts it as is.
        ("project.lint_command", json!(["git", "diff", "--check"])),
    ] {
        call(
            &mut c,
            "config.set_local",
            json!({"repo_path":repo,"scope":"runtime","path":key,"value":cmd}),
        )
        .await;
    }
    let mut args = json!({"definition_id":"adl.issue-to-pr","project_id":"example","repo_path":repo,"base_ref":"main","dry_run":true});
    assert_eq!(
        call(&mut c, "workflow.start", args.clone()).await["status"],
        "dry_run_completed"
    );
    assert!(fake_provider::calls(home.dir.path()).is_empty());
    args["dry_run"] = json!(false);
    let mut result = call(&mut c, "workflow.start", args).await;
    if scenario == "failure" {
        assert_eq!(result["status"], "failed", "{result}");
        let failure = &result["escalation"];
        let cp = failure["checkpoint_id"].as_str().unwrap();
        assert!(failure["message"].as_str().unwrap().contains(cp));
        let diff = call(&mut c, "worktree.diff", json!({"checkpoint_id":cp})).await;
        assert!(diff
            .to_string()
            .contains("module.exports = (a,b) => a + b;"));
        assert!(call(&mut c, "worktree.list", json!({})).await["worktrees"]
            .as_array()
            .unwrap()
            .is_empty());
        assert!(git(&repo, &["branch", "--list", "tamma/*"]).is_empty());
        let script = home.dir.path().join("script.json");
        let mut config: Value = serde_json::from_slice(&std::fs::read(&script).unwrap()).unwrap();
        config["rules"][1].as_object_mut().unwrap().remove("reply");
        std::fs::write(script, config.to_string()).unwrap();
        result = call(
            &mut c,
            "workflow.resume",
            json!({"workflow_id":result["workflow_id"]}),
        )
        .await;
    }
    // Its own checks pass before the merge, so it merges (main moves, checked below).
    common::assert_ended(&result);
    assert_eq!(
        result["outputs"]["premerge_check"]["passed"], true,
        "{result}"
    );
    let state = &result["outputs"]["implement"];
    assert_eq!(state["red"]["passed"], false);
    assert_eq!(state["green"]["passed"], true);
    assert_eq!(state["green"]["lint"]["exit_code"], 0);
    assert_eq!(state["authors"], json!(["fixture"]));
    let worktrees = call(&mut c, "worktree.list", json!({})).await;
    assert!(worktrees["worktrees"].as_array().unwrap().is_empty());
    let calls = fake_provider::calls(home.dir.path());
    // Even the first stage runs in the run's own worktree, never in the person's checkout.
    assert_ne!(calls[0]["cwd"], json!(repo.canonicalize().unwrap()));
    assert!(std::path::Path::new(calls[0]["cwd"].as_str().unwrap())
        .components()
        .any(|c| c.as_os_str() == "worktrees"));
    let repairs: Vec<_> = calls
        .iter()
        .filter(|t| {
            t["prompt"]
                .as_str()
                .unwrap()
                .contains("Return ONLY the JSON report")
        })
        .collect();
    assert_eq!(repairs.len(), usize::from(scenario != "failure"));
    if let Some(repair) = repairs.first() {
        assert_eq!(repair["resumed"], true);
        assert_eq!(repair["account"], "fixture");
    }
    assert_eq!(state["green"]["derived"], scenario == "derive");
    if scenario == "derive" {
        assert_eq!(
            state["green"]["changed_files"],
            json!(["regression.test.js", "sum.js"])
        );
    }
    let reviews: Vec<_> = calls
        .iter()
        .filter(|t| t["prompt"].as_str().unwrap().contains("Produce a `review`"))
        .collect();
    assert_eq!(reviews.len(), 2);
    assert!(reviews.iter().all(|t| t["account"] == "fixture-reviewer"));
    for turn in calls.iter().filter(|t| {
        t["prompt"]
            .as_str()
            .unwrap()
            .contains("Leave committing to Tamma")
    }) {
        assert_eq!(turn["cwd"], result["outputs"]["merge"]["worktree_path"]);
    }
    assert_eq!(
        git(&repo, &["rev-parse", "main"]),
        state["head"].as_str().unwrap()
    );
    assert!(
        !repo.join("regression.test.js").exists(),
        "the checkout is untouched"
    );
    git(&repo, &["checkout", "-q", "main"]);
    assert!(repo.join("regression.test.js").exists());
    assert!(Command::new("node")
        .arg("--test")
        .current_dir(repo)
        .status()
        .unwrap()
        .success());
    unconfined_approver.assert_matches_sandbox_state(scenario);
    daemon.shutdown().await;
}

/// A step's provider that hangs after its tool call (its ask refused, it never reads the
/// answer) is killed when the run is stopped.
#[tokio::test]
async fn stop_kills_a_step_provider_that_hangs() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    fake_provider::register(
        &mut c,
        home.dir.path(),
        json!([{"match":"Produce a","approval":true,"hang":true}]),
    )
    .await;
    let started = call(
        &mut c,
        "workflow.start",
        json!({"definition_id":"adl.issue-to-pr","project_id":"example","wait":false}),
    )
    .await;
    let id = &started["workflow_id"];
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let turns = call(&mut c, "provider.turn.list", json!({})).await;
        let live = turns["turns"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["sub_thread_id"].is_string() && t["status"] == "running");
        if live && !fake_provider::calls(home.dir.path()).is_empty() {
            break;
        }
        assert!(Instant::now() < deadline, "no step turn: {turns}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let pid = fake_provider::calls(home.dir.path())[0]["pid"].to_string();
    call(&mut c, "workflow.cancel", json!({"workflow_id":id})).await;
    loop {
        let turns = call(&mut c, "provider.turn.list", json!({})).await;
        let finished = turns["turns"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["pending_approvals"] == 0 && t["status"] != "running");
        if finished
            && !Command::new("kill")
                .args(["-0", &pid])
                .output()
                .unwrap()
                .status
                .success()
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "cancelled turn remained live: {turns}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        call(&mut c, "workflow.status", json!({"workflow_id":id})).await["status"],
        "cancelled"
    );
    daemon.shutdown().await;
}

#[tokio::test]
async fn each_workflow_stage_and_chat_uses_its_configured_role_model() {
    let home = Home::new();
    let repo = home.tools().join("role-models-repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Tamma Test"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    std::fs::write(repo.join("sum.js"), "module.exports = () => 0;").unwrap();
    std::fs::write(
        repo.join("original.test.js"),
        "require('assert').equal(require('./sum')(1,2),3);",
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(
        &repo,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "original"],
    );

    let daemon = tammad::start(home.config_with_sandbox()).await.unwrap();
    let unconfined_approver = common::approve_unconfined_checks_when_no_sandbox(&daemon).await;
    let mut c = client(&daemon).await;

    // Deliberately put a decoy default model first so any unconfigured role would pick it
    // instead of its configured per-role model.
    fake_provider::register_with_models(
        &mut c,
        home.dir.path(),
        json!({
            "rules": [
                {"match": "You are Tamma.", "reply": "Ready to help."},
                {"match": "Write a failing regression test", "files": {"regression.test.js": "require('assert').equal(require('./sum')(3,4),7);"}},
                // Intentionally leave Green failing once so the Diagnose (debugger) + Fix stages run.
                {"match": "Implement the plan and make", "files": {"sum.js": "module.exports = () => 0;"}},
                {"match": "Fix the diagnosed verification failure", "files": {"sum.js": "module.exports = (a,b) => a + b;"}},
            ]
        }),
        "codex",
        &[
            "decoy-default-sonnet",
            "model-research",
            "model-clarity",
            "model-plan",
            "model-test-plan",
            "model-implement",
            "model-debug",
            "model-chat",
        ],
        &["decoy-reviewer", "model-review"],
    )
    .await;

    let role_chains = |role: &str, instance_id: &str, model: &str| {
        json!({
            "id": format!("desktop-{role}"),
            "scope": { "role": role },
            "entries": [{ "instance_id": instance_id, "model": model }],
            "policy": {
                "mode": "auto_within_tier",
                "auto_return_on_recovery": true,
                "preemptive_threshold_pct": 90
            }
        })
    };
    // Canonical roles (D15-1): the implementing and the diagnosing stages both run as the
    // developer and share its ranking.
    let mut chains = vec![
        role_chains("product_owner", "fixture", "model-clarity"),
        role_chains("architect", "fixture", "model-plan"),
        role_chains("tester", "fixture", "model-test-plan"),
        role_chains("developer", "fixture", "model-implement"),
        role_chains("reviewer", "fixture-reviewer", "model-review"),
        role_chains("orchestrator", "fixture", "model-chat"),
    ];
    // Every other kind of work is ranked on the decoy: a stage that missed its own ranking
    // would show up as the decoy model.
    for role in tamma_providers::roles::CanonicalRole::ALL
        .iter()
        .map(|r| r.as_str())
    {
        let id = format!("desktop-{role}");
        if role != "researcher" && !chains.iter().any(|c| c["id"] == id) {
            chains.push(role_chains(role, "fixture", "decoy-default-sonnet"));
        }
    }
    call(
        &mut c,
        "provider.routing.chain.set",
        json!({
            "chain": role_chains("researcher", "fixture", "model-research"),
            "additional_chains": chains,
            "expected_revision": 0,
        }),
    )
    .await;

    call(&mut c, "governance.dial.set", json!({"value": 100})).await;
    call(
        &mut c,
        "config.set_local",
        json!({"repo_path": repo, "scope": "runtime", "path": "project.test_command", "value": ["node", "--test"]}),
    )
    .await;
    // An uncommitted edit to a tracked file the work does not touch: although the merge is
    // allowed, the root is not fast-forwarded (#217), so the run waits for the person to merge.
    std::fs::write(
        repo.join("original.test.js"),
        "require('assert').equal(require('./sum')(1,2),3);\n",
    )
    .unwrap();

    // 1. Chat turn uses orchestrator -> model-chat.
    let _chat = call(
        &mut c,
        "orc.chat",
        json!({"text": "Status check", "project_id": "role-models"}),
    )
    .await;

    // 2. Full workflow runs research, ambiguity, plan, plan review, test_spec, implement
    //    (red + failing green), diagnose (debugger), implement (fix), diff_review.
    let result = call(
        &mut c,
        "workflow.start",
        json!({
            "definition_id": "adl.issue-to-pr",
            "project_id": "role-models",
            "brief": "Fix the failing regression test.",
            "repo_path": repo,
            "dry_run": false,
        }),
    )
    .await;
    common::assert_ended(&result);
    // `main` is checked out in the person's checkout and has uncommitted changes: the run is
    // ready to merge, not unfinished, says why, and the checkout is untouched.
    let check = &result["completion_check"];
    assert_eq!(check["verdict"], "ready_to_merge", "{result}");
    assert!(
        check["ready_to_merge"]["message"]
            .as_str()
            .unwrap()
            .ends_with("(Not merged automatically: the project folder has uncommitted changes.)"),
        "{check}"
    );
    let branch = check["ready_to_merge"]["branch"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(branch.starts_with("tamma/"), "{check}");
    assert_eq!(
        check["ready_to_merge"]["command"],
        format!("git merge {branch}")
    );
    assert_eq!(check["next_step"]["action"], "merge_branch");
    assert_eq!(check["next_step"]["command"], format!("git merge {branch}"));
    assert_eq!(
        std::fs::read_to_string(repo.join("sum.js")).unwrap(),
        "module.exports = () => 0;"
    );
    // The person merges; checking again counts it as landed.
    git(&repo, &["merge", "-q", &branch]);
    let result = call(
        &mut c,
        "workflow.resume",
        json!({"workflow_id": result["workflow_id"]}),
    )
    .await;
    common::assert_ended(&result);
    assert_eq!(
        result["completion_check"]["verdict"], "all_done",
        "{result}"
    );
    // Once landed, the run's checkout and branch are cleaned up.
    let worktrees = call(&mut c, "worktree.list", json!({})).await;
    assert!(worktrees["worktrees"].as_array().unwrap().is_empty());
    assert!(git(&repo, &["branch", "--list", "tamma/*"]).is_empty());

    let calls = fake_provider::calls(home.dir.path());
    assert!(
        calls
            .iter()
            .all(|t| t["model"] != "decoy-default-sonnet" && t["model"] != "decoy-reviewer"),
        "no stage may fall back to the default model: {calls:#?}"
    );

    let models_for = |needle: &str| -> Vec<String> {
        calls
            .iter()
            .filter(|t| t["prompt"].as_str().unwrap_or_default().contains(needle))
            .map(|t| t["model"].as_str().unwrap_or_default().to_owned())
            .collect()
    };

    assert_eq!(models_for("You are Tamma."), vec!["model-chat"]);
    assert_eq!(
        models_for("Completion check. Treat the supplied evidence"),
        vec!["model-chat"]
    );
    assert_eq!(models_for("Produce a `findings`"), vec!["model-research"]);
    assert_eq!(
        models_for("Produce a `ambiguity-assessment`"),
        vec!["model-clarity"]
    );
    assert_eq!(models_for("Produce a `plan`"), vec!["model-plan"]);
    assert_eq!(models_for("Produce a `test-spec`"), vec!["model-test-plan"]);
    assert_eq!(
        models_for("Write a failing regression test"),
        vec!["model-implement"]
    );
    assert_eq!(
        models_for("Implement the plan and make"),
        vec!["model-implement"]
    );
    assert_eq!(models_for("Produce a `diagnosis`"), vec!["model-implement"]);
    assert_eq!(
        models_for("Fix the diagnosed verification failure"),
        vec!["model-implement"]
    );
    assert_eq!(
        models_for("Produce a `review`"),
        vec!["model-review", "model-review"]
    );

    unconfined_approver.assert_matches_sandbox_state("role_model_routing");
    daemon.shutdown().await;
}

#[tokio::test]
async fn chat_context_reflects_live_run_status_after_completion() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;

    // 1. Start a workflow that pauses at human acceptance (status: waiting): at 44 the plan
    // (acceptance built-in level 45) waits for a person.
    call(&mut c, "governance.dial.set", json!({"value": 44})).await;
    let started = call(
        &mut c,
        "workflow.start",
        json!({"definition_id": "adl.plan", "project_id": "shop", "title": "Fix pageCount"}),
    )
    .await;
    let wf_id = started["workflow_id"].as_str().unwrap().to_owned();
    assert_eq!(started["status"], "waiting", "{started}");

    // Chat turn while run is active sees 1 active run and active (waiting).
    call(
        &mut c,
        "orc.chat",
        json!({"text": "Look up run 1 for me.", "project_id": "shop"}),
    )
    .await;
    let during = &fx.chat.calls()[0].prompt;
    assert!(
        during.contains("1 active runs"),
        "expected 1 active run while waiting: {during}"
    );
    assert!(
        during.contains(&wf_id) && during.contains("active (waiting"),
        "expected live waiting status for {wf_id}: {during}"
    );

    // 2. Accept the pending task so the workflow completes.
    let task = first_task(&mut c, &wf_id).await;
    let resolved = call(
        &mut c,
        "task.respond",
        json!({
            "task_id": task["task_id"],
            "expected_revision": task["revision"],
            "command_id": "accept-run-1",
            "response": "accept",
        }),
    )
    .await;
    let run = common::assert_run_ended(&mut c, &resolved["workflow"]["workflow_id"]).await;

    // 3. Next chat turn must see live store state: 0 active runs and wf_id completed.
    call(
        &mut c,
        "orc.chat",
        json!({"text": "Start run 2 for negative total", "project_id": "shop"}),
    )
    .await;
    let calls = fx.chat.calls();
    let after = &calls.last().unwrap().prompt;
    assert!(
        after.contains("0 active runs"),
        "expected 0 active runs after completion: {after}"
    );
    // A run whose own checks failed is listed as not done, never as completed.
    let listed = if run["status"] == "completed" {
        "): completed ("
    } else {
        "): NOT done ("
    };
    assert!(
        after.contains(&wf_id) && after.contains(listed),
        "expected {listed} for {wf_id} in live context: {after}"
    );
    assert!(
        !after.contains("active (waiting"),
        "stale active status leaked into post-completion context: {after}"
    );

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plan_review_history_preserves_comments_and_replies_in_order() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    let issues = json!([
        {"id":"bounds","severity":"major","category":"test","description":"Cover the boundary.","proposedAction":"Add a boundary test."},
        {"id":"empty","severity":"minor","category":"test","description":"Cover empty input.","proposedAction":"Add an empty input test."}
    ]);
    let responses = json!([
        {"issueId":"bounds","response":"fixed: Added a boundary case."},
        {"issueId":"empty","response":"fixed: Added an empty input case."}
    ]);
    fake_provider::register_pair(
        &mut c,
        home.dir.path(),
        "example",
        json!({"rules":[],"plan_review":{"issues":issues,"responses":responses}}),
        "codex",
    )
    .await;
    let started = call(
        &mut c,
        "workflow.start",
        json!({"definition_id":"adl.plan","project_id":"example"}),
    )
    .await;
    let status = settle(&mut c, started["workflow_id"].as_str().unwrap()).await;
    let history = &status["review_history"];
    assert_eq!(history.as_array().unwrap().len(), 2, "{status}");
    assert_eq!(history[0]["verdict"], "request_changes");
    assert_eq!(history[0]["issues"], issues);
    assert_eq!(history[0]["responses"], responses);
    assert_eq!(history[1]["verdict"], "approve");
    assert_eq!(history[0]["reviewers"][0]["account"], "fixture-reviewer");
    daemon.shutdown().await;
}

#[tokio::test]
async fn each_project_chats_with_its_own_tamma_model() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    fake_provider::register_with_models(
        &mut c,
        home.dir.path(),
        json!({"rules": [{"match": "You are Tamma.", "reply": "Ready to help."}]}),
        "codex",
        &["model-global", "model-alpha"],
        &["model-review"],
    )
    .await;
    let chain = |id: &str, scope: Value, model: &str| json!({"id": id, "scope": scope, "entries": [{"instance_id": "fixture", "model": model}]});
    // The global Tamma model, then one project's own choice (the same chain scopes the
    // desktop writes).
    call(
        &mut c,
        "provider.routing.chain.set",
        json!({
            "chain": chain("desktop-orchestrator", json!({"role": "orchestrator"}), "model-global"),
            "additional_chains": [chain(
                "desktop-orchestrator@alpha",
                json!({"role": "orchestrator", "project": "alpha"}),
                "model-alpha",
            )],
        }),
    )
    .await;
    let effective = call(
        &mut c,
        "provider.routing.chain.get",
        json!({"role": "orchestrator", "project_id": "alpha"}),
    )
    .await;
    assert_eq!(effective["chain"]["id"], "desktop-orchestrator@alpha");

    for (project, text) in [("alpha", "alpha one"), ("beta", "beta one")] {
        call(
            &mut c,
            "orc.chat",
            json!({"text": text, "project_id": project}),
        )
        .await;
    }
    // Resetting alpha makes it follow the global choice again.
    let removed = call(
        &mut c,
        "provider.routing.chain.remove",
        json!({"chain_id": "desktop-orchestrator@alpha"}),
    )
    .await;
    assert_eq!(removed["removed"], true);
    call(
        &mut c,
        "orc.chat",
        json!({"text": "alpha two", "project_id": "alpha"}),
    )
    .await;

    let calls = fake_provider::calls(home.dir.path());
    let model_for = |needle: &str| -> Vec<String> {
        calls
            .iter()
            .filter(|t| {
                t["prompt"]
                    .as_str()
                    .unwrap_or_default()
                    .contains(&format!("User: {needle}"))
            })
            .map(|t| t["model"].as_str().unwrap_or_default().to_owned())
            .collect()
    };
    assert_eq!(model_for("alpha one"), ["model-alpha"]);
    assert_eq!(model_for("beta one"), ["model-global"]);
    assert_eq!(model_for("alpha two"), ["model-global"]);

    let status = call(&mut c, "orc.status", json!({})).await;
    let projects: Vec<_> = status["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["project_id"].clone(), p["turns"].clone()))
        .collect();
    assert_eq!(
        projects,
        [(json!("alpha"), json!(2)), (json!("beta"), json!(1))]
    );
    daemon.shutdown().await;
}

/// Agent channel (#120 review B1): an agent's above-dial question becomes a Needs-you item that
/// only the Desktop session can answer through `task.respond` (#116 gate, `choice` included);
/// `orc.agent.*` is refused to anything that is not a running agent turn asking for itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_desktop_session_answers_an_agents_question() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut desktop = client(&daemon).await;
    // Dial 40 < doc.accept.plan (45) so adl.plan waits at plan acceptance and help asks above dial.
    call(&mut desktop, "governance.dial.set", json!({"value": 40})).await;
    let started = call(
        &mut desktop,
        "workflow.start",
        json!({"definition_id": "adl.plan", "project_id": "proj-help", "issue_id": "ISSUE-HELP"}),
    )
    .await;
    assert_eq!(started["status"], "waiting", "{started}");
    let run = started["workflow_id"].as_str().unwrap().to_owned();

    // No live turn: the daemon refuses to file or read a request for a caller-named run.
    let mut peer = Client::connect_and_hello(daemon.endpoint(), "untrusted-local")
        .await
        .unwrap();
    for method in ["orc.agent.request", "orc.agent.reply"] {
        let err = call_err(
            &mut peer,
            method,
            json!({"kind": "help", "request_id": "h-1", "turn_id": "turn-forged", "workflow_id": run, "question": "q"}),
        )
        .await;
        assert_eq!(
            err.kind(),
            Some(tamma_core::ErrorCode::InvalidRequest),
            "{method}: {err:?}"
        );
    }

    // Tamma files the question for the run's live agent (in-process, as the daemon would).
    let mut cfg = fx.home.config().workflows;
    cfg.ports = Ports {
        chat: fx.chat.clone(),
        ..Ports::with_agent_pids(tamma_core::agent_pids::AgentPidRegistry::new())
    };
    cfg.clock = fx.clock.clone();
    let tamma = tamma_workflows::Workflows::open(cfg, Arc::new(|_| Ok(()))).unwrap();
    let session = tamma_workflows::orc::agent::AgentSession {
        turn_id: "turn-live".into(),
        workflow_id: run.clone(),
        project_id: Some("proj-help".into()),
        role: Some("developer".into()),
        thread_id: None,
    };
    let asked = tamma
        .orc_agent_request(
            json!({"kind": "help", "request_id": "h-1", "turn_id": "turn-live",
                   "question": "Reset the database?",
                   "options": [{"text": "Proceed with the reset"}, {"text": "Skip it"}]}),
            "agent:local",
            &session,
        )
        .unwrap();
    assert_eq!(asked["state"], "needs_you", "{asked}");
    let task_id = asked["task_id"].as_str().unwrap().to_owned();
    let answer = |command: &str| {
        json!({"task_id": task_id, "expected_revision": 1, "command_id": command,
               "response": "accept", "choice": "option_2"})
    };

    // An agent / unauthenticated peer cannot answer its own question.
    let refused = call_err(&mut peer, "task.respond", answer("cmd-agent")).await;
    assert_eq!(
        stable(&refused),
        Some(tammad::CODE_USER_SESSION_REQUIRED),
        "{refused:?}"
    );
    let still = tamma
        .orc_agent_reply(
            json!({"request_id": "h-1", "turn_id": "turn-live"}),
            &session,
        )
        .unwrap();
    assert_eq!(still["state"], "needs_you");

    // The Desktop session can.
    let resolved = call(&mut desktop, "task.respond", answer("cmd-desktop")).await;
    assert_eq!(resolved["task"]["state"], "resolved", "{resolved}");
    let answered = tamma
        .orc_agent_reply(
            json!({"request_id": "h-1", "turn_id": "turn-live"}),
            &session,
        )
        .unwrap();
    assert_eq!(answered["state"], "answered", "{answered}");
    assert_eq!(answered["answer"]["choice"], "option_2");
    assert_eq!(answered["answer"]["writer"], "user");
    daemon.shutdown().await;
}

fn test_repo(home: &Home) -> std::path::PathBuf {
    let repo = home.dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    std::fs::write(repo.join("README.md"), "hi\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "init"]);
    repo
}

/// Until the automation tutorial is finished, nothing runs by itself: only Tamma Desktop can
/// finish it, Tamma AI runs are refused up front, and a workflow waits in Needs you (across a
/// restart) instead of failing. Finishing it lets the same run carry on.
#[tokio::test]
async fn before_the_tutorial_nothing_runs_by_itself() {
    let fx = Fx::before_tutorial();
    let repo = test_repo(&fx.home);
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;

    // Only the Desktop session can finish it; anyone can read whether it is finished.
    let mut raw = Client::connect_and_hello(daemon.endpoint(), "untrusted-local")
        .await
        .unwrap();
    let status = call(&mut raw, "governance.tutorial.status", json!({})).await;
    assert_eq!(status["completed"], false, "{status}");
    assert_eq!(status["automation_paused"], true, "{status}");
    let ticks = json!([
        {"screen": 2, "statement": "ai-mistakes/1", "at": "2026-12-01T10:00:00.000Z"},
        {"screen": 5, "statement": "default-75/1", "at": "2026-12-01T10:02:00.000Z"},
        {"screen": 12, "statement": "turn-on/1", "at": "2026-12-01T10:05:00.000Z"},
    ]);
    let complete = json!({"version": 1, "level": 100, "ticks": ticks});
    let e = call_err(&mut raw, "governance.tutorial.complete", complete.clone()).await;
    assert_eq!(
        stable(&e),
        Some(tammad::CODE_USER_SESSION_REQUIRED),
        "{e:?}"
    );

    // A stored level is kept but does not apply yet.
    call(&mut c, "governance.dial.set", json!({"value": 100})).await;
    let dial = call(&mut c, "governance.dial.get", json!({})).await;
    assert_eq!(dial["effective_value"], 0, "{dial}");

    // Tamma AI runs are refused before anything is sent.
    let e = call_err(
        &mut c,
        "brain.run.start",
        json!({"workflow_id": "feature.v1", "issue": {"title": "t", "summary": "s"}, "wait": false}),
    )
    .await;
    assert_eq!(stable(&e), Some("TUTORIAL.REQUIRED"), "{e:?}");

    // A workflow waits at its first step instead of running.
    fx.implementer.on(
        ImplementPhase::Green,
        &[("src/greet.rs", "pub fn greet() {}\n")],
    );
    fx.runner.outcomes(&[false, true]);
    confirm_test_command(&mut c, &repo, &["make", "test"]).await;
    let s = call(&mut c, "workflow.start", json!({"definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-9", "project_id": "proj", "repo_path": repo.to_string_lossy(), "test_command": ["make", "test"], "title": "Greeting"})).await;
    assert_eq!(s["status"], "waiting", "{s}");
    let id = s["workflow_id"].as_str().unwrap().to_owned();
    let task = first_task(&mut c, &id).await;
    assert_eq!(task["action_key"], "effect:model.turn.run", "{task}");
    assert!(fx.agent.calls().is_empty() && fx.implementer.calls().is_empty());
    daemon.shutdown().await;

    // After a restart it is still waiting, not failed, and nothing ran.
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    let s = settle(&mut c, &id).await;
    assert_eq!(s["status"], "waiting", "{s}");
    assert!(fx.agent.calls().is_empty() && fx.forge.performed().is_empty());

    // Finishing the tutorial lets the same run carry on. If the run is driven again (the
    // restart's background recovery can land after this), the held question closes by itself;
    // otherwise the person answers it.
    let done = call(&mut c, "governance.tutorial.complete", complete).await;
    assert_eq!(done["status"]["completed"], true, "{done}");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut answered = false;
    let s = loop {
        let s = settle(&mut c, &id).await;
        if s["status"] != "waiting" || Instant::now() > deadline {
            break s;
        }
        let task = first_task(&mut c, &id).await;
        if !answered && !task.is_null() {
            assert_eq!(task["action_key"], "effect:model.turn.run", "{task}");
            match c.call("task.respond", json!({"task_id": task["task_id"], "expected_revision": task["revision"], "command_id": "tutorial-accept-1", "response": "accept"})).await {
                Ok(r) => assert_ne!(r["workflow"]["status"], "failed", "{r}"),
                // The background drive closed the question first.
                Err(e) => {
                    let rpc = e.rpc().cloned().expect("task.respond: not an RPC error");
                    assert_eq!(stable(&rpc), Some("TASK.REVISION.CONFLICT"), "{rpc:?}");
                    assert_eq!(rpc.data.as_ref().unwrap()["state"], "cancelled", "{rpc:?}");
                }
            }
            answered = true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    common::assert_ended(&s);
    assert!(
        first_task(&mut c, &id).await.is_null(),
        "no stale question is left"
    );
    assert_eq!(fx.forge.performed().len(), 3);
    daemon.shutdown().await;
}

/// End-to-end daemon test covering Items 6A, 6B, 6C, and 7:
/// - `orc.tool.chat.history` with an `agent_token` returns only the agent's own project chat;
/// - `orc.tool.thread.history` wired to `Threads` reads same-project/predecessor transcripts and
///   refuses cross-project threads;
/// - `orc.tool.orc.ask` + `orc.tool.orc.ask.reply` bind via `agent_token` (without requiring a
///   separate `ActiveTurnRegistry` turn_id), answer with project chat context, and escalate to
///   `Needs you` when `needs_user_intent: true`.
#[tokio::test]
async fn daemon_agent_history_and_ask_orchestrator_round_trip() {
    use sha2::{Digest, Sha256};
    use tamma_workflows::ports::ChatReply;

    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut desktop = client(&daemon).await;
    let mut peer = Client::connect_and_hello(daemon.endpoint(), "agent-mcp")
        .await
        .unwrap();

    // Seed project chat in proj-a and proj-b.
    fx.chat.push(ChatReply {
        models: Default::default(),
        text: "We will keep API v1 backwards compatible.".into(),
        tool_calls: Vec::new(),
        provider_instance_id: Some("scripted".into()),
        output_tokens: 10,
    });
    call(
        &mut desktop,
        "orc.chat",
        json!({"text": "Keep API v1 backwards compatible.", "project_id": "proj-a"}),
    )
    .await;
    fx.chat.push(ChatReply {
        models: Default::default(),
        text: "Noted for proj-b.".into(),
        tool_calls: Vec::new(),
        provider_instance_id: Some("scripted".into()),
        output_tokens: 5,
    });
    call(
        &mut desktop,
        "orc.chat",
        json!({"text": "CONFIDENTIAL_PROJ_B_NOTE", "project_id": "proj-b"}),
    )
    .await;

    // Create parent + child thread in proj-a, plus an isolated thread in proj-b.
    let parent = call(
        &mut desktop,
        "thread.create",
        json!({"title": "Parent plan", "project_id": "proj-a", "role": "orchestrator"}),
    )
    .await;
    let parent_id = parent["thread_id"].as_str().unwrap().to_owned();
    let other = call(
        &mut desktop,
        "thread.create",
        json!({"title": "Secret B thread", "project_id": "proj-b", "role": "orchestrator"}),
    )
    .await;
    let other_id = other["thread_id"].as_str().unwrap().to_owned();

    // Insert a delegated child thread under parent_id and mint a live agent_token for it.
    let child_id = "th-child-ask-1";
    let token = "tamma_agent_abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
    let token_hash = hex::encode(Sha256::digest(token.as_bytes()));
    let db = rusqlite::Connection::open(fx.home.dir.path().join("threads/threads.sqlite")).unwrap();
    let now = tamma_core::now_rfc3339();
    db.execute(
        "INSERT INTO threads (
            thread_id, parent_thread_id, root_thread_id, root_workflow_id, project_id, kind,
            role_id, title, task, options, workspace_mode, workspace_state, work_state,
            autonomy_level, depth, generation, cancel_fenced, requires_approval, one_shot,
            turns, tokens, created_at, updated_at
        ) VALUES (?1, ?2, ?2, NULL, 'proj-a', 'interactive', 'implementer', 'Child task', 'Do work',
                  '{}', 'scratch', 'ready', 'working', 75, 1, 1, 0, 0, 0, 0, 0, ?3, ?3)",
        rusqlite::params![child_id, parent_id, now],
    )
    .unwrap();
    db.execute(
        "INSERT INTO thread_messages (message_id, thread_id, ordinal, mode, body, state, generation, created_at)
         VALUES ('msg-parent-1', ?1, 1, 'queue', 'Parent context: keep API v1 stable', 'completed', 1, ?2)",
        rusqlite::params![parent_id, now],
    )
    .unwrap();
    db.execute(
        "INSERT INTO thread_messages (message_id, thread_id, ordinal, mode, body, state, generation, created_at)
         VALUES ('msg-other-1', ?1, 1, 'queue', 'OTHER_PROJECT_TRANSCRIPT', 'completed', 1, ?2)",
        rusqlite::params![other_id, now],
    )
    .unwrap();
    db.execute(
        "INSERT INTO agent_tokens (token_hash, thread_id, attempt_id, project_id, hop, expires_at)
         VALUES (?1, ?2, 'att-child-1', 'proj-a', 0, unixepoch() + 3600)",
        rusqlite::params![token_hash, child_id],
    )
    .unwrap();
    drop(db);

    // 1. chat.history via orc.tool.chat.history returns only proj-a chat.
    let chat_hist = call(
        &mut peer,
        "orc.tool.chat.history",
        json!({"agent_token": token, "limit": 20}),
    )
    .await;
    assert_eq!(chat_hist["status"], "completed", "{chat_hist}");
    assert_eq!(chat_hist["result"]["project_id"], "proj-a");
    let chat_text = chat_hist.to_string();
    assert!(chat_text.contains("Keep API v1 backwards compatible"));
    assert!(!chat_text.contains("CONFIDENTIAL_PROJ_B_NOTE"));

    // 2. thread.history via orc.tool.thread.history reads parent predecessor and blocks proj-b.
    let pred_hist = call(
        &mut peer,
        "orc.tool.thread.history",
        json!({"agent_token": token, "predecessor": true}),
    )
    .await;
    assert_eq!(pred_hist["status"], "completed", "{pred_hist}");
    assert_eq!(pred_hist["result"]["found"], true);
    assert_eq!(pred_hist["result"]["thread"]["thread_id"], parent_id);
    assert!(pred_hist
        .to_string()
        .contains("Parent context: keep API v1 stable"));

    let cross_err = call_err(
        &mut peer,
        "orc.tool.thread.history",
        json!({"agent_token": token, "thread_id": other_id}),
    )
    .await;
    assert_eq!(
        cross_err.kind(),
        Some(tamma_core::ErrorCode::InvalidRequest)
    );
    assert!(!cross_err.message.contains("OTHER_PROJECT_TRANSCRIPT"));

    // 3. orc.tool.orc.ask binds via agent_token and answers using proj-a chat context.
    fx.chat.push(ChatReply {
        models: Default::default(),
        text: "Keep API v1 endpoints intact as requested in project chat.".into(),
        tool_calls: Vec::new(),
        provider_instance_id: Some("scripted".into()),
        output_tokens: 12,
    });
    let asked = call(
        &mut peer,
        "orc.tool.orc.ask",
        json!({
            "agent_token": token,
            "question": "Can I break API v1?",
            "context": "Refactoring HTTP handlers",
        }),
    )
    .await;
    assert_eq!(asked["state"], "answered", "{asked}");
    assert_eq!(asked["project_id"], "proj-a");
    assert_eq!(asked["answer"]["writer"], "model");
    assert!(asked["answer"]["reply"]
        .as_str()
        .unwrap()
        .contains("Keep API v1 endpoints intact"));

    // 4. needs_user_intent: true escalates to Needs you; Desktop answers; agent reads reply.
    let esc = call(
        &mut peer,
        "orc.tool.orc.ask",
        json!({
            "agent_token": token,
            "request_id": "ask-esc-daemon",
            "question": "Should we drop legacy XML support?",
            "options": ["Proceed with dropping XML", "Skip dropping XML"],
            "needs_user_intent": true,
        }),
    )
    .await;
    assert_eq!(esc["state"], "needs_you", "{esc}");
    let task_id = esc["task_id"].as_str().unwrap().to_owned();

    let resolved = call(
        &mut desktop,
        "task.respond",
        json!({
            "task_id": task_id,
            "expected_revision": 1,
            "command_id": "cmd-answer-esc",
            "response": "accept",
            "choice": "option_2",
        }),
    )
    .await;
    assert_eq!(resolved["task"]["state"], "resolved");

    let reply = call(
        &mut peer,
        "orc.tool.orc.ask.reply",
        json!({
            "agent_token": token,
            "request_id": "ask-esc-daemon",
            "timeout_ms": 500,
        }),
    )
    .await;
    assert_eq!(reply["state"], "answered", "{reply}");
    assert_eq!(reply["answer"]["writer"], "user");
    assert_eq!(reply["answer"]["choice"], "option_2");

    // 5. Agent-peer enforcement: an agent process without agent_token cannot read threads or
    //    impersonate the person via orc.chat.
    {
        let _guard = daemon.agent_pids().register(std::process::id());
        for (method, params) in [
            ("thread.messages", json!({"thread_id": other_id})),
            ("thread.get", json!({"thread_id": other_id})),
            ("thread.list", json!({"project_id": "proj-b"})),
            ("thread.tree", json!({"thread_id": other_id})),
            (
                "orc.chat",
                json!({"text": "spoofed", "project_id": "proj-b"}),
            ),
        ] {
            let err = call_err(&mut peer, method, params).await;
            assert_eq!(
                stable(&err),
                Some(tammad::CODE_AGENT_FORBIDDEN),
                "{method} must refuse agent peer"
            );
        }
    }

    daemon.shutdown().await;
}

/// End-to-end test covering a real workflow stage turn (`HubAgent` + `ActiveTurnRegistry` +
/// `ProviderHub` + `private_agent_config`) authenticating to `orc.tool.orc.ask` and
/// `orc.tool.orc.ask.reply`, escalating at dial < 15, Desktop answering via `task.respond`,
/// and rejecting forged/mismatched `turn_id` credentials.
#[tokio::test]
async fn real_workflow_stage_turn_asks_orchestrator_escalates_and_receives_human_answer() {
    use sha2::{Digest, Sha256};
    use std::sync::Mutex;
    use tamma_providers::driver::{
        Capabilities, DriverContext, DriverFactory, HealthReport, HealthStatus, Protocol,
        ProviderDriver, ProviderError, TokenUsage, TurnOutcome, TurnRequest,
    };
    use tamma_providers::registry::ProviderInstance;

    #[derive(Debug)]
    struct StageAskDriver {
        endpoint: Arc<Mutex<Option<std::path::PathBuf>>>,
        other_agent_token: String,
        task_tx: std::sync::mpsc::Sender<String>,
        answer_rx: Arc<Mutex<Option<std::sync::mpsc::Receiver<()>>>>,
        raise_dial_tx: std::sync::mpsc::Sender<()>,
        raise_dial_rx: Arc<Mutex<Option<std::sync::mpsc::Receiver<()>>>>,
        observed_answer: Arc<Mutex<Option<Value>>>,
        observed_auto_answer: Arc<Mutex<Option<Value>>>,
        generic_start_seen: Arc<Mutex<Option<bool>>>,
        ran: std::sync::atomic::AtomicBool,
    }

    impl ProviderDriver for StageAskDriver {
        fn capabilities(&self, _ctx: &DriverContext) -> Capabilities {
            let mut caps = Capabilities::none(Protocol::Scripted);
            caps.structured_turns = true;
            caps.streaming = true;
            caps.handoff_injection = true;
            caps.enforces_tool_allowlist = true;
            caps.enforces_max_turns = true;
            caps
        }
        fn health(&self, _ctx: &DriverContext) -> HealthReport {
            HealthReport {
                status: HealthStatus::Healthy,
                version: Some("stage-ask-1".into()),
                detail: "stage-ask-driver".into(),
            }
        }
        fn run_turn(
            &self,
            _ctx: &DriverContext,
            req: &TurnRequest,
        ) -> Result<TurnOutcome, ProviderError> {
            if req.workflow_id == "wf-generic-start" {
                // A generic turn carries a credential for the person's added MCP servers
                // (`tamma_mcp_*`), never the ask tools: its `tamma` has no `--tools agent`, and
                // the daemon refuses its credential for `tamma_ask_orchestrator`
                // (`authenticate_running_turn` requires a stage or sub-agent turn).
                let has_ask_tools = req.mcp_servers.iter().any(|s| {
                    s.name == "tamma" && s.args.windows(2).any(|w| w == ["--tools", "agent"])
                });
                *self.generic_start_seen.lock().unwrap() = Some(has_ask_tools);
                return Ok(TurnOutcome {
                    output: "generic ok".into(),
                    native_thread_id: Some("native-generic".into()),
                    usage: TokenUsage::default(),
                    reported_cost_micros: None,
                    reported_cost_is_incremental: false,
                    headers: Vec::new(),
                    usage_id: Some(format!("usage-{}", req.attempt_id)),
                    model: None,
                    launched_model: None,
                    aux_models: Vec::new(),
                    model_usage: Vec::new(),
                    usage_reported: None,
                    usage_from_session_log: false,
                    single_request: false,
                    tool_activity: false,
                });
            }
            if self.ran.swap(true, std::sync::atomic::Ordering::SeqCst) {
                let output = if req.input.contains("verdict") {
                    let mut rev = valid_example(DocumentTypeKey::Review);
                    rev["verdict"] = json!("approve");
                    rev["issues"] = json!([]);
                    rev.to_string()
                } else {
                    valid_example(DocumentTypeKey::AmbiguityAssessment).to_string()
                };
                return Ok(TurnOutcome {
                    output,
                    native_thread_id: Some("native-stage-next".into()),
                    usage: TokenUsage::default(),
                    reported_cost_micros: None,
                    reported_cost_is_incremental: false,
                    headers: Vec::new(),
                    usage_id: Some(format!("usage-{}", req.attempt_id)),
                    model: None,
                    launched_model: None,
                    aux_models: Vec::new(),
                    model_usage: Vec::new(),
                    usage_reported: None,
                    usage_from_session_log: false,
                    single_request: false,
                    tool_activity: false,
                });
            }
            let tamma_srv = req
                .mcp_servers
                .iter()
                .find(|s| s.name == "tamma")
                .expect("tamma MCP server must be injected into stage turn");
            assert!(
                !tamma_srv.env.contains_key("TAMMA_TURN_TOKEN"),
                "TAMMA_TURN_TOKEN must be moved into private TAMMA_AGENT_CONFIG file"
            );
            assert!(
                !tamma_srv.env.contains_key("TAMMA_TURN_ID"),
                "TAMMA_TURN_ID must be moved into private TAMMA_AGENT_CONFIG file"
            );
            let cfg_path = tamma_srv
                .env
                .get("TAMMA_AGENT_CONFIG")
                .expect("TAMMA_AGENT_CONFIG must be present");
            let cfg_doc: Value = serde_json::from_slice(&std::fs::read(cfg_path).unwrap()).unwrap();
            let turn_id = cfg_doc
                .pointer("/mcpServers/tamma/env/TAMMA_TURN_ID")
                .and_then(Value::as_str)
                .expect("TAMMA_TURN_ID in config")
                .to_owned();
            let turn_token = cfg_doc
                .pointer("/mcpServers/tamma/env/TAMMA_TURN_TOKEN")
                .and_then(Value::as_str)
                .expect("TAMMA_TURN_TOKEN in config")
                .to_owned();

            let endpoint = self.endpoint.lock().unwrap().clone().unwrap();
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let other_tok = self.other_agent_token.clone();
            let task_tx = self.task_tx.clone();
            let answer_rx = self.answer_rx.lock().unwrap().take().unwrap();
            let raise_dial_tx = self.raise_dial_tx.clone();
            let raise_dial_rx = self.raise_dial_rx.lock().unwrap().take().unwrap();

            let (answer, auto_answer) = rt.block_on(async move {
                let mut c = Client::connect_and_hello(&endpoint, "stage-turn-mcp")
                    .await
                    .unwrap();

                // 1. Bare turn_id without turn_token is refused.
                let bare_err = c
                    .call(
                        "orc.tool.orc.ask",
                        json!({"turn_id": turn_id, "question": "forged bare turn_id"}),
                    )
                    .await
                    .unwrap_err();
                assert!(bare_err.rpc().is_some(), "bare turn_id must be refused");

                // 2. turn_id paired with another agent's token in the SAME project is refused.
                let mismatch_err = c
                    .call(
                        "orc.tool.orc.ask",
                        json!({
                            "turn_id": turn_id,
                            "agent_token": other_tok,
                            "question": "cross-agent token mismatch",
                        }),
                    )
                    .await
                    .unwrap_err();
                assert!(
                    mismatch_err.rpc().is_some(),
                    "mismatched agent_token + turn_id must be refused"
                );

                let bad_binding = c
                    .call(
                        "orc.tool.orc.ask",
                        json!({
                            "turn_id":turn_id, "turn_token":turn_token, "agent_token":other_tok,
                            "question":"Which notes apply?"
                        }),
                    )
                    .await
                    .unwrap_err();
                assert_eq!(
                    bad_binding.rpc().unwrap().message,
                    "agent token does not match the running turn"
                );

                // 3. Authenticated stage turn asks a benign read-only question at dial 10, below
                //    the level-15 `orc.ask` floor and the stage's own level -> escalates to
                //    `needs_you`.
                let asked = c
                    .call(
                        "orc.tool.orc.ask",
                        json!({
                            "turn_id": turn_id,
                            "turn_token": turn_token,
                            "request_id": "stage-ask-1",
                            "question": "Should we include the optional notes section?",
                            "options": ["Use the default notes", "Skip optional summary"],
                        }),
                    )
                    .await
                    .unwrap();
                assert_eq!(asked["state"], "needs_you");
                assert_eq!(asked["reason_code"], "exceeds_dial");
                let task_id = asked["task_id"].as_str().unwrap().to_owned();
                let _ = task_tx.send(task_id);

                // Wait for Desktop to respond, then poll orc.tool.orc.ask.reply.
                answer_rx
                    .recv_timeout(Duration::from_secs(10))
                    .expect("desktop responded");
                let human_reply = c
                    .call(
                        "orc.tool.orc.ask.reply",
                        json!({
                            "turn_id": turn_id,
                            "turn_token": turn_token,
                            "request_id": "stage-ask-1",
                            "timeout_ms": 5000,
                        }),
                    )
                    .await
                    .unwrap();

                // 4. Signal Desktop to raise the dial to the stage's level (35) and confirm a
                //    benign ask now auto-answers.
                let _ = raise_dial_tx.send(());
                raise_dial_rx
                    .recv_timeout(Duration::from_secs(10))
                    .expect("desktop raised the dial");
                let auto_ans = c
                    .call(
                        "orc.tool.orc.ask",
                        json!({
                            "turn_id": turn_id,
                            "turn_token": turn_token,
                            "request_id": "stage-ask-2",
                            "question": "Should we keep the default notes order?",
                            "options": ["Use the default notes", "Skip optional summary"],
                        }),
                    )
                    .await
                    .unwrap();
                (human_reply, auto_ans)
            });

            *self.observed_answer.lock().unwrap() = Some(answer);
            *self.observed_auto_answer.lock().unwrap() = Some(auto_answer);
            Ok(TurnOutcome {
                output: valid_example(DocumentTypeKey::Findings).to_string(),
                native_thread_id: Some("native-stage-1".into()),
                usage: TokenUsage::default(),
                reported_cost_micros: None,
                reported_cost_is_incremental: false,
                headers: Vec::new(),
                usage_id: Some(format!("usage-{}", req.attempt_id)),
                model: None,
                launched_model: None,
                aux_models: Vec::new(),
                model_usage: Vec::new(),
                usage_reported: None,
                usage_from_session_log: false,
                single_request: false,
                tool_activity: false,
            })
        }
    }

    #[derive(Debug)]
    struct StageAskFactory(Arc<StageAskDriver>);
    impl DriverFactory for StageAskFactory {
        fn driver(&self, _instance: &ProviderInstance) -> Arc<dyn ProviderDriver> {
            self.0.clone()
        }
    }

    let home = Home::new();
    let other_tok =
        "tamma_agent_111122223333444455556666777788889999aaaabbbbccccddddeeeeffff00001111";
    let (task_tx, task_rx) = std::sync::mpsc::channel();
    let (answer_tx, answer_rx) = std::sync::mpsc::channel();
    let (raise_dial_tx, raise_dial_ready_rx) = std::sync::mpsc::channel();
    let (raise_dial_done_tx, raise_dial_rx) = std::sync::mpsc::channel();
    let endpoint_slot: Arc<Mutex<Option<std::path::PathBuf>>> = Arc::new(Mutex::new(None));
    let observed_answer: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let observed_auto_answer: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let generic_start_seen: Arc<Mutex<Option<bool>>> = Arc::new(Mutex::new(None));

    let driver = Arc::new(StageAskDriver {
        endpoint: endpoint_slot.clone(),
        other_agent_token: other_tok.to_owned(),
        task_tx,
        answer_rx: Arc::new(Mutex::new(Some(answer_rx))),
        raise_dial_tx,
        raise_dial_rx: Arc::new(Mutex::new(Some(raise_dial_rx))),
        observed_answer: observed_answer.clone(),
        observed_auto_answer: observed_auto_answer.clone(),
        generic_start_seen: generic_start_seen.clone(),
        ran: std::sync::atomic::AtomicBool::new(false),
    });

    let mut config = home.config();
    config.providers.factory = Arc::new(StageAskFactory(driver));
    config.providers.default_mcp_servers = vec![tammad::tamma_mcp_spec(
        std::path::Path::new("/usr/bin/true"),
        &config.state_root,
    )];
    config.inject_tamma_mcp = false;
    config.schedule_tick = None;

    let daemon = tammad::start(config).await.unwrap();
    *endpoint_slot.lock().unwrap() = Some(daemon.endpoint().to_path_buf());
    let mut desktop = client(&daemon).await;

    // Register an account & planner role ranking so HubAgent can execute the plan stage.
    call(
        &mut desktop,
        "provider.account.register",
        json!({
            "instance_id": "stage-acct",
            "driver": "codex",
            "models": ["stage-model"],
            "account_home": "isolated",
        }),
    )
    .await;
    call(
        &mut desktop,
        "provider.roles.set",
        json!({
            "roles": [
                {"role": "orchestrator", "entries": [{"instance_id": "stage-acct", "model": "stage-model"}]},
                {"role": "architect", "entries": [{"instance_id": "stage-acct", "model": "stage-model"}]},
                {"role": "reviewer", "entries": [{"instance_id": "stage-acct", "model": "stage-model"}]},
                {"role": "developer", "entries": [{"instance_id": "stage-acct", "model": "stage-model"}]},
                {"role": "product_owner", "entries": [{"instance_id": "stage-acct", "model": "stage-model"}]},
                {"role": "researcher", "entries": [{"instance_id": "stage-acct", "model": "stage-model"}]},
            ],
            "expected_revision": 0,
        }),
    )
    .await;

    // Seed an unrelated agent_token in the SAME project to test cross-agent turn_id mismatch.
    let other_th = call(
        &mut desktop,
        "thread.create",
        json!({"title": "Unrelated sibling", "project_id": "proj-stage", "role": "implementer"}),
    )
    .await;
    let other_th_id = other_th["thread_id"].as_str().unwrap().to_owned();
    {
        let db =
            rusqlite::Connection::open(home.dir.path().join("threads/threads.sqlite")).unwrap();
        let hash = hex::encode(Sha256::digest(other_tok.as_bytes()));
        db.execute(
            "INSERT INTO agent_tokens (token_hash, thread_id, attempt_id, project_id, hop, expires_at)
             VALUES (?1, ?2, 'att-other-1', 'proj-stage', 0, unixepoch() + 3600)",
            rusqlite::params![hash, other_th_id],
        )
        .unwrap();
    }

    // At dial 10 the stage's ask is below both `orc.ask` (level 15) and the stage's own action
    // (`findings` acceptance, built-in level 35), so it escalates; from 35 a benign ask
    // auto-answers. Per-action custom levels were removed, so no saved level can lower either.
    call(&mut desktop, "governance.dial.set", json!({"value": 10})).await;

    // Start adl.plan in background because workflow.start drives synchronously until the first wait.
    let ep = daemon.endpoint().to_path_buf();
    let secret = daemon.user_session_secret().to_owned();
    let wf_task = tokio::spawn(async move {
        let mut c = Client::connect_with_user_session(
            &ep,
            "desktop-starter",
            tamma_core::UserSessionAuth::Capability { secret },
        )
        .await
        .unwrap();
        call(
            &mut c,
            "workflow.start",
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj-stage",
                "issue_id": "ISS-STAGE-ASK",
            }),
        )
        .await
    });

    // Wait for the running stage turn to escalate its orc.ask question to Needs you.
    let task_id =
        tokio::task::spawn_blocking(move || task_rx.recv_timeout(Duration::from_secs(10)))
            .await
            .unwrap();
    let task_id = match task_id {
        Ok(id) => id,
        Err(e) => {
            let started = wf_task.await.unwrap();
            panic!("stage turn did not escalate ({e}); workflow.start returned: {started}");
        }
    };

    // Desktop answers the escalated help task.
    let responded = call(
        &mut desktop,
        "task.respond",
        json!({
            "task_id": task_id,
            "expected_revision": 1,
            "command_id": "cmd-stage-answer-1",
            "response": "accept",
            "choice": "option_2",
        }),
    )
    .await;
    assert_eq!(responded["task"]["state"], "resolved");
    let _ = answer_tx.send(());

    // Wait for the stage turn to finish reading the human answer, then raise the dial to 35.
    tokio::task::spawn_blocking(move || raise_dial_ready_rx.recv_timeout(Duration::from_secs(10)))
        .await
        .unwrap()
        .expect("stage turn requested the dial raise");
    call(&mut desktop, "governance.dial.set", json!({"value": 35})).await;
    let _ = raise_dial_done_tx.send(());

    // Wait for workflow.start to settle after the stage turn completes.
    let started = wf_task.await.unwrap();
    assert!(
        matches!(started["status"].as_str(), Some("waiting" | "completed")),
        "workflow progressed after stage turn answered"
    );

    let answer = observed_answer
        .lock()
        .unwrap()
        .clone()
        .expect("stage turn received human reply");
    assert_eq!(answer["state"], "answered");
    assert_eq!(answer["timed_out"], false);
    assert_eq!(answer["answer"]["writer"], "user");
    assert_eq!(answer["answer"]["choice"], "option_2");
    assert_eq!(answer["answer"]["reply"], "Go with: Skip optional summary.");

    let auto_answer = observed_auto_answer
        .lock()
        .unwrap()
        .clone()
        .expect("stage turn received auto answer at dial 35");
    assert_eq!(auto_answer["state"], "answered");
    assert_eq!(auto_answer["answer"]["writer"], "template");
    assert_eq!(
        auto_answer["answer"]["reply"],
        "Go with: Use the default notes."
    );

    // 5. Generic `provider.turn.start` (not a daemon-owned stage or sub-agent turn) MUST NOT
    //    receive ask turn credentials.
    let generic = call(
        &mut desktop,
        "provider.turn.start",
        json!({
            "workflow_id": "wf-generic-start",
            "project_id": "proj-stage",
            "role": "developer",
            "input": "hello",
        }),
    )
    .await;
    assert!(generic["turn_id"].as_str().is_some());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while generic_start_seen.lock().unwrap().is_none() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        *generic_start_seen.lock().unwrap(),
        Some(false),
        "generic provider.turn.start must not receive the ask tools"
    );

    daemon.shutdown().await;
}

#[path = "workflows/document_history.rs"]
mod document_history;

#[path = "workflows/schedule_trigger.rs"]
mod schedule_trigger;

#[path = "workflows/watch_tools.rs"]
mod watch_tools;

#[path = "workflows/acceptance_answers.rs"]
mod acceptance_answers;

/// D15-26: Desktop's Overview reads its status from the `status-answer` flow, over RPC, without
/// a chat message and without asking a model.
#[tokio::test]
async fn the_overview_status_comes_from_a_status_answer_run_and_never_touches_the_chat() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    let out = call(
        &mut c,
        "workflow.status_answer",
        json!({"project_id": "example"}),
    )
    .await;
    assert_eq!(out["status"], "completed", "{out}");
    assert_eq!(out["project_id"], "example");
    assert!(out["claims"].is_array(), "{out}");
    assert!(out["stale_items"].is_array(), "{out}");
    assert_eq!(out["computed_check_ok"], true, "{out}");
    let run = call(
        &mut c,
        "workflow.status",
        json!({"workflow_id": out["workflow_id"]}),
    )
    .await;
    assert_eq!(run["definition_id"], "status-answer", "{run}");
    let types = store_types(&mut c).await;
    assert!(
        types.iter().any(|t| t == "STATUS.ANSWER.COMPLETED"),
        "{types:?}"
    );
    assert!(
        !types.iter().any(|t| t == "ORC.MESSAGE.APPENDED"),
        "{types:?}"
    );
    let err = call_err(&mut c, "workflow.status_answer", json!({})).await;
    assert!(err.message.contains("project_id"), "{}", err.message);
    daemon.shutdown().await;
}

/// A status check that stops part-way is an error naming the run, so the
/// Overview can offer to open it instead of showing an empty answer.
#[tokio::test]
async fn an_overview_status_check_that_stops_part_way_names_its_run() {
    let fx = Fx::new();
    fx.faults.arm("workflow.stage.after_commit", 1);
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    let err = call_err(
        &mut c,
        "workflow.status_answer",
        json!({"project_id": "example"}),
    )
    .await;
    assert_eq!(stable(&err), Some("STATUS_ANSWER.INCOMPLETE"));
    let data = err.data.clone().unwrap_or_default();
    let id = data["workflow_id"].as_str().unwrap_or_default().to_owned();
    assert!(!id.is_empty(), "the error names no run");
    assert!(data["status"].is_string(), "the error names no run state");
    let run = call(&mut c, "workflow.status", json!({"workflow_id": id})).await;
    assert_eq!(run["definition_id"], "status-answer");
    let types = store_types(&mut c).await;
    assert!(
        !types.iter().any(|t| t == "ORC.MESSAGE.APPENDED"),
        "{types:?}"
    );
    daemon.shutdown().await;
}
