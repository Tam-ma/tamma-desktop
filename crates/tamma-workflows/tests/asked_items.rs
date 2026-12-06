//! What the person asked for is kept, item by item, from their own messages to the end.
//!
//! The roombook run (v0.1.46) merged work without "move a booking to another room": the run
//! took only the person's last chat message as the request, the requirements put the room
//! change out of scope, the plan and the delivered SPEC.md followed them, and the completion
//! check compared the work against a list that had already lost it. These tests use that
//! request, word for word.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use common::{git, Harness};
use serde_json::{json, Value};
use tamma_workflows::asked::{self, Source, SourceKind};
use tamma_workflows::documents::DocumentTypeKey as K;
use tamma_workflows::ports::{
    ChatModel, ChatReply, ChatRequest, EffectRequest, Forge, ImplementPhase, PortError, ToolCall,
};
use tamma_workflows::requirements::stages::{RequirementsModel, RequirementsTurn};
use tamma_workflows::{WorkflowEvent, Workflows};

/// The person's request, as they sent it.
const REQUEST: &str = "# Move a booking instead of cancelling and re-booking\n\n## Context\nRoombook can book, repeat and cancel, but it cannot move a meeting. People cancel and book again, and somebody else often takes the slot in between. Recurring meetings are worse: they rebuild the whole series. Everyone who subscribes to a room's calendar feed (.ics) then sees the meeting vanish and a new one appear, and loses the reminders and notes they had on it. Separately, the ops team reported two bugs with the London room, our 24-hour night desk.\n\n## Goals\n- Move a booking from the page to another time, another day or another room. That includes recurring meetings.\n- A moved meeting keeps its length.\n- The new time is entered in the new room's local time, like everything else in Roombook.\n\n## Bugs reported\n1. **Night of 25 October (the clocks went back in London).** The ops team books the London room by the API, in UTC. Their 00:30–01:30 UTC booking was accepted, and so was another team's 01:00–01:30 UTC booking: two teams were in the room at once. The same night, a booking for 01:00–02:00 UTC was refused as \"already booked\", although the room was empty then.\n2. **London room, end of the day.** The last half hour (23:30–00:00) can never be booked: the page says \"a booking must not span two days\". The ops team's weekly 23:00–00:00 handover can't be booked as a series either.\n\n## Constraints\n- Everything that works today keeps working: no double booking, crash safety, room-local times, the strict RFC 5545 feed, old data files.\n- A moved meeting is the same meeting in people's calendars. Their calendar must update it in place, not show it twice or drop it and add a new one.\n- A moved meeting that belongs to a series is still part of that series. \"Cancel the whole series\" cancels it too.\n- Moving must never double-book, and must never lose the original meeting. That holds when somebody books the new slot at the same moment, and when the server crashes right after a move was confirmed.\n- Follow CONTRIBUTING.md (labels and data-testid for new controls, tests, no packages).\n\n## Acceptance criteria\n- From the page I can pick a booking and move it to a free time, day or room. The page then shows it at its new place and says so.\n- A move that can't be done changes nothing, and the page says why.\n- The room feeds show the moved meeting at its new time. After a room change it is in the new room's feed and gone from the old one's.\n- Both reported bugs are fixed, with tests that would have caught them.\n- At least 5 new node:test tests.\n\n## Open questions\n- When I move one meeting of a recurring series, what happens to the others?\n- If some of the new times are taken or outside opening hours, what should happen?";

/// The person's answer to Tamma's questions in the chat, as they sent it.
const FOLLOW_UP: &str = "For a recurring meeting, ask: \"this one\" or \"this and following\". \"This and following\" shifts every later meeting by the same amount, the same number of days and the same new local start time, and they all stay in the one series. If any new time is taken or outside opening hours, refuse the whole move, say which dates, and leave everything as it was. Yes, use npm run test and npm run lint as the checks.";

const TICKET_ID: &str = "msg-ticket";
const ANSWER_ID: &str = "msg-answer";

