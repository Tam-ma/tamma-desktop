//! The test command stage: a run that needs a confirmed test command, in a project without
//! one, waits on one person-only card per project. The answer is stored where the done check
//! reads it, the project is never asked again, and a decline ends runs not done.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::Path;
use std::sync::{Arc, Mutex};

use common::{git, Harness};
use serde_json::{json, Value};
use tamma_workflows::ports::{
    ChatModel, ChatReply, ChatRequest, EffectRequest, Forge, ImplementPhase, PortError, ToolCall,
};
use tamma_workflows::test_command::{card_owner, CommandAnswer, LintAnswer, TestCommandState};
use tamma_workflows::{WorkflowEvent, Workflows};

#[derive(Debug)]
struct LocalMergeForge;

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
        git(repo, &["merge", "--ff-only", head]);
        Ok(json!({"mode": "local", "merged": true, "base": "main", "head": head}))
    }
}

/// Tamma's chat model, claiming every item and plan task is done. A chat turn gets the next
/// queued reply, if any.
#[derive(Debug, Default)]
struct ClaimsDone {
    queued: Mutex<Vec<ChatReply>>,
}

impl ChatModel for ClaimsDone {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        let Some((_, raw)) = req.prompt.split_once("Evidence:\n") else {
            if let Some(next) = self.queued.lock().unwrap().pop() {
                return Ok(next);
            }
            return Ok(ChatReply {
                models: Default::default(),
                text: "Noted.".into(),
                tool_calls: vec![],
                provider_instance_id: Some("tamma-chat".into()),
                output_tokens: 1,
            });
        };
        let ev: Value = serde_json::from_str(raw).unwrap();
        let groups: Vec<Value> = ev["sources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|_| json!([{"text": "Everything asked for", "done": true}]))
            .collect();
        let tasks = vec![true; ev["plan_tasks"].as_array().map_or(0, Vec::len)];
        Ok(ChatReply {
            models: Default::default(),
            text: json!({"landing_goal": "local_merge", "sources": groups, "tasks": tasks})
                .to_string(),
            tool_calls: vec![],
            provider_instance_id: Some("tamma-chat".into()),
            output_tokens: 8,
        })
    }
}

/// The host's project config and runtime store, as the daemon wires them: the detected
/// candidates, and whatever the person answered.
#[derive(Default)]
struct Project {
    config: Mutex<Value>,
    stored: Mutex<Vec<Option<Vec<String>>>>,
    stored_lint: Mutex<Vec<Lint>>,
}

/// The lint command's part of a stored answer.
#[derive(Debug, Clone, PartialEq)]
enum Lint {
    Unasked,
    Confirmed(Vec<String>),
    Declined,
}

impl Project {
    fn new() -> Arc<Project> {
        Arc::new(Project {
            config: Mutex::new(json!({
                "test_command": [],
                "confirmed_commands": [],
                "test_command_declined": false,
                "test_command_confirmed": null,
                "test_command_fingerprint": null,
                "test_command_current_fingerprint": null,
                "test_candidates": [["npm", "run", "test"], ["make", "test"]],
            })),
            stored: Mutex::default(),
            stored_lint: Mutex::default(),
        })
    }

    fn stored(&self) -> Vec<Option<Vec<String>>> {
        self.stored.lock().unwrap().clone()
    }

    /// The lint command's part of each answer.
    fn stored_lint(&self) -> Vec<Lint> {
        self.stored_lint.lock().unwrap().clone()
    }

    /// The project's test command is confirmed already (as a v0.1.42 project's is).
    fn test_confirmed(self: Arc<Self>, argv: Value) -> Arc<Self> {
        {
            let mut config = self.config.lock().unwrap();
            config["test_command_confirmed"] = argv.clone();
            config["test_command_fingerprint"] = json!("a".repeat(64));
            config["test_command_current_fingerprint"] = json!("a".repeat(64));
            config["confirmed_commands"] = json!([argv]);
        }
        self
    }

    /// The project's files configure this lint command (offered while none is confirmed).
    fn lint_found(self: Arc<Self>, argv: Value) -> Arc<Self> {
        self.config.lock().unwrap()["lint_candidates"] = json!([argv]);
        self
    }

    /// The person confirmed this lint command for the project, and it runs what it ran then.
    fn lint_confirmed(self: Arc<Self>, argv: Value) -> Arc<Self> {
        {
            let mut config = self.config.lock().unwrap();
            config["lint_command"] = argv.clone();
            config["lint_command_confirmed"] = argv.clone();
            config["lint_command_fingerprint"] = json!("c".repeat(64));
            config["lint_command_current_fingerprint"] = json!("c".repeat(64));
            config["confirmed_commands"]
                .as_array_mut()
                .unwrap()
                .push(argv);
        }
        self
    }

    /// What the confirmed command runs changed since it was confirmed (its Makefile, its
    /// package.json script, …).
    fn definition_changed(&self) {
        self.config.lock().unwrap()["test_command_current_fingerprint"] = json!("b".repeat(64));
    }
}

fn open(h: &Harness, project: &Arc<Project>) -> Workflows {
    open_with_chat(h, project, Arc::default())
}

fn open_with_chat(h: &Harness, project: &Arc<Project>, chat: Arc<ClaimsDone>) -> Workflows {
    let mut cfg = h.config();
    cfg.ports.forge = Arc::new(LocalMergeForge);
    cfg.ports.chat = chat;
    let events = h.events.clone();
    let wf = common::open_after_tutorial(
        cfg,
        Arc::new(move |e: &WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let read = project.clone();
    wf.set_project_config(Arc::new(move |_| Ok(read.config.lock().unwrap().clone())));
    let write = project.clone();
    wf.set_test_command_store(Arc::new(move |_, test, lint| {
        let mut config = write.config.lock().unwrap();
        match test {
            CommandAnswer::Confirmed(argv) => {
                config["test_command"] = json!(argv);
                config["test_command_confirmed"] = json!(argv);
                config["test_command_fingerprint"] = json!("a".repeat(64));
                config["test_command_current_fingerprint"] = json!("a".repeat(64));
                config["test_command_declined"] = json!(false);
                write.stored.lock().unwrap().push(Some(argv.to_vec()));
            }
            CommandAnswer::Declined => {
                config["test_command_declined"] = json!(true);
                write.stored.lock().unwrap().push(None);
            }
            CommandAnswer::Unasked => {}
        }
        let stored_lint = match lint {
            LintAnswer::Confirmed(argv) => {
                config["lint_command"] = json!(argv);
                config["lint_command_confirmed"] = json!(argv);
                config["lint_command_fingerprint"] = json!("c".repeat(64));
                config["lint_command_current_fingerprint"] = json!("c".repeat(64));
                Lint::Confirmed(argv.to_vec())
            }
            LintAnswer::Declined(offer) => {
                assert_eq!(
                    json!(offer),
                    config["lint_candidates"],
                    "what the card showed"
                );
                config["lint_command_declined"] = json!(true);
                Lint::Declined
            }
            LintAnswer::Unasked => Lint::Unasked,
        };
        // As the host derives it: the confirmed test command, and the lint command while it
        // runs what the person confirmed.
        let lint_ok = config["lint_command_fingerprint"].is_string()
            && config["lint_command_fingerprint"] == config["lint_command_current_fingerprint"];
        config["confirmed_commands"] = json!([
            config["test_command_confirmed"].clone(),
            if lint_ok {
                config["lint_command_confirmed"].clone()
            } else {
                Value::Null
            },
        ]
        .into_iter()
        .filter(|c| !c.is_null())
        .collect::<Vec<_>>());
        write.stored_lint.lock().unwrap().push(stored_lint);
        Ok(())
    }));
    wf
}

fn start(wf: &Workflows, repo: &Path, issue: &str) -> String {
    start_with(wf, repo, issue, json!({}))
}

/// A run started with extra params (a caller's `test_command`, `person: false`).
fn start_with(wf: &Workflows, repo: &Path, issue: &str, extra: Value) -> String {
    let mut p = json!({
        "definition_id": "adl.issue-to-pr",
        "issue_id": issue,
        "project_id": "shop",
        "repo_path": repo.to_string_lossy(),
        "brief": "Fix pageCount.",
        "input": {"original_request": "Fix pageCount."},
    });
    if let (Some(o), Value::Object(e)) = (p.as_object_mut(), extra) {
        o.extend(e);
    }
    let s = wf.workflow_start(p, "local:test").unwrap();
    s["workflow_id"].as_str().unwrap().to_owned()
}

/// The local person (a local client).
const PERSON: &str = "local-uid:501";

fn respond_as(
    wf: &Workflows,
    principal: &str,
    response: &str,
    extra: Value,
) -> tamma_workflows::Result<Value> {
    let task = card(wf);
    let mut p = json!({
        "task_id": task["task_id"],
        "expected_revision": task["revision"],
        "command_id": format!("cmd-{principal}-{response}-{}", task["revision"]),
        "response": response,
    });
    if let (Some(o), Value::Object(e)) = (p.as_object_mut(), extra) {
        o.extend(e);
    }
    wf.task_respond_from(p, principal, true)
}

fn status(wf: &Workflows, id: &str) -> Value {
    common::status(wf, id)
}

/// The project's pending test command cards.
fn cards(wf: &Workflows) -> Vec<Value> {
    wf.task_inbox(json!({"workflow_id": card_owner("shop")}))
        .unwrap()["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["state"] == "pending")
        .cloned()
        .collect()
}

fn card(wf: &Workflows) -> Value {
    let cards = cards(wf);
    assert_eq!(cards.len(), 1, "{cards:?}");
    cards[0].clone()
}

fn answer(wf: &Workflows, response: &str, extra: Value) -> Value {
    respond_as(wf, PERSON, response, extra).unwrap()
}

fn asked(h: &Harness) -> usize {
    h.events_of("TEST_COMMAND.CARD.ASKED").len()
}

/// Nothing in an event carries the command, a file name or the folder.
fn nothing_leaks(h: &Harness, repo: &Path) {
    let folder = repo.to_string_lossy().into_owned();
    for e in h.events.lock().unwrap().iter() {
        tamma_core::EventType::parse(&e.event_type).unwrap();
        let raw = serde_json::to_string(&e.payload).unwrap();
        for n in [
            "npm",
            "make",
            "run test",
            "package.json",
            "Makefile",
            &folder,
        ] {
            assert!(!raw.contains(n), "{n} leaked into {}: {raw}", e.event_type);
        }
    }
}

fn implemented(h: &Harness) {
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn ok() {}\n")]);
}

#[test]
fn a_run_asks_once_per_project_and_goes_on_when_the_person_confirms() {
    let (h, repo) = Harness::new().with_git();
    let project = Project::new();
    let wf = open(&h, &project);
    implemented(&h);
    let first = start(&wf, &repo, "ISSUE-1");
    let second = start(&wf, &repo, "ISSUE-2");
    for id in [&first, &second] {
        let s = status(&wf, id);
        assert_eq!(s["status"], "waiting", "{s}");
    }
    // One card for the project, asked once, however many runs wait on it.
    let task = card(&wf);
    assert_eq!(task["kind"], "test_command");
    assert_eq!(
        task["subject"]["candidates"],
        json!([["npm", "run", "test"], ["make", "test"]]),
        "the person sees the candidates"
    );
    assert_eq!(asked(&h), 1);
    assert_eq!(
        wf.test_command_stage("shop", &repo).unwrap(),
        TestCommandState::Asked {
            task_id: task["task_id"].as_str().unwrap().to_owned(),
            bookmark_id: task["bookmark_id"].as_str().unwrap().to_owned(),
        }
    );
    assert_eq!(asked(&h), 1, "a card still waiting is not asked again");

    // A confirm always sends the command: a suggestion is never taken on its own.
    let e = respond_as(&wf, PERSON, "accept", json!({})).unwrap_err();
    assert!(e.message.contains("Send the command"), "{e:?}");
    // Confirm the suggestion shown: it is stored, and both runs go on with it.
    let r = answer(&wf, "accept", json!({"feedback": "npm run test"}));
    assert_eq!(r["test_command"]["answer"], "confirmed", "{r}");
    assert_eq!(
        project.stored(),
        [Some(vec!["npm".to_owned(), "run".into(), "test".into()])]
    );
    // Both runs left the card; the first is driven to the end (the second would merge the
    // same scripted change).
    let s = status(&wf, &second);
    assert_ne!(s["status"], "waiting", "{s}");
    let run = common::drive_to_end(&wf, &first);
    assert_eq!(run["status"], "completed", "{run}");
    let ran: Vec<Vec<String>> = h.runner.calls().into_iter().map(|(_, a)| a).collect();
    assert!(
        ran.contains(&vec!["npm".to_owned(), "run".into(), "test".into()]),
        "{ran:?}"
    );

    // Answered: a new run never asks again.
    let third = start(&wf, &repo, "ISSUE-3");
    assert_ne!(status(&wf, &third)["status"], "waiting");
    assert_eq!(asked(&h), 1);
    assert!(cards(&wf).is_empty());
    let answered = h.events_of("TEST_COMMAND.CARD.ANSWERED");
    assert_eq!(answered.len(), 1);
    nothing_leaks(&h, &repo);
}

/// v0.1.42 benchmark: the person confirmed `npm run test` on the card, the project's
/// `npm run lint` was never asked about, and the run showed "Lint passes: Not configured".
/// The card offers the project's lint command too; confirming it stores it with the test
/// command, and the waiting run checks with both.
#[test]
fn the_card_confirms_the_projects_lint_command_and_the_run_checks_with_it() {
    let (h, repo) = Harness::new().with_git();
    let project = Project::new().lint_found(json!(["npm", "run", "lint"]));
    let wf = open(&h, &project);
    implemented(&h);
    let id = start(&wf, &repo, "ISSUE-1");
    assert_eq!(status(&wf, &id)["status"], "waiting");
    let task = card(&wf);
    assert_eq!(
        task["subject"]["lint_candidates"],
        json!([["npm", "run", "lint"]]),
        "the person sees the lint command found"
    );
    // A decline names no command.
    let e = respond_as(
        &wf,
        PERSON,
        "reject",
        json!({"lint_command": "npm run lint"}),
    )
    .unwrap_err();
    assert!(e.message.contains("names no command"), "{e:?}");
    // A bad lint command is reported as the lint command's, and nothing is stored.
    let e = respond_as(
        &wf,
        PERSON,
        "accept",
        json!({"feedback": "npm run test", "lint_command": "npm 'unclosed"}),
    )
    .unwrap_err();
    assert!(e.message.contains("lint command"), "{e:?}");
    assert_eq!(e.data.unwrap()["code"], "TEST_COMMAND.LINT_INVALID");
    assert!(project.stored().is_empty());

    answer(
        &wf,
        "accept",
        json!({"feedback": "npm run test", "lint_command": "npm run lint"}),
    );
    let lint = vec!["npm".to_owned(), "run".into(), "lint".into()];
    assert_eq!(project.stored_lint(), [Lint::Confirmed(lint.clone())]);
    let run = common::drive_to_end(&wf, &id);
    assert_eq!(run["status"], "completed", "{run}");
    let ran: Vec<Vec<String>> = h.runner.calls().into_iter().map(|(_, a)| a).collect();
    assert!(ran.contains(&lint), "the completion check lints: {ran:?}");

    // Confirmed: the next run is never asked and starts with the lint command.
    let next = start(&wf, &repo, "ISSUE-2");
    assert_ne!(status(&wf, &next)["status"], "waiting");
    assert_eq!(asked(&h), 1);
    nothing_leaks(&h, &repo);
}

/// Cleared, the lint offer is declined (and not asked again); a client that sends nothing
/// about lint leaves it as it was; a project with a confirmed lint command is offered none.
#[test]
fn a_lint_command_is_confirmed_only_when_the_person_sends_it() {
    for (sent, stored) in [
        (
            json!({"feedback": "npm run test", "lint_command": "  "}),
            Lint::Declined,
        ),
        (json!({"feedback": "npm run test"}), Lint::Unasked),
    ] {
        let (h, repo) = Harness::new().with_git();
        let project = Project::new().lint_found(json!(["npm", "run", "lint"]));
        let wf = open(&h, &project);
        start(&wf, &repo, "ISSUE-1");
        answer(&wf, "accept", sent);
        assert_eq!(project.stored_lint(), std::slice::from_ref(&stored));
        // Declined: the next run goes on without asking. Unanswered: it asks for lint only.
        start(&wf, &repo, "ISSUE-2");
        assert_eq!(asked(&h), if stored == Lint::Declined { 1 } else { 2 });
    }

    let (h, repo) = Harness::new().with_git();
    let project = Project::new()
        .lint_found(json!(["npm", "run", "lint"]))
        .lint_confirmed(json!(["eslint", "."]));
    let wf = open(&h, &project);
    start(&wf, &repo, "ISSUE-1");
    assert_eq!(card(&wf)["subject"]["lint_candidates"], json!([]));
}

/// The project in the v0.1.42 report had confirmed `npm run test` before the card offered
/// lint, so it was never asked: a run with no lint command gets the card for lint only, once,
/// and checks with what the person confirms.
#[test]
fn a_project_with_a_confirmed_test_command_is_asked_for_its_lint_command_once() {
    let (h, repo) = Harness::new().with_git();
    let project = Project::new()
        .test_confirmed(json!(["npm", "run", "test"]))
        .lint_found(json!(["npm", "run", "lint"]));
    let wf = open(&h, &project);
    implemented(&h);
    let id = start(&wf, &repo, "ISSUE-1");
    assert_eq!(
        status(&wf, &id)["status"],
        "waiting",
        "asked before it works"
    );
    let task = card(&wf);
    assert_eq!(task["title"], "Which command lints this project?");
    assert_eq!(task["subject"]["lint_only"], true);
    assert_eq!(task["subject"]["candidates"], json!([]));
    assert_eq!(
        task["subject"]["lint_candidates"],
        json!([["npm", "run", "lint"]])
    );
    // A lint-only confirm names the lint command.
    let e = respond_as(&wf, PERSON, "accept", json!({"feedback": "npm run test"})).unwrap_err();
    assert!(e.message.contains("lint command"), "{e:?}");

    answer(
        &wf,
        "accept",
        json!({"lint_command": "npm run lint -- --max-warnings 0"}),
    );
    let lint: Vec<String> = ["npm", "run", "lint", "--", "--max-warnings", "0"]
        .map(str::to_owned)
        .into();
    assert!(
        project.stored().is_empty(),
        "the test command is left as it was"
    );
    assert_eq!(project.stored_lint(), [Lint::Confirmed(lint.clone())]);
    let run = common::drive_to_end(&wf, &id);
    assert_eq!(run["status"], "completed", "{run}");
    let ran: Vec<Vec<String>> = h.runner.calls().into_iter().map(|(_, a)| a).collect();
    assert!(ran.contains(&lint), "the completion check lints: {ran:?}");
    let next = start(&wf, &repo, "ISSUE-2");
    assert_ne!(status(&wf, &next)["status"], "waiting");
    assert_eq!(asked(&h), 1);
    nothing_leaks(&h, &repo);

    // Declined: the run goes on without lint, and the project isn't asked again.
    let (h, repo) = Harness::new().with_git();
    let project = Project::new()
        .test_confirmed(json!(["npm", "run", "test"]))
        .lint_found(json!(["npm", "run", "lint"]));
    let wf = open(&h, &project);
    implemented(&h);
    let id = start(&wf, &repo, "ISSUE-1");
    answer(&wf, "reject", json!({}));
    assert_eq!(project.stored_lint(), [Lint::Declined]);
    assert_eq!(
        project.config.lock().unwrap()["test_command_declined"],
        false
    );
    let run = common::drive_to_end(&wf, &id);
    assert_eq!(run["status"], "completed", "{run}");
    start(&wf, &repo, "ISSUE-2");
    assert_eq!(asked(&h), 1);
}

/// A run waiting on the test command card picks up the lint command the project already had
/// confirmed (the card offered none), and its checks run it.
#[test]
fn a_waiting_run_picks_up_the_projects_confirmed_lint_command() {
    let (h, repo) = Harness::new().with_git();
    let project = Project::new()
        .lint_found(json!(["npm", "run", "lint"]))
        .lint_confirmed(json!(["eslint", "."]));
    let wf = open(&h, &project);
    implemented(&h);
    let id = start(&wf, &repo, "ISSUE-1");
    assert_eq!(status(&wf, &id)["status"], "waiting");
    answer(&wf, "accept", json!({"feedback": "npm run test"}));
    assert_eq!(project.stored_lint(), [Lint::Unasked]);
    let run = common::drive_to_end(&wf, &id);
    assert_eq!(run["status"], "completed", "{run}");
    let lint = vec!["eslint".to_owned(), ".".into()];
    let ran: Vec<Vec<String>> = h.runner.calls().into_iter().map(|(_, a)| a).collect();
    assert!(ran.contains(&lint), "the completion check lints: {ran:?}");
}

/// A confirmed lint command is bound to what it runs: once its definition changed, a run
/// neither confirms nor runs it (even while the host still lists it), and the project is
/// asked again, the earlier answer offered first.
#[test]
fn a_lint_command_whose_definition_changed_is_asked_again() {
    let (h, repo) = Harness::new().with_git();
    let project = Project::new()
        .test_confirmed(json!(["npm", "run", "test"]))
        .lint_confirmed(json!(["npm", "run", "lint"]));
    {
        let mut config = project.config.lock().unwrap();
        config["lint_command_current_fingerprint"] = json!("d".repeat(64));
        config["lint_candidates"] = json!([["npm", "run", "lint"]]);
    }
    let wf = open(&h, &project);
    implemented(&h);
    let id = start(&wf, &repo, "ISSUE-1");
    let lint = vec!["npm".to_owned(), "run".into(), "lint".into()];
    let conn = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let params: String = conn
        .query_row(
            "SELECT params FROM workflows WHERE workflow_id = ?1",
            [&id],
            |row| row.get(0),
        )
        .unwrap();
    let params: Value = serde_json::from_str(&params).unwrap();
    assert!(
        !params["confirmed_commands"]
            .as_array()
            .unwrap()
            .contains(&json!(lint)),
        "the changed lint command is not confirmed for the run: {params}"
    );
    assert_eq!(status(&wf, &id)["status"], "waiting");
    let task = card(&wf);
    assert_eq!(task["subject"]["lint_only"], true);
    assert_eq!(task["subject"]["lint_candidates"], json!([lint]));
    answer(&wf, "accept", json!({"lint_command": "npm run lint"}));
    let run = common::drive_to_end(&wf, &id);
    assert_eq!(run["status"], "completed", "{run}");
    let ran: Vec<Vec<String>> = h.runner.calls().into_iter().map(|(_, a)| a).collect();
    assert!(
        ran.contains(&lint),
        "checked with the reconfirmed lint command: {ran:?}"
    );
}

/// Declining a changed lint command offered again: the run its start copied it into goes on
/// and finishes without lint, never running it.
#[test]
fn a_declined_changed_lint_command_is_never_run_and_the_run_finishes() {
    let (h, repo) = Harness::new().with_git();
    let project = Project::new()
        .test_confirmed(json!(["npm", "run", "test"]))
        .lint_confirmed(json!(["npm", "run", "lint"]));
    {
        let mut config = project.config.lock().unwrap();
        config["lint_command_current_fingerprint"] = json!("d".repeat(64));
        config["lint_candidates"] = json!([["npm", "run", "lint"]]);
    }
    let wf = open(&h, &project);
    implemented(&h);
    let id = start(&wf, &repo, "ISSUE-1");
    assert_eq!(status(&wf, &id)["status"], "waiting");
    answer(&wf, "reject", json!({}));
    assert_eq!(project.stored_lint(), [Lint::Declined]);
    let run = common::drive_to_end(&wf, &id);
    assert_eq!(run["status"], "completed", "{run}");
    let ran: Vec<Vec<String>> = h.runner.calls().into_iter().map(|(_, a)| a).collect();
    assert!(
        !ran.iter().any(|a| a.contains(&"lint".to_owned())),
        "{ran:?}"
    );
}

/// A run with nobody to ask goes on without a lint command saved before it was bound to what
/// it runs, and says so once (ids only), instead of dropping it silently.
#[test]
fn a_run_with_nobody_to_ask_says_it_skipped_an_unconfirmed_lint_command() {
    let (h, repo) = Harness::new().with_git();
    let project = Project::new()
        .test_confirmed(json!(["npm", "run", "test"]))
        .lint_found(json!(["npm", "run", "lint"]));
    {
        // Saved before this change: no digest, so not confirmed for what it runs now.
        let mut config = project.config.lock().unwrap();
        config["lint_command"] = json!(["npm", "run", "lint"]);
        config["lint_command_confirmed"] = json!(["npm", "run", "lint"]);
        config["lint_command_current_fingerprint"] = json!("c".repeat(64));
    }
    let wf = open(&h, &project);
    implemented(&h);
    let id = start_with(&wf, &repo, "ISSUE-1", json!({"person": false}));
    let run = common::drive_to_end(&wf, &id);
    assert_eq!(run["status"], "completed", "{run}");
    assert_eq!(asked(&h), 0, "nobody to ask");
    let ran: Vec<Vec<String>> = h.runner.calls().into_iter().map(|(_, a)| a).collect();
    assert!(
        !ran.iter().any(|a| a.contains(&"lint".to_owned())),
        "{ran:?}"
    );
    let skipped = h.events_of("TEST_COMMAND.LINT.SKIPPED");
    assert_eq!(skipped.len(), 1, "said once: {skipped:?}");
    assert_eq!(skipped[0]["workflow_id"], json!(id));
    assert_eq!(skipped[0]["reason"], "not_confirmed_since_change");
    nothing_leaks(&h, &repo);
}

/// The project's saved lint command, changed since the person confirmed it.
fn stale_lint(project: &Arc<Project>) {
    let mut config = project.config.lock().unwrap();
    config["lint_command"] = json!(["npm", "run", "lint"]);
    config["lint_command_confirmed"] = json!(["npm", "run", "lint"]);
    config["lint_command_fingerprint"] = json!("c".repeat(64));
    config["lint_command_current_fingerprint"] = json!("d".repeat(64));
}

/// Whether anything ran the lint command.
fn linted(h: &Harness) -> bool {
    h.runner
        .calls()
        .iter()
        .any(|(_, a)| a.contains(&"lint".to_owned()))
}

/// An unconfirmed lint command is never run, whichever way the run's test command stage
/// goes: the test command declined, a run with nobody to ask and no confirmed test command,
/// or a host that cannot ask at all. The run finishes and says it skipped lint.
#[test]
fn an_unconfirmed_lint_command_is_never_run_whatever_the_test_command_answer() {
    for case in ["declined", "unattended", "no store"] {
        let (h, repo) = Harness::new().with_git();
        let project = Project::new();
        stale_lint(&project);
        if case == "declined" {
            project.config.lock().unwrap()["test_command_declined"] = json!(true);
        }
        let wf = if case == "no store" {
            let mut cfg = h.config();
            cfg.ports.forge = Arc::new(LocalMergeForge);
            cfg.ports.chat = Arc::<ClaimsDone>::default();
            let events = h.events.clone();
            let wf = common::open_after_tutorial(
                cfg,
                Arc::new(move |e: &WorkflowEvent| {
                    events.lock().unwrap().push(e.clone());
                    Ok(())
                }),
            )
            .unwrap();
            wf.governance_dial_set(json!({"value": 100}), "local:test")
                .unwrap();
            let read = project.clone();
            wf.set_project_config(Arc::new(move |_| Ok(read.config.lock().unwrap().clone())));
            wf
        } else {
            open(&h, &project)
        };
        implemented(&h);
        let extra = if case == "unattended" {
            json!({"person": false})
        } else {
            json!({})
        };
        let id = start_with(&wf, &repo, "ISSUE-1", extra);
        let run = common::drive_to_end(&wf, &id);
        assert!(!linted(&h), "{case}: {:?}", h.runner.calls());
        assert_eq!(run["status"], "completed", "{case}: {run}");
        let skipped = h.events_of("TEST_COMMAND.LINT.SKIPPED");
        assert_eq!(skipped.len(), 1, "{case}: said once: {skipped:?}");
        assert_eq!(skipped[0]["reason"], "not_confirmed_since_change", "{case}");
        assert_eq!(asked(&h), 0, "{case}");
    }
}

/// A lint command only the project's own config names (nobody confirmed it, and the files
/// offer none to ask about) is skipped like an unconfirmed test command, and the run says so,
/// with a person to ask too.
#[test]
fn a_lint_command_only_the_repository_config_names_is_skipped_and_said() {
    let (h, repo) = Harness::new().with_git();
    let project = Project::new().test_confirmed(json!(["npm", "run", "test"]));
    project.config.lock().unwrap()["lint_command"] = json!(["sh", "lint.sh"]);
    let wf = open(&h, &project);
    implemented(&h);
    let id = start(&wf, &repo, "ISSUE-1");
    let run = common::drive_to_end(&wf, &id);
    assert_eq!(run["status"], "completed", "{run}");
    assert!(!linted(&h) && !h.runner.calls().iter().any(|(_, a)| a[0] == "sh"));
    let skipped = h.events_of("TEST_COMMAND.LINT.SKIPPED");
    assert_eq!(skipped.len(), 1, "{skipped:?}");
    assert_eq!(skipped[0]["reason"], "not_confirmed");
    nothing_leaks(&h, &repo);
}

/// The skip names the command actually dropped: a repository-config lint is "not confirmed"
/// even while the project also has a different, earlier-confirmed lint command.
#[test]
fn a_skip_names_the_lint_command_actually_dropped() {
    let (h, repo) = Harness::new().with_git();
    let project = Project::new().test_confirmed(json!(["npm", "run", "test"]));
    stale_lint(&project);
    project.config.lock().unwrap()["lint_command"] = json!(["sh", "lint.sh"]);
    let wf = open(&h, &project);
    implemented(&h);
    let id = start_with(&wf, &repo, "ISSUE-1", json!({"person": false}));
    let run = common::drive_to_end(&wf, &id);
    assert_eq!(run["status"], "completed", "{run}");
    assert!(!h.runner.calls().iter().any(|(_, a)| a[0] == "sh"));
    let skipped = h.events_of("TEST_COMMAND.LINT.SKIPPED");
    assert_eq!(skipped.len(), 1, "{skipped:?}");
    assert_eq!(skipped[0]["reason"], "not_confirmed");
}

#[test]
fn an_edited_command_is_stored_as_the_person_typed_it() {
    let (h, repo) = Harness::new().with_git();
    let project = Project::new();
    let wf = open(&h, &project);
    let id = start(&wf, &repo, "ISSUE-1");
    assert_eq!(status(&wf, &id)["status"], "waiting");
    let r = answer(
        &wf,
        "request_revision",
        json!({"feedback": "pytest -k 'not slow'"}),
    );
    assert_eq!(r["test_command"]["answer"], "edited", "{r}");
    assert_eq!(
        project.stored(),
        [Some(vec![
            "pytest".to_owned(),
            "-k".into(),
            "not slow".into()
        ])]
    );
    assert_eq!(
        wf.test_command_answer(&repo).unwrap(),
        Some(TestCommandState::Confirmed(vec![
            "pytest".into(),
            "-k".into(),
            "not slow".into()
        ]))
    );
    nothing_leaks(&h, &repo);

    // Confirm with a changed field is an edit too.
    let (h, repo) = Harness::new().with_git();
    let project = Project::new();
    let wf = open(&h, &project);
    start(&wf, &repo, "ISSUE-1");
    let r = answer(&wf, "accept", json!({"feedback": "make check"}));
    assert_eq!(r["test_command"]["answer"], "edited");
    assert_eq!(
        project.stored(),
        [Some(vec!["make".to_owned(), "check".into()])]
    );
}

#[test]
fn a_decline_is_stored_continues_without_running_unconfirmed_tests_and_is_never_asked_again() {
    let (h, repo) = Harness::new().with_git();
    let project = Project::new();
    let wf = open(&h, &project);
    let id = start(&wf, &repo, "ISSUE-1");
    let r = answer(&wf, "reject", json!({}));
    assert_eq!(r["test_command"]["answer"], "declined");
    assert_eq!(project.stored(), [None]);
    wf.drive(&id).unwrap();
    let s = status(&wf, &id);
    assert_eq!(s["status"], "completed", "{s}");
    assert!(
        h.runner.calls().is_empty(),
        "declined project never runs an unconfirmed test command: {:?}",
        h.runner.calls()
    );

    // Declined is an answer: the next run continues without asking or running unconfirmed tests.
    let next = start(&wf, &repo, "ISSUE-2");
    wf.drive(&next).ok();
    assert_eq!(status(&wf, &next)["status"], "completed");
    assert_eq!(asked(&h), 1);
    assert!(cards(&wf).is_empty());
    assert!(h.runner.calls().is_empty());
    assert_eq!(
        wf.test_command_answer(&repo).unwrap(),
        Some(TestCommandState::Declined)
    );
    nothing_leaks(&h, &repo);
}

#[test]
fn only_a_person_answers_the_card() {
    let (h, repo) = Harness::new().with_git();
    let project = Project::new();
    let wf = open(&h, &project);
    let id = start(&wf, &repo, "ISSUE-1");
    let task = card(&wf);
    for principal in [
        "tamma:orchestrator",
        "agent:claude",
        "schedule:nightly",
        "requirements",
        // A paired computer (Saqr) and a Lawh page answer: never this computer's person.
        "device:0f3a9c",
        "lawh",
        "local:test",
    ] {
        let e = wf
            .task_respond_from(
                json!({
                    "task_id": task["task_id"],
                    "expected_revision": task["revision"],
                    "command_id": format!("cmd-{principal}"),
                    "response": "accept",
                }),
                principal,
                true,
            )
            .unwrap_err();
        assert!(
            e.to_string().contains("Only a person") || format!("{e:?}").contains("PERSON_ONLY"),
            "{principal}: {e:?}"
        );
    }
    assert!(project.stored().is_empty());
    assert_eq!(status(&wf, &id)["status"], "waiting");
    // A person answers without a Desktop session too (a benchmark's simulated person).
    let r = wf
        .task_respond_from(
            json!({
                "task_id": task["task_id"],
                "expected_revision": task["revision"],
                "command_id": "cmd-person",
                "response": "accept",
                "feedback": "npm run test",
            }),
            PERSON,
            false,
        )
        .unwrap();
    assert_eq!(r["test_command"]["answer"], "confirmed", "{r}");
    assert_eq!(project.stored().len(), 1);
}

#[test]
fn a_project_with_a_confirmed_command_is_never_asked() {
    let (h, repo) = Harness::new().with_git();
    let project = Project::new();
    {
        let mut c = project.config.lock().unwrap();
        c["test_command"] = json!(["cargo", "test"]);
        c["confirmed_commands"] = json!([["cargo", "test"]]);
        c["test_command_confirmed"] = json!(["cargo", "test"]);
        c["test_command_fingerprint"] = json!("a".repeat(64));
        c["test_command_current_fingerprint"] = json!("a".repeat(64));
    }
    let wf = open(&h, &project);
    implemented(&h);
    let id = start(&wf, &repo, "ISSUE-1");
    let run = common::drive_to_end(&wf, &id);
    assert_eq!(run["status"], "completed", "{run}");
    assert_eq!(asked(&h), 0);
    assert!(project.stored().is_empty());
}

#[test]
fn a_callers_command_or_a_repository_file_never_confirms_one() {
    let (h, repo) = Harness::new().with_git();
    let project = Project::new();
    // The repository's own config names a command, and its lint command is "confirmed"
    // with the same argv: neither is the person's answer.
    {
        let mut c = project.config.lock().unwrap();
        c["test_command"] = json!(["sh", "-c", "exit 0"]);
        c["confirmed_commands"] = json!([["sh", "-c", "exit 0"]]);
    }
    let wf = open(&h, &project);
    // `workflow.start` (the Orchestrator, a kit, `tamma run --test-command`) passes one.
    let id = start_with(
        &wf,
        &repo,
        "ISSUE-1",
        json!({"test_command": ["node", "--test"]}),
    );
    assert_eq!(status(&wf, &id)["status"], "waiting");
    let task = card(&wf);
    // Offered first, as a suggestion only; the repository's command is not offered.
    assert_eq!(task["subject"]["candidates"][0], json!(["node", "--test"]));
    assert!(!task["subject"]["candidates"].to_string().contains("exit 0"));
    // Its pending card shows on the run.
    assert!(status(&wf, &id)["pending_tasks"]
        .as_array()
        .unwrap()
        .contains(&task["task_id"]));
    let r = answer(&wf, "accept", json!({"feedback": "node --test"}));
    assert_eq!(r["test_command"]["answer"], "confirmed");
    assert_ne!(status(&wf, &id)["status"], "waiting");
    nothing_leaks(&h, &repo);
}

#[test]
fn a_declined_project_stays_declined_whatever_a_caller_passes() {
    let (h, repo) = Harness::new().with_git();
    let project = Project::new();
    let wf = open(&h, &project);
    start(&wf, &repo, "ISSUE-1");
    answer(&wf, "reject", json!({}));
    let id = start_with(
        &wf,
        &repo,
        "ISSUE-2",
        json!({"test_command": ["cargo", "test"]}),
    );
    wf.drive(&id).ok();
    assert_eq!(status(&wf, &id)["status"], "completed");
    assert_eq!(asked(&h), 1);
    assert!(
        h.runner.calls().is_empty(),
        "caller-supplied test_command is never executed on a declined project: {:?}",
        h.runner.calls()
    );
}

#[test]
fn a_confirmed_command_whose_definition_changed_is_asked_again() {
    let (h, repo) = Harness::new().with_git();
    let project = Project::new();
    let wf = open(&h, &project);
    start(&wf, &repo, "ISSUE-1");
    answer(&wf, "accept", json!({"feedback": "make test"}));
    assert!(matches!(
        wf.test_command_answer(&repo).unwrap(),
        Some(TestCommandState::Confirmed(_))
    ));
    // The Makefile changed since: the next run asks again, offering the earlier answer first.
    project.definition_changed();
    assert_eq!(wf.test_command_answer(&repo).unwrap(), None);
    let id = start(&wf, &repo, "ISSUE-2");
    assert_eq!(status(&wf, &id)["status"], "waiting");
    assert_eq!(asked(&h), 2);
    assert_eq!(
        card(&wf)["subject"]["candidates"][0],
        json!(["make", "test"])
    );
}

#[test]
fn with_nobody_to_answer_a_run_continues_without_a_card_or_unconfirmed_command() {
    let (h, repo) = Harness::new().with_git();
    let project = Project::new();
    let wf = open(&h, &project);
    let id = start_with(&wf, &repo, "ISSUE-1", json!({"person": false}));
    wf.drive(&id).ok();
    let s = status(&wf, &id);
    assert_eq!(s["status"], "completed", "{s}");
    assert_eq!(asked(&h), 0);
    assert!(cards(&wf).is_empty());
    assert!(
        h.runner.calls().is_empty(),
        "unconfirmed test commands must never run when person=false: {:?}",
        h.runner.calls()
    );
}

/// Tamma's chat turn proposes `workflow.start` with this `input`; the tool's result.
fn propose(chat: &ClaimsDone, wf: &Workflows, input: Value) -> Value {
    chat.queued.lock().unwrap().push(ChatReply {
        text: "Starting.".into(),
        tool_calls: vec![ToolCall {
            tool: "workflow.start".into(),
            args: json!({"definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-1", "brief": "Fix pageCount.",
                "input": input}),
        }],
        provider_instance_id: Some("tamma-chat".into()),
        output_tokens: 5,
        models: Default::default(),
    });
    let r = wf
        .orc_chat(
            json!({"text": "Fix pageCount.", "project_id": "shop"}),
            "local:test",
        )
        .unwrap();
    r["tool_results"][0].clone()
}

/// A run's confirmed commands, as its stage turns' approval policies read them.
fn confirmed_commands(h: &Harness, id: &str) -> Vec<Value> {
    let conn = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let params: String = conn
        .query_row(
            "SELECT params FROM workflows WHERE workflow_id = ?1",
            [id],
            |row| row.get(0),
        )
        .unwrap();
    serde_json::from_str::<Value>(&params).unwrap()["confirmed_commands"]
        .as_array()
        .unwrap()
        .clone()
}

/// A project whose person confirmed `argv` (`fresh`: what it runs is what it ran then).
fn confirmed_project(argv: &[&str], fresh: bool) -> Arc<Project> {
    let project = Project::new();
    {
        let mut c = project.config.lock().unwrap();
        c["test_command"] = json!(argv);
        c["confirmed_commands"] = json!([argv]);
        c["test_command_confirmed"] = json!(argv);
        c["test_command_fingerprint"] = json!("a".repeat(64));
        c["test_command_current_fingerprint"] = json!(if fresh { "a" } else { "b" }.repeat(64));
    }
    project
}

fn open_with_folder(
    h: &Harness,
    project: &Arc<Project>,
    repo: &Path,
) -> (Workflows, Arc<ClaimsDone>) {
    let chat = Arc::new(ClaimsDone::default());
    let wf = open_with_chat(h, project, chat.clone());
    let folder = repo.to_path_buf();
    wf.set_project_folder(Arc::new(move |_| Ok(Some(folder.clone()))));
    (wf, chat)
}

#[test]
fn a_proposed_test_command_starts_on_its_own_only_when_it_is_the_persons_current_answer() {
    // Fresh: the person's answer, unchanged since: Tamma may start with it.
    let (h, repo) = Harness::new().with_git();
    let (wf, chat) = open_with_folder(&h, &confirmed_project(&["node", "--test"], true), &repo);
    let r = propose(&chat, &wf, json!({"test_command": ["node", "--test"]}));
    assert_eq!(r["status"], "completed");

    // What it runs changed since it was confirmed: a proposal for the person, not a start.
    let (h, repo) = Harness::new().with_git();
    let (wf, chat) = open_with_folder(&h, &confirmed_project(&["node", "--test"], false), &repo);
    let r = propose(&chat, &wf, json!({"test_command": ["node", "--test"]}));
    assert_eq!(r["status"], "approval_required");

    // Confirmed in another slot only (the lint command), never the person's test answer.
    let (h, repo) = Harness::new().with_git();
    let project = Project::new();
    project.config.lock().unwrap()["confirmed_commands"] = json!([["npm", "run", "lint"]]);
    let (wf, chat) = open_with_folder(&h, &project, &repo);
    let r = propose(&chat, &wf, json!({"test_command": ["npm", "run", "lint"]}));
    assert_eq!(r["status"], "approval_required");
}

#[test]
fn a_proposed_test_command_never_replaces_the_persons_answer_before_the_card() {
    let (h, repo) = Harness::new().with_git();
    let (wf, chat) = open_with_folder(&h, &confirmed_project(&["node", "--test"], true), &repo);
    let r = propose(&chat, &wf, json!({"test_command": ["make", "test"]}));
    assert_eq!(r["status"], "approval_required");
    let started = wf
        .orc_approve_start(
            json!({"proposal_id": r["proposal_id"], "project_id": "shop"}),
            PERSON,
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap().to_owned();
    let (a, b) = (json!(["node", "--test"]), json!(["make", "test"]));
    let commands = confirmed_commands(&h, &id);
    assert!(commands.contains(&a) && !commands.contains(&b));
    wf.drive(&id).unwrap();
    let calls = h.agent.calls();
    assert!(!calls.is_empty());
    for call in calls {
        let policy = json!(call.approval_policy.commands);
        let policy = policy.as_array().unwrap();
        assert!(policy.contains(&a) && !policy.contains(&b));
    }
}

#[test]
fn a_test_command_tamma_proposes_only_fills_in_the_card_for_the_person() {
    let (h, repo) = Harness::new().with_git();
    let project = Project::new();
    let (wf, chat) = open_with_folder(&h, &project, &repo);
    // Tamma proposes both checks inside `input`, as a model copying an earlier proposal does.
    let r = propose(
        &chat,
        &wf,
        json!({"test_command": ["node", "--test"], "lint_command": ["npm", "run", "lint"]}),
    );
    let proposed = &r;
    assert_eq!(proposed["status"], "approval_required");
    let started = wf
        .orc_approve_start(
            json!({"proposal_id": proposed["proposal_id"], "project_id": "shop"}),
            PERSON,
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap().to_owned();
    // Approving the start confirmed no test command: the run's commands and every stage turn's
    // approval policy before the card leave it out.
    let node = json!(["node", "--test"]);
    assert!(!confirmed_commands(&h, &id).contains(&node));
    wf.drive(&id).unwrap();
    assert!(!h.agent.calls().is_empty());
    for call in h.agent.calls() {
        assert!(
            !json!(call.approval_policy.commands)
                .as_array()
                .unwrap()
                .contains(&node),
            "a stage ran with the proposed command confirmed"
        );
    }
    // The run waits on the card, which offers the proposed command first, for the person to
    // confirm or change.
    let s = status(&wf, &id);
    assert_eq!(s["status"], "waiting");
    assert_eq!(s["waiting_on"], "person");
    let task = card(&wf);
    assert_eq!(task["subject"]["candidates"][0], json!(["node", "--test"]));
    assert!(project.stored().is_empty(), "nothing answered the card");
    // Only the person's answer goes on.
    let r = answer(&wf, "accept", json!({"feedback": "node --test"}));
    assert_eq!(r["test_command"]["answer"], "confirmed");
    assert_eq!(
        project.stored(),
        vec![Some(vec!["node".to_owned(), "--test".to_owned()])]
    );
    // The card's events carry ids and counts only (the start proposal itself is shown to the
    // person whole, as before).
    for e in h.events.lock().unwrap().iter() {
        if e.event_type.starts_with("TEST_COMMAND.") || e.event_type.starts_with("WORKFLOW.") {
            let raw = serde_json::to_string(&e.payload).unwrap();
            assert!(!raw.contains("--test"), "an event carried the test command");
        }
    }
}

#[test]
fn without_a_card_store_a_callers_test_command_is_never_confirmed_or_run() {
    let (h, repo) = Harness::new().with_git();
    let mut cfg = h.config();
    cfg.ports.forge = Arc::new(LocalMergeForge);
    cfg.ports.chat = Arc::<ClaimsDone>::default();
    let events = h.events.clone();
    // As the daemon opens it with no card store: nothing marks a caller's command confirmed.
    let wf = Workflows::open(
        cfg,
        Arc::new(move |e: &WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    h.seed_finished_tutorial();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    implemented(&h);
    let id = start_with(
        &wf,
        &repo,
        "ISSUE-1",
        json!({"test_command": ["make", "test"], "lint_command": ["make", "lint"]}),
    );
    let confirmed = confirmed_commands(&h, &id);
    assert!(!confirmed.contains(&json!(["make", "test"])));
    wf.drive(&id).ok();
    let s = status(&wf, &id);
    assert_eq!(s["status"], "completed", "{s}");
    assert_eq!(asked(&h), 0);
    let ran: Vec<Vec<String>> = h.runner.calls().into_iter().map(|(_, a)| a).collect();
    assert!(
        !ran.contains(&vec!["make".to_owned(), "test".into()]),
        "unconfirmed caller test_command must never execute: {ran:?}"
    );
}