/// What the requirements, the plan and SPEC.md said in the roombook run.
const OUT_OF_SCOPE: &str = "Moving a booking to a different room";
const PLAN_SAYS: &str = "Out of scope, per the approved requirements: moving to another room, changing the title, and RRULE in the feed.";
const SPEC_SAYS: &str = "## Moving a booking: `PATCH /api/bookings/:id`\n\nBody: `{ \"start\": \"...\", \"end\": \"...\", \"scope\": \"one\" | \"following\" }`. `start` and `end` are the\nnew times, ISO 8601 date-times with an offset or `Z`, in the same room (moving to another room\nis not supported).\n";

fn sources() -> Vec<Source> {
    vec![
        Source {
            id: TICKET_ID.into(),
            kind: SourceKind::Message,
            text: REQUEST.into(),
        },
        Source {
            id: ANSWER_ID.into(),
            kind: SourceKind::Message,
            text: FOLLOW_UP.into(),
        },
    ]
}

/// The asked items of the request, as the run builds them.
fn ledger() -> asked::Ledger {
    asked::build(&sources())
}

/// The id of "move a booking … to another room".
fn room_id() -> String {
    ledger()
        .items
        .iter()
        .find(|i| i.quote.contains("another room"))
        .expect("the room goal is an asked item")
        .id
        .clone()
}

fn all_ids() -> Vec<String> {
    ledger().items.iter().map(|i| i.id.clone()).collect()
}

// ---------------------------------------------------------------------------------------
// A scripted requirements model.

#[derive(Debug, Default)]
struct ReqModel {
    replies: Mutex<HashMap<String, VecDeque<Value>>>,
    turns: Mutex<Vec<RequirementsTurn>>,
}

impl ReqModel {
    fn push(&self, stage: &str, reply: Value) {
        self.replies
            .lock()
            .unwrap()
            .entry(stage.into())
            .or_default()
            .push_back(reply);
    }

    fn prompts(&self, stage: &str) -> Vec<String> {
        self.turns
            .lock()
            .unwrap()
            .iter()
            .filter(|t| t.stage == stage)
            .map(|t| t.prompt.clone())
            .collect()
    }
}

impl RequirementsModel for ReqModel {
    fn turn(&self, turn: &RequirementsTurn) -> Result<String, PortError> {
        self.turns.lock().unwrap().push(turn.clone());
        let reply = self
            .replies
            .lock()
            .unwrap()
            .get_mut(&turn.stage)
            .and_then(VecDeque::pop_front)
            .unwrap_or_else(|| match turn.stage.as_str() {
                "assess" => json!({"score": 0.1, "confidence": 0.9, "rationale": "Clear.", "ambiguities": []}),
                _ => write_reply(&all_ids(), &[]),
            });
        Ok(reply.to_string())
    }
}

/// A requirements document whose one criterion delivers `asks`, with `out_of_scope`.
fn write_reply(asks: &[String], out_of_scope: &[&str]) -> Value {
    json!({"issueId": "local", "criteria": [
        {"id": "AC-1", "form": "checklist", "statement": "Bookings move as the person asked.", "asks": asks},
    ], "summary": "Move a booking, and fix the two London room bugs.", "outOfScope": out_of_scope, "assumptions": []})
}

fn without_room() -> Vec<String> {
    let room = room_id();
    all_ids().into_iter().filter(|i| *i != room).collect()
}

// ---------------------------------------------------------------------------------------
// A completion check that marks every source done and records what it was given.

#[derive(Debug, Default)]
struct CompletionChat {
    sources: Mutex<Vec<Vec<String>>>,
}

impl ChatModel for CompletionChat {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        let (_, raw) = req
            .prompt
            .split_once("Evidence:\n")
            .ok_or_else(|| PortError::fatal("not a completion check"))?;
        let evidence: Value = serde_json::from_str(raw).unwrap();
        let sources: Vec<String> = evidence["sources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap_or_default().to_owned())
            .collect();
        self.sources.lock().unwrap().push(sources.clone());
        let groups: Vec<Value> = sources
            .iter()
            .map(|s| json!([{"text": s, "done": true}]))
            .collect();
        let tasks: Vec<bool> = evidence["plan_tasks"]
            .as_array()
            .map(|t| vec![true; t.len()])
            .unwrap_or_default();
        let goal = if evidence.get("deliverable").is_some() {
            "document"
        } else {
            "local_merge"
        };
        Ok(ChatReply {
            model: None,
            text: json!({"landing_goal": goal, "sources": groups, "tasks": tasks}).to_string(),
            tool_calls: vec![],
            provider_instance_id: Some("tamma-chat".into()),
            output_tokens: 8,
        })
    }
}

impl CompletionChat {
    fn last_sources(&self) -> Vec<String> {
        self.sources
            .lock()
            .unwrap()
            .last()
            .cloned()
            .unwrap_or_default()
    }
}

/// A local forge that merges into the base branch.
#[derive(Debug)]
struct MergeForge(Arc<tamma_git::Workspace>);

impl Forge for MergeForge {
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
        let tree = git(repo, &["rev-parse", &format!("{head}^{{tree}}")]);
        self.0
            .materialize_commit(req.worktree_id.as_deref().unwrap(), head, &tree)
            .unwrap();
        git(repo, &["merge", "--ff-only", head]);
        Ok(json!({"mode": "local", "merged": true, "base": "main", "head": head}))
    }
}

// ---------------------------------------------------------------------------------------
// Harness.

struct Run {
    h: Harness,
    wf: Workflows,
    model: Arc<ReqModel>,
    chat: Arc<CompletionChat>,
}

fn open(h: Harness) -> Run {
    let model = Arc::new(ReqModel::default());
    let chat = Arc::new(CompletionChat::default());
    let mut cfg = h.config();
    cfg.ports.requirements = model.clone();
    cfg.ports.chat = chat.clone();
    cfg.requirements.gate_work = true;
    if let Some(ws) = &h.workspace {
        cfg.ports.forge = Arc::new(MergeForge(ws.clone()));
    }
    let events = h.events.clone();
    let wf = common::open_after_tutorial(
        cfg,
        Arc::new(move |e: &WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf.confirm_caller_test_commands_for_tests();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    Run { h, wf, model, chat }
}

impl Run {
    /// Starts the person's request (both messages) as `definition`; returns (work, run).
    fn start(&self, definition: &str, repo: Option<&std::path::Path>) -> (String, String) {
        let mut params = json!({
            "definition_id": definition, "project_id": "proj", "title": "Move a booking",
            "input": {
                "original_request": format!("{REQUEST}\n\n{FOLLOW_UP}"),
                "request_messages": [{"id": TICKET_ID, "text": REQUEST}, {"id": ANSWER_ID, "text": FOLLOW_UP}],
            },
            "requirements": {"origin": "chat", "request_id": ANSWER_ID},
        });
        if let Some(repo) = repo {
            params["repo_path"] = json!(repo.to_string_lossy());
            params["test_command"] = json!(["cargo", "test"]);
            self.wf.set_project_config(Arc::new(|_| {
                Ok(json!({"test_command": ["cargo", "test"], "confirmed_commands": [["cargo", "test"]]}))
            }));
        }
        // The person approves the requirements themselves; then the work runs on its own.
        self.dial(0);
        let s = self.wf.workflow_start(params, "local:test").unwrap();
        let work = s["workflow_id"].as_str().unwrap().to_owned();
        let runs = self
            .wf
            .requirements_list(json!({"open_only": false}))
            .unwrap();
        let run = runs["runs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["work_workflow_id"] == work.as_str())
            .unwrap()["run_id"]
            .as_str()
            .unwrap()
            .to_owned();
        (work, run)
    }

    fn dial(&self, value: u8) {
        self.wf
            .governance_dial_set(json!({"value": value}), "local:test")
            .unwrap();
    }

    fn requirements(&self, run: &str) -> Value {
        self.wf.requirements_get(json!({"run_id": run})).unwrap()
    }

    /// Approves the requirements waiting on the person.
    fn approve(&self, run: &str) {
        let r = self.requirements(run);
        assert_eq!(r["stage"], "approve", "{r}");
        self.dial(100);
        self.wf
            .requirements_respond(
                json!({"run_id": run, "wait_id": r["wait"]["wait_id"], "choice": "approve"}),
                "local:test",
            )
            .unwrap();
    }

    fn ledger(&self, work: &str) -> Value {
        let db = rusqlite::Connection::open(self.h.base.join("state/workflows/workflows.sqlite"))
            .unwrap();
        let raw: String = db
            .query_row(
                "SELECT response FROM receipts WHERE scope = 'inputs.kept.requirements.asked' AND command_id = ?1",
                [work],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&raw).unwrap()
    }

    fn status(&self, work: &str) -> Value {
        common::status(&self.wf, work)
    }

    fn repair_codes(&self, document_type: &str) -> Vec<String> {
        self.h
            .events_of("WORKFLOW.LIFECYCLE.REPAIR_REQUESTED")
            .iter()
            .filter(|e| e["document_type"] == document_type)
            .flat_map(|e| {
                e["violation_codes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|c| c.as_str().unwrap().to_owned())
                    .collect::<Vec<_>>()
            })
            .collect()
    }
}

fn room_item(ledger: &Value) -> Value {
    ledger["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["quote"].as_str().unwrap().contains("another room"))
        .cloned()
        .expect("the room goal is kept with the run")
}

// ---------------------------------------------------------------------------------------

/// A request is often two chat messages: the work, then the answers to Tamma's questions.
/// The run Tamma starts takes both, each with its id; the next request starts after it.
#[test]
fn a_start_after_tamma_asked_takes_every_message_of_the_request() {
    let h = Harness::new();
    let wf = h.open();
    h.chat.push(ChatReply {
        model: None,
        text: "Before I start: how should recurring meetings move?".into(),
        tool_calls: vec![],
        provider_instance_id: Some("scripted".into()),
        output_tokens: 5,
    });
    wf.orc_chat(json!({"text": REQUEST, "project_id": "proj"}), "local:test")
        .unwrap();
    let start = |issue: &str| ChatReply {
        model: None,
        text: "Starting.".into(),
        tool_calls: vec![ToolCall {
            tool: "workflow.start".into(),
            args: json!({"definition_id": "adl.triage", "issue_id": issue}),
        }],
        provider_instance_id: Some("scripted".into()),
        output_tokens: 5,
    };
    h.chat.push(start("ROOM-1"));
    let r = wf
        .orc_chat(
            json!({"text": FOLLOW_UP, "project_id": "proj"}),
            "local:test",
        )
        .unwrap();
    let started = r["tool_results"][0]["result"]["workflow_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{r}"))
        .to_owned();

    let db = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let person: Vec<String> = db
        .prepare("SELECT message_id FROM orc_messages WHERE kind = 'user' ORDER BY seq")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let params = |id: &str| -> Value {
        let raw: String = db
            .query_row(
                "SELECT params FROM workflows WHERE workflow_id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&raw).unwrap()
    };
    let input = &params(&started)["input"];
    let request = input["original_request"].as_str().unwrap();
    assert!(
        request.contains("another day or another room") && request.contains("this and following"),
        "the request is both messages: {request}"
    );
    let messages = input["request_messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2, "{input}");
    assert_eq!(messages[0]["id"], person[0].as_str());
    assert_eq!(messages[0]["text"], REQUEST);
    assert_eq!(messages[1]["id"], person[1].as_str());
    assert_eq!(messages[1]["text"], FOLLOW_UP);

    // The next request starts after that run: it does not carry the earlier messages.
    h.chat.push(start("ROOM-2"));
    let r = wf
        .orc_chat(
            json!({"text": "Also add a dark theme.", "project_id": "proj"}),
            "local:test",
        )
        .unwrap();
    let next = r["tool_results"][0]["result"]["workflow_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{r}"))
        .to_owned();
    let input = &params(&next)["input"];
    assert_eq!(input["original_request"], "Also add a dark theme.");
    assert_eq!(
        input["request_messages"].as_array().unwrap().len(),
        1,
        "{input}"
    );
}

/// The asked items come from the person's words, each traced to its message and quoted, and
/// "move to another room" is one of them. It reaches the requirements, the plan and the
/// completion check, which checks it on its own.
#[test]
fn move_to_another_room_is_asked_from_the_requirements_through_the_plan_to_the_completion_check() {
    let run = open(Harness::new());
    let (work, req) = run.start("adl.plan", None);

    // The requirements writer is told the item and lists it in a criterion.
    let ledger = run.ledger(&work);
    let room = room_item(&ledger);
    assert_eq!(room["source"], TICKET_ID, "{room}");
    assert_eq!(room["kind"], "message");
    assert_eq!(
        room["quote"],
        "Move a booking from the page to another time, another day or another room. That includes recurring meetings."
    );
    let room_id = room["id"].as_str().unwrap();
    let write = run.model.prompts("write");
    assert_eq!(write.len(), 1, "accepted the first time");
    assert!(write[0].contains(&format!("{room_id} (your message {TICKET_ID})")));
    // The answer in the chat is the person's too: its sentences are items.
    assert!(ledger["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["source"] == ANSWER_ID
            && i["quote"] == "Yes, use npm run test and npm run lint as the checks."));
    let doc = run.requirements(&req)["document"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(doc.contains(&format!("[asks {}", all_ids()[0])), "{doc}");
    assert!(doc.contains(room_id), "{doc}");
    let recorded = run.h.events_of("REQUIREMENTS.ASKED.RECORDED");
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0]["workflowId"], work.as_str());
    assert!(
        !recorded[0].to_string().contains("another room"),
        "events carry ids, not the person's words"
    );

    run.approve(&req);
    let s = run.status(&work);
    assert_eq!(s["status"], "completed", "{s}");
    assert!(run.repair_codes("plan").is_empty());
    // Planning was given the asked items.
    let plan_call = run
        .h
        .agent
        .calls()
        .into_iter()
        .find(|c| c.document_type == K::Plan)
        .unwrap();
    assert!(
        serde_json::to_string(&plan_call).unwrap().contains(room_id),
        "the plan step reads the asked items"
    );
    // The completion check checks each asked item, the room one among them.
    let sources = run.chat.last_sources();
    assert!(
        sources.iter().any(|s| s.starts_with(&format!("Asked item {room_id} "))
            && s.contains("another room")),
        "{sources:#?}"
    );
    let checked = run.h.events_of(tamma_workflows::completion::EVENT);
    let items = checked.last().unwrap()["asked_items"].to_string();
    assert!(items.contains("another room"), "{items}");
}

/// A requirements document that leaves the room change out, or puts it out of scope, goes
/// back to the writer naming it in the person's words.
#[test]
fn requirements_that_drop_the_room_or_put_it_out_of_scope_are_sent_back() {
    for out_of_scope in [vec![OUT_OF_SCOPE], vec![]] {
        let run = open(Harness::new());
        run.model
            .push("write", write_reply(&without_room(), &out_of_scope));
        run.model.push("write", write_reply(&all_ids(), &[]));
        let (work, req) = run.start("adl.plan", None);

        let write = run.model.prompts("write");
        assert_eq!(write.len(), 2, "the first document was sent back");
        let room = room_item(&run.ledger(&work));
        let room_id = room["id"].as_str().unwrap();
        assert!(write[1].contains(asked::RETRY_NOTE), "{}", write[1]);
        assert!(write[1].contains(&format!("{room_id} (your message {TICKET_ID})")));
        if let Some(said) = out_of_scope.first() {
            assert!(write[1].contains(said), "the note quotes the document");
        } else {
            assert!(write[1].contains("no acceptance criterion delivers it"));
        }
        let doc = run.requirements(&req)["document"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(!doc.contains(OUT_OF_SCOPE), "{doc}");
        assert!(room.get("proposed_drop").is_none(), "{room}");
    }
}

/// A plan that says the room change is out of scope, or delivers nothing for it, is sent
/// back by the plan's repair path with the reason.
#[test]
fn a_plan_that_drops_the_room_or_says_it_is_out_of_scope_is_repaired() {
    let mut plan = tamma_workflows::documents::examples::valid_example(K::Plan);
    plan["summary"] = json!(PLAN_SAYS);
    // No acceptance test: nothing names a criterion that delivers the asked items.
    let mut silent = tamma_workflows::documents::examples::valid_example(K::Plan);
    if let Some(o) = silent.as_object_mut() {
        o.remove("acceptanceTests");
    }
    for (body, code) in [(plan, asked::CONTRADICTED), (silent, asked::MISSING)] {
        let run = open(Harness::new());
        run.h.agent.push_body(K::Plan, body);
        let (work, req) = run.start("adl.plan", None);
        run.approve(&req);
        assert!(
            run.repair_codes("plan").contains(&code.to_owned()),
            "{:?} {:?} {}",
            run.repair_codes("plan"),
            run.h.event_types(),
            run.status(&work)
        );
        // The repair round was told why, in the person's words.
        let repair = run
            .h
            .agent
            .calls()
            .into_iter()
            .filter(|c| c.document_type == K::Plan)
            .nth(1)
            .expect("the plan step ran again");
        let told = serde_json::to_string(&repair).unwrap();
        assert!(
            told.contains(&room_id()) || code == asked::MISSING,
            "{told}"
        );
        assert_eq!(run.status(&work)["status"], "completed");
    }
}

/// A test specification that says the room change is not supported is sent back too.
#[test]
fn a_test_spec_that_says_the_room_is_not_supported_is_repaired() {
    let (h, repo) = Harness::new().with_git();
    let run = open(h);
    let mut spec = tamma_workflows::documents::examples::valid_example(K::TestSpec);
    spec["cases"][0]["behavior"] =
        json!("AC-1: a booking moves. Moving to another room is not supported.");
    run.h.agent.push_body(K::TestSpec, spec);
    run.h.implementer.on(
        ImplementPhase::Green,
        &[(
            "tests/move.rs",
            "#[test]\nfn ac1_moves() { assert!(true); }\n",
        )],
    );
    run.h.runner.outcomes(&[false, true, true, true, true]);
    let (_work, req) = run.start("adl.issue-to-pr", Some(&repo));
    run.approve(&req);
    assert!(
        run.repair_codes("test-spec")
            .contains(&asked::CONTRADICTED.to_owned()),
        "{:?}",
        run.h.event_types()
    );
}

/// Delivered work that says the room change is not supported is not done, whatever the
/// completion check's reply says; the same work without that line is.
#[test]
fn the_completion_check_fails_when_the_delivered_spec_says_the_room_is_not_supported() {
    for says_unsupported in [true, false] {
        let (h, repo) = Harness::new().with_git();
        let run = open(h);
        let spec = if says_unsupported {
            SPEC_SAYS.to_owned()
        } else {
            SPEC_SAYS.replace(
                " in the same room (moving to another room\nis not supported).",
                " and an optional `roomId`.",
            )
        };
        run.h.implementer.on(
            ImplementPhase::Green,
            &[
                ("SPEC.md", spec.as_str()),
                (
                    "tests/move.rs",
                    "#[test]\nfn ac1_moves() { assert!(true); }\n",
                ),
            ],
        );
        run.h.runner.outcomes(&[false, true, true, true, true]);
        let (work, req) = run.start("adl.issue-to-pr", Some(&repo));
        run.approve(&req);
        let s = run.status(&work);
        let check = &s["completion_check"];
        let failed: Vec<&str> = check["checks"]
            .as_array()
            .unwrap_or_else(|| panic!("{s} {:?}", run.h.event_types()))
            .iter()
            .filter(|c| c["ok"] == false)
            .map(|c| c["id"].as_str().unwrap())
            .collect();
        if says_unsupported {
            assert_eq!(check["verdict"], "not_finished", "{check}");
            assert!(failed.contains(&"ask_completed"), "{check}");
            let missing = check["missing_items"].to_string();
            assert!(
                missing.contains(&room_id()) && missing.contains("not supported"),
                "{missing}"
            );
        } else {
            assert_eq!(check["verdict"], "all_done", "{check}");
        }
    }
}

/// Requirements that still leave the room change out after a repair round do not drop it:
/// a card asks the person, quoting what they asked. Dropped there, it is no longer asked for
/// by any later step or by the completion check. Kept, it stays asked.
#[test]
fn only_the_person_drops_the_room_on_a_card_and_then_it_is_no_longer_required() {
    for drop in [true, false] {
        let run = open(Harness::new());
        run.model
            .push("write", write_reply(&without_room(), &[OUT_OF_SCOPE]));
        run.model
            .push("write", write_reply(&without_room(), &[OUT_OF_SCOPE]));
        let (work, req) = run.start("adl.plan", None);
        let room = room_item(&run.ledger(&work));
        let room_id = room["id"].as_str().unwrap().to_owned();
        assert_eq!(room["proposed_drop"], OUT_OF_SCOPE, "{room}");
        assert_eq!(
            run.h
                .events_of("REQUIREMENTS.ASKED.RECORDED")
                .last()
                .unwrap()["proposedDrops"],
            1
        );
        run.approve(&req);

        // Planning waits for the person's card, which says what is dropped.
        let s = run.status(&work);
        assert_eq!(s["status"], "waiting", "{s}");
        assert!(run
            .h
            .agent
            .calls()
            .iter()
            .all(|c| c.document_type != K::Plan));
        let task = common::pending_task(&run.wf, &work);
        assert_eq!(task["kind"], asked::TASK_KIND, "{task}");
        let summary = task["summary"].as_str().unwrap();
        assert!(
            summary.contains("another day or another room") && summary.contains(OUT_OF_SCOPE),
            "{summary}"
        );
        // Nobody but the person drops part of their request.
        let refused = run
            .wf
            .task_respond(
                json!({"task_id": task["task_id"], "expected_revision": task["revision"],
                    "command_id": "cmd-agent", "response": "reject"}),
                "agent:planner",
            )
            .unwrap_err();
        assert_eq!(refused.stable_code(), Some(asked::PERSON_ONLY));

        if !drop {
            // Kept, the plan must deliver it by its own id: the criterion no longer does.
            let mut plan = tamma_workflows::documents::examples::valid_example(K::Plan);
            plan["acceptanceTests"] = json!([{"criterion": "AC-1", "test": "ac1_is_met"}]);
            plan["summary"] = json!(format!(
                "Delivers AC-1, and {room_id}: move a booking to another room."
            ));
            run.h.agent.push_body(K::Plan, plan);
        }
        common::respond(
            &run.wf,
            &task,
            if drop { "reject" } else { "accept" },
            json!({}),
        );
        let s = run.status(&work);
        assert_eq!(s["status"], "completed", "{s}");
        let decided = run.h.events_of("REQUIREMENTS.ASKED.DECIDED");
        assert_eq!(decided.len(), 1);
        assert_eq!(decided[0]["itemId"], room_id.as_str());
        assert_eq!(decided[0]["outcome"], if drop { "dropped" } else { "kept" });
        assert_eq!(decided[0]["decidedBy"], "local:test");
        let room = room_item(&run.ledger(&work));
        assert_eq!(
            room["decision"]["outcome"],
            if drop { "dropped" } else { "kept" },
            "{room}"
        );
        let sources = run.chat.last_sources();
        let asks_room = sources
            .iter()
            .any(|s| s.starts_with(&format!("Asked item {room_id} ")));
        assert_eq!(asks_room, !drop, "{sources:#?}");
        if !drop {
            // Kept, the plan had to deliver it by its own id.
            let plan = run
                .h
                .agent
                .calls()
                .into_iter()
                .find(|c| c.document_type == K::Plan)
                .unwrap();
            assert!(serde_json::to_string(&plan)
                .unwrap()
                .contains("the person kept it"));
        }
    }
}

/// The checks on their own: the plan's wording, the delivered SPEC.md's wrapped line and the
/// requirements' out of scope list each name the room goal.
#[test]
fn the_roombook_wording_is_found_as_leaving_the_room_out() {
    let l = ledger();
    let room = room_id();
    let found = asked::contradictions(&l, PLAN_SAYS, &[]);
    assert_eq!(
        found.iter().map(|(i, _)| i.id.clone()).collect::<Vec<_>>(),
        vec![room.clone()]
    );
    let diff = format!(
        "diff --git a/SPEC.md b/SPEC.md\n+++ b/SPEC.md\n{}",
        SPEC_SAYS
            .lines()
            .map(|l| format!("+{l}\n"))
            .collect::<String>()
    );
    let found = asked::delivered_contradictions(&l, &diff);
    assert_eq!(
        found.iter().map(|(i, _)| i.id.clone()).collect::<Vec<_>>(),
        vec![room.clone()]
    );
    let found = asked::contradictions(&l, "", &[OUT_OF_SCOPE.to_owned()]);
    assert_eq!(
        found.iter().map(|(i, _)| i.id.clone()).collect::<Vec<_>>(),
        vec![room]
    );
    // What the roombook requirements also put out of scope is not an asked item.
    for line in [
        "Changing a booking's title as part of a move",
        "Moving occurrences earlier than the selected one in \"this and following\"",
        "RRULE in the calendar feed (occurrences stay plain VEVENTs)",
    ] {
        assert!(
            asked::contradictions(&l, "", &[line.to_owned()]).is_empty(),
            "{line}"
        );
    }
}
