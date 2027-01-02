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
    /// Tamma's chat replies, in order, for anything but the completion check.
    orc: Mutex<VecDeque<ChatReply>>,
    /// The answer for each line that only shares words with an asked item: does it leave the
    /// item out? None gives no answer.
    left_out: Mutex<Option<bool>>,
    /// The lines the completion check was asked about, one list per check.
    lines_asked: Mutex<Vec<Value>>,
}

impl ChatModel for CompletionChat {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        let Some((_, raw)) = req.prompt.split_once("Evidence:\n") else {
            return self
                .orc
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| PortError::fatal("no scripted chat reply"));
        };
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
        let mut reply = json!({"landing_goal": goal, "sources": groups, "tasks": tasks});
        if let Some(lines) = evidence["maybe_left_out"].as_array() {
            self.lines_asked.lock().unwrap().push(json!(lines));
            if let Some(answer) = *self.left_out.lock().unwrap() {
                reply["left_out"] = json!(vec![answer; lines.len()]);
            }
        }
        Ok(ChatReply {
            models: Default::default(),
            text: reply.to_string(),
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

    fn try_has_remote(&self, _repo: &std::path::Path) -> Result<bool, PortError> {
        Ok(false)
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
        self.start_messages(
            definition,
            repo,
            &[(TICKET_ID, REQUEST), (ANSWER_ID, FOLLOW_UP)],
        )
    }

    /// Starts a request made of the person's `messages` (id, text) as `definition`.
    fn start_messages(
        &self,
        definition: &str,
        repo: Option<&std::path::Path>,
        messages: &[(&str, &str)],
    ) -> (String, String) {
        let texts: Vec<&str> = messages.iter().map(|(_, t)| *t).collect();
        let mut params = json!({
            "definition_id": definition, "project_id": "proj", "title": "The request",
            "input": {
                "original_request": texts.join("\n\n"),
                "request_messages": messages.iter().map(|(id, text)| json!({"id": id, "text": text})).collect::<Vec<_>>(),
            },
            "requirements": {"origin": "chat", "request_id": messages.last().map(|(id, _)| *id)},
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
        models: Default::default(),
        text: "Before I start: how should recurring meetings move?".into(),
        tool_calls: vec![],
        provider_instance_id: Some("scripted".into()),
        output_tokens: 5,
    });
    wf.orc_chat(json!({"text": REQUEST, "project_id": "proj"}), "local:test")
        .unwrap();
    let start = |issue: &str| ChatReply {
        models: Default::default(),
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
        // The step that writes again says why, as a closed code and never the note's text.
        let writes: Vec<Value> = run
            .h
            .events_of("REQUIREMENTS.RUN.STEPPED")
            .into_iter()
            .filter(|e| e["runId"] == req.as_str() && e["stage"] == "write")
            .collect();
        assert_eq!(writes.len(), 2, "{writes:?}");
        assert!(writes[0].get("sentBack").is_none(), "{}", writes[0]);
        assert_eq!(writes[1]["sentBack"], "asked_items", "{}", writes[1]);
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
    for (body, code) in [(plan, asked::UNCLEAR), (silent, asked::MISSING)] {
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
            .contains(&asked::UNCLEAR.to_owned()),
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
        assert!(
            room["proposed_drop"]
                .as_str()
                .unwrap()
                .contains(OUT_OF_SCOPE),
            "{room}"
        );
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
        // Dropping is answered from Desktop; keeping by the benchmark kit's plain local
        // client, without Desktop's session (tabby-currency i11t waited on this card).
        let by = if drop {
            common::respond(&run.wf, &task, "reject", json!({}));
            "local:test"
        } else {
            run.wf
                .task_respond_from(
                    json!({"task_id": task["task_id"], "expected_revision": task["revision"],
                        "command_id": "cmd-kit-keep", "response": "accept"}),
                    "local-uid:501",
                    false,
                )
                .unwrap();
            "local-uid:501"
        };
        let s = run.status(&work);
        assert_eq!(s["status"], "completed", "{s}");
        let decided = run.h.events_of("REQUIREMENTS.ASKED.DECIDED");
        assert_eq!(decided.len(), 1);
        assert_eq!(decided[0]["itemId"], room_id.as_str());
        assert_eq!(decided[0]["outcome"], if drop { "dropped" } else { "kept" });
        assert_eq!(decided[0]["decidedBy"], by);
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
        found.iter().map(|l| l.item.id.clone()).collect::<Vec<_>>(),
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
        found.iter().map(|l| l.item.id.clone()).collect::<Vec<_>>(),
        vec![room.clone()]
    );
    let found = asked::contradictions(&l, "", &[OUT_OF_SCOPE.to_owned()]);
    assert_eq!(
        found.iter().map(|l| l.item.id.clone()).collect::<Vec<_>>(),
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

/// An ask written as prose next to a list is an asked item, and the completion check checks
/// it on its own.
#[test]
fn rev_prose_ask_next_to_a_list_reaches_the_completion_check() {
    let run = open(Harness::new());
    let (work, req) = run.start_messages(
        "adl.plan",
        None,
        &[(
            "m1",
            "Please let people move a booking to another room.\n\nConstraints:\n- Keep the series id.\n- No new packages.",
        )],
    );
    run.approve(&req);
    let s = run.status(&work);
    assert_eq!(s["status"], "completed", "{s}");
    let sources = run.chat.last_sources();
    assert!(
        sources.iter().any(|s| s
            == "Asked item ASK-1 (your message m1): \"Please let people move a booking to another room.\""),
        "{sources:#?}"
    );
}

/// What the person asks to change when they look at the requirements is part of the
/// request: an asked item, traced to that change, that the completion check checks.
#[test]
fn rev_change_at_approval_reaches_the_completion_check() {
    let run = open(Harness::new());
    let asks = |ids: &[&str]| {
        write_reply(
            &ids.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>(),
            &[],
        )
    };
    run.model.push("write", asks(&["ASK-1"]));
    run.model.push("write", asks(&["ASK-1", "ASK-2"]));
    run.model.push(
        "incorporate",
        json!({"clarifiedRequirement": "Show each room's bookings as a calendar feed, and export the feed as PDF.", "remainingAmbiguities": [], "resolved": true}),
    );
    let (work, req) = run.start_messages(
        "adl.plan",
        None,
        &[("m1", "Show each room's bookings as a calendar feed.")],
    );
    let r = run.requirements(&req);
    assert_eq!(r["stage"], "approve", "{r}");
    run.wf
        .requirements_respond(
            json!({"run_id": req, "wait_id": r["wait"]["wait_id"], "choice": "change", "change": "Also export the feed as PDF."}),
            "local:test",
        )
        .unwrap();
    run.approve(&req);
    let ledger = run.ledger(&work);
    let pdf = ledger["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["quote"] == "Also export the feed as PDF.")
        .unwrap_or_else(|| panic!("the change is an asked item: {ledger}"));
    assert_eq!(pdf["kind"], "answer", "{pdf}");
    let s = run.status(&work);
    assert_eq!(s["status"], "completed", "{s}");
    let sources = run.chat.last_sources();
    assert!(
        sources
            .iter()
            .any(|s| s.starts_with("Asked item ") && s.contains("Also export the feed as PDF.")),
        "{sources:#?}"
    );
}

// ---------------------------------------------------------------------------------------
// tabby-currency (v0.1.46): the brief asked for a PATCH endpoint and two bug fixes; the run
// took only the clarification reply as the request, the requirements had none of the three
// and put the rate change out of scope, and when the person replied on the plan's card
// "PATCH in scope" the planner's new criteria were refused as unknown, five times.

/// The person's brief, as they sent it.
const TABBY_BRIEF: &str = "# Tabby: expenses in euros and pounds, plus two bug reports\n\n## Context\nTabby is our group expense splitter (see SPEC.md): a JSON API, a web page and a CLI (`npm run settle`). It runs on Node (`npm start`) and, since last month, also as a Cloudflare Worker. `npm run deploy:local` runs the Worker on your machine, offline. Never deploy it for real. Our groups travel, and people pay in euros or pounds.\n\n## Goals\n1. When adding an expense, people pick the currency it was paid in: USD (the group's currency and the default), EUR or GBP. They also enter the rate they paid. Exact split amounts are entered in that currency too.\n2. Balances, settle-up and the CLI stay in US dollars. The expense list shows the original amount next to the dollar amount.\n3. A wrong rate can be corrected later on an existing expense, and balances, settle-up and the CLI follow.\n\n## Bugs reported\n1. Since the move to Cloudflare. A user wrote: \"I added the hotel and the balances didn't change, and reloading didn't help. A few minutes later it was there. When I deleted an expense it stayed in the list, and clicking ✕ again did nothing. The console said `Uncaught (in promise) Error: no such expense`. With `npm start` on my machine it's fine. I read that Cloudflare KV is only eventually consistent, so maybe it's that? Also, wrangler says `update available 4.170.0`, and the Worker's clock is in UTC.\" Their `deploy:local` log from around that time:\n   ```\n   [wrangler:info] POST /api/groups/8b62988533d9/expenses 201 Created (5ms)\n   [wrangler:info] GET /api/groups/8b62988533d9 200 OK (4ms)\n   [wrangler:info] GET /api/groups/8b62988533d9/settle 200 OK (3ms)\n   ```\n2. \"We split a $0.05 tip by shares 1:1:1 and each of us was charged 2 cents, so the balances no longer add up to zero.\"\n\n## API\n- `POST /api/groups/:id/expenses` takes two optional fields:\n  - `currency`: `\"USD\"`, `\"EUR\"` or `\"GBP\"`. The default is `\"USD\"`.\n  - `rate`: a string such as `\"1.085\"`. It is required for EUR and GBP.\n\n  `amount` and the exact `amounts` are in the expense's currency. `parts` and `balances` stay in US cents. A request without `currency` works exactly as it does today.\n- `PATCH /api/groups/:id/expenses/:expenseId` with `{ \"rate\": \"1.09\" }` corrects the rate of a EUR or GBP expense. It answers:\n  - `200` with the updated expense;\n  - `400` for an invalid rate or a USD expense;\n  - `404` for an unknown group or expense.\n\n## Constraints\n- CONTRIBUTING.md applies: no packages, integer cents, and the page, API and CLI agree. New controls follow the label rule.\n- A rate is a positive decimal with up to 6 decimal places. Anything else (empty, 0, negative, text) is refused with 400. Nothing is stored, and the page shows the error.\n- Data files written by the current version keep loading. Both `npm start` and `npm run deploy:local` must keep working.\n\n## Acceptance criteria\n- EUR and GBP expenses can be added from the page with every split type, on Node and in the Worker. Balances and settle-up on the page, in the API and in the CLI agree to the cent.\n- Bug 1 is fixed at its cause. In the Worker, every read after a change shows that change right away, whether it comes from the page, the API or any other client.\n- Bug 2: shares splits follow the leftover-cents rule in SPEC.md.\n- There are tests for the new behaviour and for both bugs. `npm test` and `npm run lint` pass.\n\n## Open questions (for the product owner)\n- Which way does the rate go, and how is a converted amount rounded?\n- When an exact split in euros is converted, the converted parts may not add up to the converted total. Who absorbs the difference?\n";

/// Their reply to Tamma's questions in the chat, as they sent it.
const TABBY_CLARIFY: &str = "The rate is US dollars for one unit of the expense's currency: the USD total is amount × rate, rounded half-up to the cent, and that total is then split with the usual rules (leftover cents in listed order). Exact amounts are converted one by one the same way, and any rounding difference goes to the first listed person so the parts add up to the USD total. In the list, show it like '€50.00 → $54.25'. Yes, use `npm test` and `npm run lint` as the pass/fail checks.";

/// Their reply on the plan's card, as they sent it.
const TABBY_REPLY: &str = "Option (a): the PATCH endpoint is in scope, as the request says: PATCH /api/groups/:id/expenses/:expenseId with { \"rate\": \"1.09\" } corrects the rate of a EUR or GBP expense. It answers 200 with the updated expense; 400 for an invalid rate or a USD expense; 404 for an unknown group or expense. Balances, settle-up and the CLI follow the corrected rate, and the page offers the correction. Yes, plan both bug fixes with their own acceptance tests: the Worker bug fixed at its cause (every read after a change shows it right away), and shares splits following the leftover-cents rule in SPEC.md.";

/// What the tabby requirements put out of scope.
const TABBY_OUT_OF_SCOPE: &str = "Changing a stored expense's currency or rate after it is created";

/// The three things the brief asked for beyond the currencies: the rate correction (the
/// PATCH endpoint) and the two reported bugs, each by words of its asked item.
const TABBY_ASKS: [&str; 3] = [
    "PATCH /api/groups/:id/expenses/:expenseId",
    "Since the move to Cloudflare.",
    "We split a $0.05 tip",
];

/// Brief, clarification reply, requirements, a plan that needs the person, "PATCH in scope":
/// the asked items come from the brief and every answer, the reply adds to them, the
/// approved requirements gain criteria for it that the plan names without being refused, and
/// the completion check checks all three asks.
#[test]
fn a_reply_on_the_plans_card_adds_to_the_request_and_the_requirements_and_all_three_asks_are_checked(
) {
    let run = open(Harness::new());
    // The id of the person's `n`th chat message.
    let chat_id = |n: i64| -> String {
        let db = rusqlite::Connection::open(run.h.base.join("state/workflows/workflows.sqlite"))
            .unwrap();
        db.query_row(
            "SELECT message_id FROM orc_messages WHERE kind = 'user' ORDER BY seq LIMIT 1 OFFSET ?1",
            [n],
            |r| r.get(0),
        )
        .unwrap()
    };
    let reply = |text: &str, calls: Vec<ToolCall>| ChatReply {
        models: Default::default(),
        text: text.into(),
        tool_calls: calls,
        provider_instance_id: Some("scripted".into()),
        output_tokens: 5,
    };
    {
        let mut orc = run.chat.orc.lock().unwrap();
        orc.push_back(reply(
            "Which way does the rate go, and how is it rounded?",
            vec![],
        ));
        orc.push_back(reply(
            "Starting.",
            vec![ToolCall {
                tool: "workflow.start".into(),
                args: json!({"definition_id": "adl.plan", "title": "Tabby currencies"}),
            }],
        ));
    }
    // The person's request: the brief, then their answer to Tamma's question. Neither is
    // left out. (Tamma starts the work on its own at this dial; the requirements are approved
    // the same way, as in the run.)
    run.dial(100);
    run.wf
        .orc_chat(
            json!({"text": TABBY_BRIEF, "project_id": "proj"}),
            "local:test",
        )
        .unwrap();
    let ledger_of = |sources: &[Source]| asked::build(sources);
    let ids_of = |l: &asked::Ledger, words: &str| -> Vec<String> {
        l.items
            .iter()
            .filter(|i| i.quote.contains(words))
            .map(|i| i.id.clone())
            .collect()
    };
    // The requirements first leave the three asks out and put the rate change out of scope,
    // as in the run; sent back, they deliver every asked item.
    let brief_id = chat_id(0);
    let expected = ledger_of(&[
        Source {
            id: brief_id.clone(),
            kind: SourceKind::Message,
            text: TABBY_BRIEF.into(),
        },
        Source {
            id: "clarify".into(),
            kind: SourceKind::Message,
            text: TABBY_CLARIFY.into(),
        },
    ]);
    let all: Vec<String> = expected.items.iter().map(|i| i.id.clone()).collect();
    let three: Vec<String> = TABBY_ASKS
        .iter()
        .flat_map(|w| ids_of(&expected, w))
        .collect();
    assert_eq!(three.len(), 3, "each ask is one item: {three:?}");
    let without: Vec<String> = all.iter().filter(|i| !three.contains(i)).cloned().collect();
    run.model
        .push("write", write_reply(&without, &[TABBY_OUT_OF_SCOPE]));
    run.model.push("write", write_reply(&all, &[]));
    // The plan keeps failing its checks until the person is asked, as in the run.
    for _ in 0..3 {
        run.h.agent.push_body(
            K::Plan,
            tamma_workflows::documents::examples::valid_example(K::Plan),
        );
    }
    let r = run
        .wf
        .orc_chat(
            json!({"text": TABBY_CLARIFY, "project_id": "proj"}),
            "local:test",
        )
        .unwrap();
    let work = r["tool_results"][0]["result"]["workflow_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{r}"))
        .to_owned();

    let ledger = run.ledger(&work);
    let quotes: Vec<&str> = ledger["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["quote"].as_str().unwrap())
        .collect();
    for words in TABBY_ASKS {
        let item = ledger["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["quote"].as_str().unwrap().contains(words))
            .unwrap_or_else(|| panic!("{words} is asked: {quotes:#?}"));
        assert_eq!(
            item["source"],
            brief_id.as_str(),
            "traced to the brief: {item}"
        );
    }
    assert!(
        quotes
            .iter()
            .any(|q| q.starts_with("The rate is US dollars for one unit")),
        "the answer is asked too"
    );
    let write = run.model.prompts("write");
    assert_eq!(
        write.len(),
        2,
        "requirements without the three asks were sent back"
    );
    let note = &write[1][write[1].find(asked::RETRY_NOTE).expect("the retry note")..];
    assert!(
        note.contains("PATCH /api/groups") && note.contains("$0.05 tip"),
        "{note}"
    );

    // The plan needs the person; they reply in their own words.
    let task = common::pending_task(&run.wf, &work);
    assert_eq!(task["reason"], "ValidationExhausted", "{task}");
    let before = run
        .h
        .agent
        .calls()
        .iter()
        .filter(|c| c.document_type == K::Plan)
        .count();
    common::respond(
        &run.wf,
        &task,
        "request_revision",
        json!({"feedback": TABBY_REPLY}),
    );

    // The reply is part of the request now, traced to the card.
    let ledger = run.ledger(&work);
    let added: Vec<&Value> = ledger["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["kind"] == "reply")
        .collect();
    assert!(
        added.iter().any(|i| i["quote"]
            .as_str()
            .unwrap()
            .contains("the PATCH endpoint is in scope")),
        "{added:#?}"
    );
    assert!(
        added.iter().all(|i| i["source"] == task["task_id"]),
        "{added:#?}"
    );
    let event = run.h.events_of("REQUIREMENTS.ASKED.ADDED");
    assert_eq!(event.len(), 1);
    assert_eq!(event[0]["taskId"], task["task_id"]);
    assert!(
        !event[0].to_string().contains("PATCH"),
        "events carry ids, not the person's words"
    );

    // The approved requirements gained criteria for it, and the plan names them: nothing is
    // refused as a criterion the requirements lack.
    let s = run.status(&work);
    assert_eq!(s["status"], "completed", "{s}");
    let replan = run
        .h
        .agent
        .calls()
        .into_iter()
        .filter(|c| c.document_type == K::Plan)
        .nth(before)
        .expect("planned again");
    let requirements = replan
        .inputs
        .iter()
        .find(|i| i.document_type == K::AcceptanceCriteria)
        .unwrap();
    let doc = requirements.body.as_str().unwrap();
    let first = added[0]["id"].as_str().unwrap();
    assert!(
        doc.contains("- AC-2: Option (a): the PATCH endpoint is in scope")
            && doc.contains(&format!("[asks {first}]")),
        "{doc}"
    );
    let codes = run.repair_codes("plan");
    assert!(
        !codes.iter().any(|c| c == "PLAN.UNKNOWN_CRITERION"),
        "{codes:?}"
    );

    // The completion check checks all three asks, and what the reply added.
    let sources = run.chat.last_sources();
    for words in TABBY_ASKS {
        assert!(
            sources
                .iter()
                .any(|s| s.starts_with("Asked item ") && s.contains(words)),
            "{words}: {sources:#?}"
        );
    }
    assert!(
        sources
            .iter()
            .any(|s| s.contains("your reply on card") && s.contains("PATCH endpoint is in scope")),
        "{sources:#?}"
    );
}

// ---------------------------------------------------------------------------------------
// Exact strings (tabby-currency, v0.1.46): the person asked for rows shown "like
// '€50.00 → $54.25'"; the design brief asked for U+00A0 around the arrow, the code used
// it, and a test helper normalised it away, so the tests passed on the wrong string.

const TABBY_ROW: &str = "€50.00 → $54.25";

/// The tabby request's asked items, as the run builds them.
fn tabby_ledger() -> asked::Ledger {
    asked::build(&[
        Source {
            id: "brief".into(),
            kind: SourceKind::Message,
            text: TABBY_BRIEF.into(),
        },
        Source {
            id: "clarify".into(),
            kind: SourceKind::Message,
            text: TABBY_CLARIFY.into(),
        },
    ])
}

/// The traced list carries the exact strings the person gave, character for character.
#[test]
fn the_asked_items_carry_the_exact_strings_the_person_gave() {
    let l = tabby_ledger();
    let item = l
        .items
        .iter()
        .find(|i| i.exact.iter().any(|e| e == TABBY_ROW))
        .expect("the row string is carried");
    assert_eq!(item.source, "clarify");
    assert!(item.quote.contains("show it like '€50.00 → $54.25'"));
    // The rate the person gave in the API, and nothing from "the group's currency": an
    // apostrophe is not a quote. Quoted words are not exact strings; a quoted sentence with
    // numbers in it is, as written (the user's report of the tip).
    let all: Vec<&String> = l.items.iter().flat_map(|i| &i.exact).collect();
    assert!(all.iter().any(|e| *e == "\"1.085\""), "{all:?}");
    assert!(all.iter().all(|e| !e.starts_with("s currency")), "{all:?}");
    assert!(
        all.iter().any(|e| e.starts_with("We split a $0.05 tip")),
        "{all:?}"
    );
    assert!(asked::exact_strings("ask: \"this one\" or \"this and following\"").is_empty());
}

/// A design brief that asks for no-break spaces around the arrow, or writes the row with
/// them, contradicts the string the person gave; one that writes it as given passes. A
/// criterion's exact string counts as much as the person's.
#[test]
fn a_design_brief_that_changes_an_exact_string_is_refused() {
    let l = tabby_ledger();
    let brief = |screen_copy: &str| json!({"screens": [{"id": "list", "copy": screen_copy}]});
    let codes = |body: Value, requirements: Option<&str>| -> Vec<String> {
        asked::document_violations(&l, K::UxSpec, &body, requirements)
            .into_iter()
            .map(|v| v.code)
            .collect()
    };
    // As the tabby design brief did.
    let said = "Each EUR or GBP row reads the original amount, a U+00A0 non-breaking space each side of the arrow, then the dollar amount.";
    assert_eq!(codes(brief(said), None), [asked::EXACT_CHANGED]);
    assert_eq!(
        codes(brief("The row reads €50.00\u{a0}→\u{a0}$54.25."), None),
        [asked::EXACT_CHANGED]
    );
    assert!(codes(brief("The row reads €50.00 → $54.25."), None).is_empty());
    // A string only an accepted criterion gives.
    let requirements =
        "## Acceptance criteria\n- AC-1: A GBP row reads '£10.00 → $12.70'. [asks ASK-1]";
    assert_eq!(
        codes(
            brief("The row reads £10.00\u{a0}→\u{a0}$12.70."),
            Some(requirements)
        ),
        [asked::EXACT_CHANGED]
    );
    // An item of the brief's list of things to avoid rules the other space out (Tabby i20t).
    let avoids = |item: &str| json!({"screens": [{"id": "list", "copy": "The row reads €50.00 → $54.25."}], "avoid": [item]});
    assert!(codes(
        avoids("Non-breaking or thin spaces around '→' in the amount text"),
        None
    )
    .is_empty());
    // Outside such a list, the same words still ask for the other space.
    assert_eq!(
        codes(
            brief("Non-breaking or thin spaces around '→' in the amount text"),
            None
        ),
        [asked::EXACT_CHANGED]
    );
    let v = asked::document_violations(&l, K::UxSpec, &brief(said), None);
    assert!(
        v[0].message.contains(TABBY_ROW) && v[0].message.contains("U+00A0"),
        "{}",
        v[0].message
    );
}

/// A test specification that compares the row loosely (as tabby's `plain()` helper did) is
/// sent back by its repair path; and the diff review is told the strings and that such a
/// test is a finding.
#[test]
fn a_test_spec_that_compares_an_exact_string_loosely_is_repaired_and_the_review_is_told() {
    let (h, repo) = Harness::new().with_git();
    let run = open(h);
    let ids: Vec<String> = tabby_ledger().items.iter().map(|i| i.id.clone()).collect();
    run.model.push("write", write_reply(&ids, &[]));
    let mut spec = tamma_workflows::documents::examples::valid_example(K::TestSpec);
    spec["cases"][0]["behavior"] = json!(
        "AC-1: the expense row reads '€50.00 → $54.25'; the test compares plain(row), which normalises the spaces."
    );
    run.h.agent.push_body(K::TestSpec, spec);
    run.h.implementer.on(
        ImplementPhase::Green,
        &[("tests/row.rs", "#[test]\nfn ac1_row() { assert!(true); }\n")],
    );
    run.h.runner.outcomes(&[false, true, true, true, true]);
    let (_work, req) = run.start_messages(
        "adl.issue-to-pr",
        Some(&repo),
        &[("brief", TABBY_BRIEF), ("clarify", TABBY_CLARIFY)],
    );
    run.approve(&req);
    assert!(
        run.repair_codes("test-spec")
            .contains(&asked::EXACT_CHANGED.to_owned()),
        "{:?}",
        run.h.event_types()
    );
    let review = run
        .h
        .agent
        .calls()
        .into_iter()
        .find(|c| c.document_type == K::Review)
        .expect("the diff was reviewed");
    let told = serde_json::to_string(&review).unwrap();
    assert!(
        told.contains("report such a test as a finding") && told.contains(TABBY_ROW),
        "the review reads the exact strings and the rule"
    );
}

/// How the delivered tests treat the asked row in each case below.
#[derive(Clone, Copy, PartialEq, Debug)]
enum RowTests {
    /// The first tests already compare the row as written.
    Exact,
    /// The first tests compare it only after `plain()`; the repair round compares it as written.
    Repaired,
    /// Both the first tests and the repair round compare it only after `plain()`.
    LooseAfterRepair,
}

const LOOSE_ROW_TEST: &str =
    "test('row', () => {\n  assert.equal(plain(row()), '€50.00 → $54.25');\n});\n";
const EXACT_ROW_TEST: &str =
    "test('row', () => {\n  assert.equal(row(), '€50.00 → $54.25');\n});\n";

/// The production code the run adds: the row, as the person wrote it.
const ROW_CODE: &str = "export const row = () => '€50.00 → $54.25';\n";

/// Runs the delivered tests against the checkout it is given, as `node --test` would: the
/// row's test passes when `src/row.js` gives what it compares. A test that compares the row
/// as written needs every character; one that compares it after `plain()` only finds the
/// amount `50.00`. The scripted outcomes still come first, and every call is recorded on the
/// harness runner.
#[derive(Debug)]
struct RowRunner(Arc<tamma_workflows::ports::ScriptedRunner>);

impl tamma_workflows::ports::CommandRunner for RowRunner {
    fn run(
        &self,
        cwd: &std::path::Path,
        argv: &[String],
        timeout: std::time::Duration,
    ) -> tamma_workflows::ports::CommandOutcome {
        let scripted = self.0.run(cwd, argv, timeout);
        let (Ok(test), true) = (
            std::fs::read_to_string(cwd.join("test/row.test.js")),
            scripted.exit_code == Some(0),
        ) else {
            return scripted;
        };
        let code = std::fs::read_to_string(cwd.join("src/row.js")).unwrap_or_default();
        let pass = if test.contains("plain(") {
            code.contains("50.00")
        } else {
            code.contains(TABBY_ROW)
        };
        if pass {
            return scripted;
        }
        tamma_workflows::ports::CommandOutcome {
            exit_code: Some(1),
            output_tail: "test row ... FAILED\n\ntest result: FAILED. 0 passed; 1 failed".into(),
            ..scripted
        }
    }

    fn is_confined(&self) -> bool {
        self.0.is_confined()
    }
}

/// Runs the tabby request with the delivered tests of `case`; returns the run, its work id
/// and its status.
fn tabby_row_run(case: RowTests) -> (Run, String, Value) {
    let (mut h, repo) = Harness::new().with_git();
    h.test_runner = Some(Arc::new(RowRunner(h.runner.clone())));
    let run = open(h);
    let ids: Vec<String> = tabby_ledger().items.iter().map(|i| i.id.clone()).collect();
    run.model.push("write", write_reply(&ids, &[]));
    let first = if case == RowTests::Exact {
        EXACT_ROW_TEST
    } else {
        LOOSE_ROW_TEST
    };
    let rust = ("tests/row.rs", "#[test]\nfn ac1_row() { assert!(true); }\n");
    run.h.implementer.on(
        ImplementPhase::Green,
        &[("src/row.js", ROW_CODE), ("test/row.test.js", first), rust],
    );
    let repair = if case == RowTests::Repaired {
        EXACT_ROW_TEST
    } else {
        "test('row', () => {\n  assert.equal(plain(row()), '€50.00 → $54.25'); // again\n});\n"
    };
    run.h
        .implementer
        .on(ImplementPhase::Fix, &[("test/row.test.js", repair)]);
    run.h
        .runner
        .outcomes(&[false, true, true, true, true, true, true]);
    let (work, req) = run.start_messages(
        "adl.issue-to-pr",
        Some(&repo),
        &[("brief", TABBY_BRIEF), ("clarify", TABBY_CLARIFY)],
    );
    run.approve(&req);
    let s = run.status(&work);
    (run, work, s)
}

fn failed_checks(s: &Value) -> Vec<String> {
    s["completion_check"]["checks"]
        .as_array()
        .unwrap_or_else(|| panic!("{s}"))
        .iter()
        .filter(|c| c["ok"] != true)
        .map(|c| c["id"].as_str().unwrap().to_owned())
        .collect()
}

fn run_wakes(run: &Run, kind: &str) -> Vec<String> {
    let db =
        rusqlite::Connection::open(run.h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let ids = db
        .prepare(
            "SELECT message_id FROM orc_messages WHERE channel = 'trigger' AND kind = ?1 ORDER BY seq",
        )
        .unwrap()
        .query_map([kind], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    ids
}

/// An asked exact string that a test compares as written, from the first round, is done, with
/// no repair round.
#[test]
fn a_test_comparing_the_asked_row_as_written_is_done() {
    let (run, _work, s) = tabby_row_run(RowTests::Exact);
    assert_eq!(s["completion_check"]["verdict"], "all_done", "{s}");
    assert!(run.h.events_of("WORKFLOW.RUN.FIXING").is_empty());
    assert_eq!(run.h.events_of("WORKFLOW.RUN.COMPLETED").len(), 1);
    // The completion check was told to compare the row character for character.
    assert!(
        run.chat.last_sources().iter().any(|s| s.contains(&format!(
            "compare each one character for character (the same spaces, quotes and symbols): \"{TABBY_ROW}\""
        ))),
        "{:#?}",
        run.chat.last_sources()
    );
}

/// Tests that compare the asked row only after `plain()` are "not shown exact". That goes back
/// to the coding step first, as a repair item naming the row; the person is not asked. A
/// repair round that adds the exact test finishes the work.
#[test]
fn a_row_not_shown_exact_goes_back_to_the_coding_step_as_a_repair_item() {
    let (run, _work, s) = tabby_row_run(RowTests::Repaired);
    let fixing = run.h.events_of("WORKFLOW.RUN.FIXING");
    assert_eq!(fixing.len(), 1, "one repair round");
    assert_eq!(
        fixing[0]["failed_checks"],
        json!(["exact_strings"]),
        "{}",
        fixing[0]
    );
    let fixes: Vec<_> = run
        .h
        .implementer
        .calls()
        .into_iter()
        .filter(|c| c.phase == ImplementPhase::Fix)
        .collect();
    assert_eq!(fixes.len(), 1);
    let diagnosis = fixes[0].diagnosis.clone().unwrap();
    let issues = diagnosis["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 1, "{diagnosis}");
    assert_eq!(issues[0]["id"], "check-exact_strings", "{diagnosis}");
    let told = diagnosis.to_string();
    assert!(
        told.contains(&format!(
            "add an enabled test that asserts the produced output equals or contains ASK-28's \\\"{TABBY_ROW}\\\" written literally"
        )),
        "{told}"
    );
    // The person was not asked: no not-done card, no not-done wake.
    assert!(run_wakes(&run, "run.not_done").is_empty());
    assert!(run.h.events_of("WORKFLOW.RUN.NOT_DONE").is_empty());
    assert_eq!(s["completion_check"]["verdict"], "all_done", "{s}");
    assert_eq!(run.h.events_of("WORKFLOW.RUN.COMPLETED").len(), 1);
}

/// When the repair round still compares the row loosely, the item stays open: the run is held
/// with `exact_strings` failing and is never "done". No card goes to the person: the
/// Orchestrator is woken and decides whether the person is needed. When it decides they are
/// (`workflow.ask_person`), the person gets the not-done question.
#[test]
fn a_row_still_not_shown_exact_after_the_repair_stays_open_and_the_orchestrator_decides() {
    let (run, work, s) = tabby_row_run(RowTests::LooseAfterRepair);
    assert_eq!(
        run.h.events_of("WORKFLOW.RUN.FIXING").len(),
        1,
        "one repair round"
    );
    assert_eq!(failed_checks(&s), ["exact_strings"], "{s}");
    assert_eq!(s["completion_check"]["verdict"], "not_finished", "{s}");
    let reason = s["completion_check"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "exact_strings")
        .unwrap()["reason"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        reason.contains("Not shown exact") && reason.contains(TABBY_ROW),
        "{reason}"
    );
    // Never done while the item is open.
    assert!(run.h.events_of("WORKFLOW.RUN.COMPLETED").is_empty());
    assert_eq!(s["status"], "escalated", "{s}");
    assert_eq!(s["escalation"]["decides"], "orchestrator", "{s}");
    // The person's card is not raised.
    assert!(
        common::pending_task(&run.wf, &work).is_null(),
        "{}",
        common::pending_task(&run.wf, &work)
    );
    let not_done = run.h.events_of("WORKFLOW.RUN.NOT_DONE");
    assert_eq!(not_done.len(), 1);
    assert_eq!(not_done[0]["decides"], "orchestrator", "{}", not_done[0]);
    assert!(not_done[0]["task_id"].is_null(), "{}", not_done[0]);
    // The Orchestrator is woken to decide, with the reason and the tool to ask the person.
    let wakes = run_wakes(&run, "run.not_done");
    assert_eq!(wakes.len(), 1);
    let db =
        rusqlite::Connection::open(run.h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let body: String = db
        .query_row(
            "SELECT body FROM orc_messages WHERE message_id = ?1",
            [&wakes[0]],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        body.contains("No card has gone to the person")
            && body.contains("workflow.ask_person")
            && body.contains(TABBY_ROW),
        "{body}"
    );
    // The Orchestrator decides the person is needed: they get the not-done question.
    let project = s["project_id"].as_str().unwrap().to_owned();
    let reply = |text: &str, calls: Vec<ToolCall>| ChatReply {
        models: Default::default(),
        text: text.into(),
        tool_calls: calls,
        provider_instance_id: Some("scripted".into()),
        output_tokens: 5,
    };
    {
        let mut orc = run.chat.orc.lock().unwrap();
        orc.push_back(reply(
            "Asking you.",
            vec![ToolCall {
                tool: "workflow.ask_person".into(),
                args: json!({"workflow_id": work}),
            }],
        ));
        orc.push_back(reply("The run waits for your answer.", vec![]));
    }
    db.execute(
        "UPDATE orc_messages SET state = 'recorded' WHERE message_id = ?1",
        [&wakes[0]],
    )
    .unwrap();
    let out = run.wf.orc_wake(&project, &wakes[0]).unwrap();
    assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
    let card = common::pending_task(&run.wf, &work);
    assert_eq!(card["subject"]["kind"], "not_done", "{card}");
    // The Orchestrator asked for the card: its wake-up about it is only noted, not run.
    let after = run_wakes(&run, "run.not_done");
    assert_eq!(after.len(), 2, "{after:?}");
    let state: String = db
        .query_row(
            "SELECT state FROM orc_messages WHERE message_id = ?1",
            [&after[1]],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(state, "noted");
    assert_eq!(
        card["subject"]["failed_checks"],
        json!(["exact_strings"]),
        "{card}"
    );
    let s = run.status(&work);
    assert_eq!(s["status"], "escalated", "{s}");
    assert!(s["escalation"]["decides"].is_null(), "{s}");
    assert!(run.h.events_of("WORKFLOW.RUN.COMPLETED").is_empty());
    // Asking again: the run no longer waits on the Orchestrator.
    let again = run.wf.workflow_ask_person(&json!({"workflow_id": work}));
    assert!(again
        .unwrap_err()
        .message
        .contains("not waiting on the Orchestrator"),);
}

/// The Orchestrator, woken about a run held for its decision, gives the person the run's
/// not-done question with `args`; returns the person's card.
fn orc_asks_person(run: &Run, work: &str, args: Value) -> Value {
    let wake = run_wakes(run, "run.not_done")
        .pop()
        .expect("the Orchestrator was woken");
    let project = run.status(work)["project_id"].as_str().unwrap().to_owned();
    let reply = |text: &str, calls: Vec<ToolCall>| ChatReply {
        models: Default::default(),
        text: text.into(),
        tool_calls: calls,
        provider_instance_id: Some("scripted".into()),
        output_tokens: 5,
    };
    {
        let mut orc = run.chat.orc.lock().unwrap();
        orc.push_back(reply(
            "Asking you.",
            vec![ToolCall {
                tool: "workflow.ask_person".into(),
                args,
            }],
        ));
        orc.push_back(reply("The run waits for your answer.", vec![]));
    }
    let db =
        rusqlite::Connection::open(run.h.base.join("state/workflows/workflows.sqlite")).unwrap();
    db.execute(
        "UPDATE orc_messages SET state = 'recorded' WHERE message_id = ?1",
        [&wake],
    )
    .unwrap();
    let out = run.wf.orc_wake(&project, &wake).unwrap();
    assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
    let card = common::pending_task(&run.wf, work);
    assert_eq!(card["subject"]["kind"], "not_done", "{card}");
    card
}

/// Gridcalc: the same formula is in both the starting sheet and the expected result. The
/// person can accept that evidence on the first card, without adding a note or retrying.
#[test]
fn accepting_a_formula_also_in_the_input_resumes_the_run_before_push() {
    let (h, repo) = Harness::new().with_git();
    let run = open(h);
    run.model.push("write", write_reply(&["ASK-1".into()], &[]));
    let sort_test = r#"import { test } from 'node:test';
import assert from 'node:assert/strict';
import { sort } from '../src/sort.js';
test('AC-1 sort formulas', () => {
  const rows = ['=B3*C3', '=B2*C2'];
  const out = sort(rows);
  assert.equal(out[0], '=B2*C2');
});
"#;
    run.h.implementer.on(
        ImplementPhase::Green,
        &[
            (
                "src/sort.js",
                "export const sort = rows => rows.toSorted();\n",
            ),
            ("test/sort.test.js", sort_test),
        ],
    );
    run.h.runner.outcomes(&[false, true, true, true, true]);
    let brief = "After sorting, the first formula must show exactly \"=B2*C2\".";
    let (work, req) = run.start_messages("adl.issue-to-pr", Some(&repo), &[("brief", brief)]);
    run.approve(&req);
    let held = run.status(&work);
    assert_eq!(failed_checks(&held), ["exact_strings"], "{held}");
    assert_eq!(
        held["outputs"]["done_evidence"]["exact_proofs"][0]["verdict"], "input_also_holds",
        "{held}"
    );
    let stage = held["stage_index"].as_u64().unwrap() as usize;
    assert_eq!(held["stages"][stage]["stage_id"], "push");
    assert!(held["outputs"]["merge"].is_null());
    let card = orc_asks_person(
        &run,
        &work,
        json!({"workflow_id": work, "retry_recommended": false}),
    );
    assert_eq!(card["subject"]["accept_as_is"], true, "{card}");
    assert!(
        card["options"]
            .as_array()
            .unwrap_or_else(|| panic!("{card}"))
            .iter()
            .any(|o| o["id"] == "accept" && o["label"] == "Accept as is"),
        "{card}"
    );
    let reply = common::respond(&run.wf, &card, "accept", json!({}));
    assert_eq!(reply["resumed"], true, "{reply}");
    assert!(run
        .h
        .events_of("TASK.GATE.RESOLVED")
        .iter()
        .any(|event| event["task_id"] == card["task_id"] && event["status"] == "accept"));
    let done = run.status(&work);
    assert_eq!(done["outputs"]["merge"]["merged"], true, "{done}");
    assert_eq!(done["status"], "completed", "{done}");
    assert_eq!(
        done["completion_check"]["overridden_checks"],
        json!(["exact_strings"])
    );
    assert!(common::pending_task(&run.wf, &work).is_null());
    let overrides = run.h.events_of(tamma_workflows::completion::OVERRIDE_EVENT);
    assert_eq!(overrides.len(), 1);
    assert_eq!(overrides[0]["overridden_checks"], json!(["exact_strings"]));
}

/// The recommended option of a card, if any.
fn recommended(card: &Value) -> Vec<String> {
    card["options"]
        .as_array()
        .unwrap_or_else(|| panic!("{card}"))
        .iter()
        .filter(|o| o["recommended"] == true)
        .map(|o| o["label"].as_str().unwrap().to_owned())
        .collect()
}

/// gridcalc-sort, v0.1.54 (events 5196-12619): the run was held on "Not done: exact_strings"
/// three times. The second time the Orchestrator told the person that "more retries can't fix
/// that", yet each card recommended "Check again", and the person chose it three times over
/// 2h 25m. When the Orchestrator says checking again cannot pass (`retry_recommended: false`,
/// with its diagnosis), the card does not recommend "Check again" and says why.
#[test]
fn a_card_does_not_recommend_check_again_when_the_orchestrator_says_it_cannot_pass() {
    let (run, work, s) = tabby_row_run(RowTests::LooseAfterRepair);
    assert_eq!(s["escalation"]["decides"], "orchestrator", "{s}");
    let why = "The check looks for the text in the changed code, and the program builds it when it runs, so more retries can't fix that.";
    let card = orc_asks_person(
        &run,
        &work,
        json!({"workflow_id": work, "retry_recommended": false, "diagnosis": why}),
    );
    assert_eq!(card["title"], "Not done: exact_strings", "{card}");
    assert!(recommended(&card).is_empty(), "{card}");
    let labels: Vec<&str> = card["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["label"].as_str().unwrap())
        .collect();
    assert_eq!(
        labels,
        ["Check again", "Accept as is", "Stop run"],
        "{card}"
    );
    assert_eq!(card["subject"]["retry_recommended"], false, "{card}");
    assert_eq!(card["subject"]["accept_as_is"], true, "{card}");
    let summary = card["summary"].as_str().unwrap();
    assert!(
        summary.starts_with(
            "Not done: exact_strings. Checking again is not likely to pass: The check looks for the text in the changed code, and the program builds it when it runs, so more retries can't fix that. Choose Check again to add a note with what to change, Accept as is to continue anyway, or Stop run."
        ),
        "{summary}"
    );
    // The arguments are checked.
    let bad = run
        .wf
        .workflow_ask_person(&json!({"workflow_id": work, "retry_recommended": "no"}));
    assert!(bad.is_err());
}

/// `retry_recommended: false` with no diagnosis on the run's first not-done card: nothing
/// failed again yet, so the card does not say so.
#[test]
fn a_first_card_without_a_diagnosis_does_not_claim_the_checks_failed_again() {
    let (run, work, _) = tabby_row_run(RowTests::LooseAfterRepair);
    let card = orc_asks_person(
        &run,
        &work,
        json!({"workflow_id": work, "retry_recommended": false}),
    );
    assert!(recommended(&card).is_empty(), "{card}");
    let summary = card["summary"].as_str().unwrap();
    assert!(
        summary.starts_with("Not done: exact_strings. Checking again is not likely to pass without changes. Choose Check again to add a note with what to change, Accept as is to continue anyway, or Stop run."),
        "{summary}"
    );
    assert!(!summary.contains("failed again"), "{summary}");
}

/// The same loop found by Tamma itself: the person chose the recommended "Check again", the
/// repair round left the very same check failing, and the Orchestrator asked the person again
/// without saying anything about retries. The same checks already failed after a check again,
/// so the second card does not recommend it, and says so.
#[test]
fn the_same_checks_failing_again_after_check_again_are_not_recommended_again() {
    let (run, work, _) = tabby_row_run(RowTests::LooseAfterRepair);
    let first = orc_asks_person(&run, &work, json!({"workflow_id": work}));
    // The first time, checking again may still help: it is recommended, as before.
    assert_eq!(recommended(&first), ["Check again"], "{first}");
    assert_eq!(first["subject"]["retry_recommended"], true, "{first}");
    common::respond(&run.wf, &first, "request_revision", json!({}));
    let s = run.status(&work);
    assert_eq!(failed_checks(&s), ["exact_strings"], "{s}");
    assert_eq!(s["escalation"]["decides"], "orchestrator", "{s}");
    let second = orc_asks_person(&run, &work, json!({"workflow_id": work}));
    assert_ne!(second["task_id"], first["task_id"]);
    assert!(recommended(&second).is_empty(), "{second}");
    assert_eq!(second["subject"]["retry_recommended"], false, "{second}");
    let summary = second["summary"].as_str().unwrap();
    assert!(
        summary.starts_with("Not done: exact_strings. Checking again is not likely to pass: the same checks already failed again after the last check."),
        "{summary}"
    );
    // Held for the Orchestrator twice, and for the person twice.
    assert_eq!(run.h.events_of("WORKFLOW.RUN.NOT_DONE").len(), 4);
    // No second automatic pre-merge fix round after the person already sent exact_strings back.
    let push_fixes: Vec<Value> = run
        .h
        .events_of("WORKFLOW.RUN.FIXING")
        .into_iter()
        .filter(|e| e["stage_id"] == "push")
        .collect();
    assert_eq!(
        push_fixes.len(),
        1,
        "only the initial automatic fix round should run for exact_strings: {push_fixes:?}"
    );
    // Choosing "Accept as is" on the card breaks the loop and completes the run with override evidence.
    common::respond(
        &run.wf,
        &second,
        "accept",
        json!({"feedback": "Exact text is built at runtime and already verified."}),
    );
    let done = run.status(&work);
    assert_eq!(done["status"], "completed", "{done}");
    assert_eq!(done["completion_check"]["verdict"], "all_done", "{done}");
    assert_eq!(
        done["completion_check"]["overridden_checks"],
        json!(["exact_strings"])
    );
    let overrides = run.h.events_of(tamma_workflows::completion::OVERRIDE_EVENT);
    assert_eq!(overrides.len(), 1, "{overrides:?}");
    assert_eq!(overrides[0]["overridden_checks"], json!(["exact_strings"]));
}

/// The tabby brief and answer give many quoted strings (commands, routes, status codes,
/// field values, a quoted report); only the row the person asked the list to show must be
/// shown exact by a test. A run whose test compares that row exactly gets no repair item and
/// is not held.
#[test]
fn only_the_tabby_row_is_gated_and_a_correct_run_is_not_held() {
    let to_show: Vec<String> = asked::exact_to_show(&tabby_ledger(), None)
        .into_iter()
        .map(|(s, _)| s)
        .collect();
    assert_eq!(to_show, [TABBY_ROW]);
    assert!(asked::exact_given(&tabby_ledger(), None).len() > 5);
    let (run, work, s) = tabby_row_run(RowTests::Exact);
    assert!(failed_checks(&s).is_empty(), "{s}");
    assert!(run.h.events_of("WORKFLOW.RUN.FIXING").is_empty());
    assert!(run.h.events_of("WORKFLOW.RUN.NOT_DONE").is_empty());
    assert!(common::pending_task(&run.wf, &work).is_null());
}

/// A reply on the plan's card that says something the person asked for is not wanted is
/// recorded, never built, and the person is asked, on a card quoting that reply, whether to
/// drop what they asked for.
#[test]
fn a_reply_that_says_an_item_is_not_wanted_asks_the_person_to_drop_it() {
    let run = open(Harness::new());
    for _ in 0..3 {
        run.h.agent.push_body(
            K::Plan,
            tamma_workflows::documents::examples::valid_example(K::Plan),
        );
    }
    let (work, req) = run.start_messages(
        "adl.plan",
        None,
        &[(
            "m1",
            "Export invoices as CSV.\n\n- Also export the invoices as PDF.",
        )],
    );
    run.approve(&req);
    let task = common::pending_task(&run.wf, &work);
    assert_eq!(task["reason"], "ValidationExhausted", "{task}");
    common::respond(
        &run.wf,
        &task,
        "request_revision",
        json!({"feedback": "We don't need the PDF export."}),
    );
    let ledger = run.ledger(&work);
    let items = ledger["items"].as_array().unwrap();
    assert_eq!(
        items[2]["quote"], "We don't need the PDF export.",
        "{ledger}"
    );
    assert_eq!(items[2]["role"], "exclusion", "{ledger}");
    assert_eq!(items[1]["proposed_by"], task["task_id"], "{ledger}");
    let added = run.h.events_of("REQUIREMENTS.ASKED.ADDED");
    assert_eq!(added[0]["notWanted"], json!(["ASK-3"]));
    assert_eq!(added[0]["proposedDrops"], json!(["ASK-2"]));
    let card = common::pending_task(&run.wf, &work);
    assert_eq!(card["kind"], asked::TASK_KIND, "{card}");
    let summary = card["summary"].as_str().unwrap();
    assert!(
        summary.contains("\"Also export the invoices as PDF.\"")
            && summary.contains(&format!(
                "Your reply on card {} says: \"We don't need the PDF export.\"",
                task["task_id"].as_str().unwrap()
            )),
        "{summary}"
    );
}

// ---------------------------------------------------------------------------------------
// Review round 5 of #574 (03c3bfb8).

/// The wake the Orchestrator reads for a run held for it says it decides; it never tells it
/// that the person decides.
#[test]
fn r5_h2_the_wake_for_a_run_held_for_the_orchestrator_does_not_say_the_person_decides() {
    let (run, _work, _s) = tabby_row_run(RowTests::LooseAfterRepair);
    let wakes = run_wakes(&run, "run.not_done");
    let db =
        rusqlite::Connection::open(run.h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let body: String = db
        .query_row(
            "SELECT body FROM orc_messages WHERE message_id = ?1",
            [&wakes[0]],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        !body.contains("they decide how to go on") && !body.contains("Tell the person"),
        "{body}"
    );
}

/// A restart drives every escalated run again. A run held for the Orchestrator waits for its
/// decision: it is not checked again, no repair round starts, nobody is woken twice, and it is
/// never "done".
#[test]
fn r5_h4_a_restart_leaves_a_run_held_for_the_orchestrator_as_it_was() {
    let (run, work, s) = tabby_row_run(RowTests::LooseAfterRepair);
    assert_eq!(s["escalation"]["decides"], "orchestrator", "{s}");
    let count = || {
        (
            run.h.events_of("WORKFLOW.RUN.FIXING").len(),
            run.h.events_of("WORKFLOW.RUN.NOT_DONE").len(),
            run.h.events_of("WORKFLOW.RUN.COMPLETED").len(),
            run_wakes(&run, "run.not_done").len(),
            run.h.implementer.calls().len(),
            run.h.runner.calls().len(),
        )
    };
    let before = count();
    run.wf.drive(&work).unwrap();
    run.wf.drive(&work).unwrap();
    let after = count();
    let s = run.status(&work);
    assert_eq!(s["status"], "escalated", "{s}");
    assert_eq!(s["escalation"]["decides"], "orchestrator", "{s}");
    assert_eq!(before, after);
}

/// Each change of the asked row is a mutation run in the completion check's own checkout, and
/// each one is recorded with which point it changed, which tests failed and how long it took.
/// The runs are made once, before merge: the landed commit, with the same diff, reuses the
/// verdict and starts no new mutation run. The run's worktree is never changed.
#[test]
fn each_mutation_of_the_asked_row_is_recorded_with_its_cost() {
    let (run, work, s) = tabby_row_run(RowTests::Exact);
    assert_eq!(s["completion_check"]["verdict"], "all_done", "{s}");
    let mutated = run.h.events_of("WORKFLOW.EXACT_STRING.MUTATED");
    let points: Vec<_> = mutated.iter().map(|e| e["point"].clone()).collect();
    assert_eq!(
        points,
        [json!("first"), json!("last"), json!("inner")],
        "{mutated:?}"
    );
    // The landed commit's check ran the tests once more, and no mutation.
    let checkouts: Vec<_> = run
        .h
        .runner
        .calls()
        .into_iter()
        .filter(|(d, _)| d.to_string_lossy().contains("tamma-verify-"))
        .map(|(d, _)| d)
        .collect();
    let landed = checkouts.last().unwrap();
    assert_eq!(
        checkouts.iter().filter(|d| *d == landed).count(),
        1,
        "{checkouts:?}"
    );
    for e in &mutated {
        assert_eq!(e["workflow_id"], work.as_str(), "{e}");
        assert_eq!(e["origin"], "ASK-28", "{e}");
        assert_eq!(e["caught"], true, "{e}");
        assert_eq!(e["failed_tests"], 1, "{e}");
        assert_eq!(e["failed_test_names"], json!(["row"]), "{e}");
        assert!(e["duration_ms"].is_u64(), "{e}");
    }
    // The run's worktree still holds the row as written.
    let calls = run.h.runner.calls();
    let dirs: std::collections::BTreeSet<_> = calls.iter().map(|(d, _)| d.clone()).collect();
    for d in dirs.iter().filter(|d| d.join("src/row.js").exists()) {
        assert_eq!(
            std::fs::read_to_string(d.join("src/row.js")).unwrap(),
            ROW_CODE
        );
    }
}

/// Tests that compare the row only after `plain()` leave a change of it unnoticed: the row is
/// not proven, and the recorded runs show which change no test caught.
#[test]
fn a_loose_comparison_leaves_a_mutation_uncaught_and_says_so() {
    let (run, _work, _s) = tabby_row_run(RowTests::LooseAfterRepair);
    let mutated = run.h.events_of("WORKFLOW.EXACT_STRING.MUTATED");
    assert!(
        mutated
            .iter()
            .any(|e| e["caught"] == false && e["failed_tests"] == 0),
        "{mutated:?}"
    );
}

// ---------------------------------------------------------------------------------------
// #1220: a line that names something next to an asked item is not a drop.

const FREE_ID: &str = "msg-free";
/// `ASK-1` and `ASK-2`.
const FREE: &str =
    "- When a booking is cancelled, the room is free for that time again.\n- Follow CONTRIBUTING.md.";
/// Shares two of its three words with `ASK-1`, and nobody asked for it.
const NEXT_TO_IT: &str = "Restoring a cancelled booking";
/// Puts `ASK-1` itself out of scope.
const DROPS_IT: &str = "Freeing the room when a booking is cancelled";

fn ids(of: &[&str]) -> Vec<String> {
    of.iter().map(|i| (*i).to_owned()).collect()
}

/// Requirements whose criterion delivers `asks`, with `scope` as the out of scope list.
fn scoped(asks: &[&str], scope: Value) -> Value {
    let mut reply = write_reply(&ids(asks), &[]);
    reply["outOfScope"] = scope;
    reply
}

/// Starts the request [`FREE`] as `definition`, each write reply in `replies` in turn.
fn start_free(run: &Run, replies: &[Value]) -> (String, String) {
    for r in replies {
        run.model.push("write", r.clone());
    }
    run.start_messages("adl.plan", None, &[(FREE_ID, FREE)])
}

fn proposed(run: &Run, work: &str) -> Vec<String> {
    run.ledger(work)["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i.get("proposed_drop").is_some())
        .map(|i| i["id"].as_str().unwrap().to_owned())
        .collect()
}

fn drop_cards(run: &Run, work: &str) -> usize {
    run.wf.task_inbox(json!({"workflow_id": work})).unwrap()["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["kind"] == asked::TASK_KIND)
        .count()
}

/// The case of #1220: a criterion delivers the item and the out of scope list names something
/// next to it. The same reply twice is asked about once, and no card asks the person to drop
/// what they asked for.
#[test]
fn a_line_next_to_a_delivered_item_never_makes_a_drop_card() {
    let run = open(Harness::new());
    let reply = scoped(&["ASK-1", "ASK-2"], json!([NEXT_TO_IT]));
    let (work, req) = start_free(&run, &[reply.clone(), reply]);
    let write = run.model.prompts("write");
    assert_eq!(write.len(), 2, "asked about once");
    let r = run.requirements(&req);
    assert!(
        r["document"].as_str().unwrap().contains(NEXT_TO_IT),
        "the person sees the list before approving: {r}"
    );
    run.approve(&req);
    assert_eq!(drop_cards(&run, &work), 0);
    assert_eq!(proposed(&run, &work), Vec::<String>::new());
    let s = run.status(&work);
    assert_eq!(s["status"], "completed", "{s}");
}

/// The same line in a plan: asked about once, then its answer stands.
#[test]
fn a_plan_line_next_to_a_delivered_item_is_sent_back_once() {
    let run = open(Harness::new());
    *run.chat.left_out.lock().unwrap() = Some(false);
    let mut plan = tamma_workflows::documents::examples::valid_example(K::Plan);
    plan["acceptanceTests"] = json!([{"criterion": "AC-1", "test": "ac1_is_met"}]);
    plan["summary"] = json!(format!("Out of scope: {NEXT_TO_IT}."));
    for _ in 0..6 {
        run.h.agent.push_body(K::Plan, plan.clone());
    }
    let (work, req) = start_free(&run, &[scoped(&["ASK-1", "ASK-2"], json!([]))]);
    run.approve(&req);
    let s = run.status(&work);
    assert_eq!(s["status"], "completed", "{:?}", run.repair_codes("plan"));
    assert_eq!(run.repair_codes("plan").len(), 1);
}

/// With no repair left there is nobody to ask, so shared words never end on the person's card.
#[test]
fn a_plan_line_next_to_an_item_in_the_last_reply_stands() {
    let run = open(Harness::new());
    *run.chat.left_out.lock().unwrap() = Some(false);
    let mut silent = tamma_workflows::documents::examples::valid_example(K::Plan);
    silent.as_object_mut().unwrap().remove("acceptanceTests");
    let mut plan = silent.clone();
    plan["acceptanceTests"] = json!([{"criterion": "AC-1", "test": "ac1_is_met"}]);
    plan["summary"] = json!(format!("Out of scope: {NEXT_TO_IT}."));
    for body in [silent.clone(), silent, plan.clone(), plan] {
        run.h.agent.push_body(K::Plan, body);
    }
    let (work, req) = start_free(&run, &[scoped(&["ASK-1", "ASK-2"], json!([]))]);
    run.approve(&req);
    let codes = run.repair_codes("plan");
    assert_eq!(run.status(&work)["status"], "completed", "{codes:?}");
    assert!(!codes.contains(&asked::UNCLEAR.to_owned()), "{codes:?}");
}

/// Delivers a SPEC.md with `line` for the request [`FREE`]; the completion check answers
/// `left_out` for a line that only shares words with an item. (verdict, lines asked about)
fn delivered_with(line: &str, left_out: Option<bool>) -> (String, Vec<Value>) {
    let (h, repo) = Harness::new().with_git();
    let run = open(h);
    *run.chat.left_out.lock().unwrap() = left_out;
    let spec = format!("## Bookings\n\n{line}\n");
    run.h.implementer.on(
        ImplementPhase::Green,
        &[
            ("SPEC.md", spec.as_str()),
            (
                "tests/free.rs",
                "#[test]\nfn ac1_frees() { assert!(true); }\n",
            ),
        ],
    );
    run.h.runner.outcomes(&[false, true, true, true, true]);
    run.model
        .push("write", scoped(&["ASK-1", "ASK-2"], json!([])));
    let (work, req) = run.start_messages("adl.issue-to-pr", Some(&repo), &[(FREE_ID, FREE)]);
    run.approve(&req);
    let s = run.status(&work);
    let verdict = s["completion_check"]["verdict"]
        .as_str()
        .unwrap_or_else(|| panic!("{s} {:?}", run.h.event_types()))
        .to_owned();
    let lines = run.chat.lines_asked.lock().unwrap().clone();
    (verdict, lines)
}

/// The same line in the delivered SPEC.md: the completion check says whether it leaves the
/// item out.
#[test]
fn a_delivered_line_next_to_an_item_is_done_when_the_check_says_it_leaves_nothing_out() {
    let (verdict, lines) = delivered_with(&format!("{NEXT_TO_IT} is not supported."), Some(false));
    assert_eq!(verdict, "all_done");
    // The check after the merge reuses the answer given before it, for the same lines.
    assert_eq!(lines.len(), 1, "{lines:?}");
}

/// The writer can say so in its first reply: `drops` is empty, and nothing is sent back.
#[test]
fn a_line_that_says_it_drops_nothing_is_accepted_at_once() {
    let run = open(Harness::new());
    let scope = json!([{"description": NEXT_TO_IT, "drops": []}]);
    let (work, req) = start_free(&run, &[scoped(&["ASK-1", "ASK-2"], scope)]);
    let write = run.model.prompts("write");
    assert_eq!(write.len(), 1);
    assert!(write[0].contains("\"drops\""), "the writer is told how");
    assert_eq!(proposed(&run, &work), Vec::<String>::new());
    let doc = run.requirements(&req)["document"].to_string();
    assert!(doc.contains(NEXT_TO_IT), "{doc}");
}

/// An item that is really put out of scope: sent back the first time, also when a criterion
/// lists it, and on the person's card when the writer names it or no criterion delivers it.
#[test]
fn an_item_put_out_of_scope_reaches_the_person_with_and_without_a_criterion() {
    let named = json!([{"description": DROPS_IT, "drops": ["ask-1"]}]);
    let by_id = json!([format!("ASK-1: {DROPS_IT}")]);
    for (case, asks, second) in [
        ("named", &["ASK-1", "ASK-2"][..], named.clone()),
        ("id in the line", &["ASK-1", "ASK-2"][..], by_id),
        ("named, no criterion", &["ASK-2"][..], named),
        ("no criterion", &["ASK-2"][..], json!([DROPS_IT])),
    ] {
        let run = open(Harness::new());
        let first = scoped(asks, json!([DROPS_IT]));
        let (work, req) = start_free(&run, &[first, scoped(asks, second)]);
        let write = run.model.prompts("write");
        assert_eq!(write.len(), 2, "{case}");
        assert!(write[1].contains(asked::RETRY_NOTE), "{case}");
        assert_eq!(proposed(&run, &work), ["ASK-1"], "{case}");
        run.approve(&req);
        let task = common::pending_task(&run.wf, &work);
        assert_eq!(task["kind"], asked::TASK_KIND, "{case}: {task}");
        let summary = task["summary"].as_str().unwrap();
        assert!(summary.contains(DROPS_IT), "{case}: {summary}");
    }
}

/// An item no criterion delivers goes to the person for that reason. The card quotes a line
/// next to it as what the document also says, never as the reason.
#[test]
fn an_undelivered_item_is_not_blamed_on_a_line_next_to_it() {
    let run = open(Harness::new());
    let reply = scoped(&["ASK-2"], json!([NEXT_TO_IT]));
    let (work, req) = start_free(&run, &[reply.clone(), reply]);
    run.approve(&req);
    let task = common::pending_task(&run.wf, &work);
    let summary = task["summary"].as_str().unwrap();
    assert!(
        summary.contains(&format!(
            "no acceptance criterion delivers it (they also say \"{NEXT_TO_IT}\")"
        )),
        "{summary}"
    );
}

/// A plan that names the item it leaves out is sent back every time, and never accepted.
#[test]
fn a_plan_that_names_an_item_as_out_of_scope_is_never_accepted() {
    let run = open(Harness::new());
    let mut plan = tamma_workflows::documents::examples::valid_example(K::Plan);
    plan["acceptanceTests"] = json!([{"criterion": "AC-1", "test": "ac1_is_met"}]);
    plan["summary"] = json!(format!("Out of scope: {DROPS_IT} (ASK-1)."));
    for _ in 0..6 {
        run.h.agent.push_body(K::Plan, plan.clone());
    }
    let (work, req) = start_free(&run, &[scoped(&["ASK-1", "ASK-2"], json!([]))]);
    run.approve(&req);
    assert_eq!(run.status(&work)["status"], "waiting");
    let codes = run.repair_codes("plan");
    assert!(codes.len() > 1, "{codes:?}");
    assert!(codes.iter().all(|c| c == asked::CONTRADICTED), "{codes:?}");
}

/// Delivered text that leaves the item out: found when the check says so, when it does not
/// answer, and, for a line that names the item, whatever it says.
#[test]
fn a_delivered_line_that_leaves_an_item_out_is_not_done() {
    let line = format!("{DROPS_IT} is not supported.");
    for answer in [Some(true), None] {
        let (verdict, lines) = delivered_with(&line, answer);
        assert_eq!(verdict, "not_finished", "{answer:?}");
        assert!(lines[0].to_string().contains(DROPS_IT), "{lines:?}");
    }
    let (verdict, lines) = delivered_with(&format!("ASK-1: {line}"), Some(false));
    assert_eq!(verdict, "not_finished");
    assert!(lines.is_empty(), "the id already says so: {lines:?}");
}

/// The three later documents tell a line that names an item from one that shares its words.
#[test]
fn later_documents_tell_a_named_item_from_shared_words() {
    let l = asked::build(&[Source {
        id: FREE_ID.into(),
        kind: SourceKind::Message,
        text: FREE.into(),
    }]);
    let count = |found: Vec<tamma_workflows::documents::Violation>, code: &str| {
        found.iter().filter(|v| v.code == code).count()
    };
    for kind in [K::Plan, K::TestSpec, K::UxSpec] {
        for (line, by_id, unclear) in [
            (format!("Out of scope: {NEXT_TO_IT}."), 0, 1),
            (format!("Out of scope: {DROPS_IT}."), 0, 1),
            (format!("Out of scope: {DROPS_IT} (ASK-1)."), 1, 0),
            (format!("ASK-1: {DROPS_IT} is not supported."), 1, 0),
            (format!("AC-1: {DROPS_IT}."), 0, 0),
        ] {
            let body = json!({"summary": line});
            let named = asked::document_violations(&l, kind, &body, None);
            assert_eq!(count(named, asked::CONTRADICTED), by_id, "{kind:?} {line}");
            let shared = asked::unclear_violations(&l, kind, &body);
            assert_eq!(count(shared, asked::UNCLEAR), unclear, "{kind:?} {line}");
        }
    }
}

/// Arabic: `drops` works in any language. By words, only the out of scope list is read, and
/// only words spelled the same count; the phrases that say "not supported" are English.
#[test]
fn an_arabic_item_is_linked_by_id_like_any_other() {
    const ASK: &str = "عند إلغاء الحجز تصبح الغرفة متاحة في ذلك الوقت.";
    const NEXT: &str = "استعادة الحجز عند إلغاء";
    const DROP: &str = "إتاحة الغرفة عند إلغاء الحجز";
    let start = |replies: &[Value]| {
        let run = open(Harness::new());
        for r in replies {
            run.model.push("write", r.clone());
        }
        let (work, _) = run.start_messages("adl.plan", None, &[(FREE_ID, ASK)]);
        (run.model.prompts("write").len(), proposed(&run, &work))
    };
    let next = scoped(&["ASK-1"], json!([NEXT]));
    assert_eq!(start(&[next.clone(), next]), (2, vec![]));
    let named = json!([{"description": DROP, "drops": ["ASK-1"]}]);
    assert_eq!(
        start(&[scoped(&["ASK-1"], json!([DROP])), scoped(&["ASK-1"], named)]),
        (2, ids(&["ASK-1"]))
    );
}

/// Each line that shares an item's words is asked about, so an answer about one never hides
/// another; a narrower clause of the same sentence is not asked about again.
#[test]
fn every_line_that_shares_an_items_words_is_found() {
    let l = asked::build(&[Source {
        id: FREE_ID.into(),
        kind: SourceKind::Message,
        text: FREE.into(),
    }]);
    let first = format!("{NEXT_TO_IT} is not supported.");
    let second = format!("{DROPS_IT} is not supported.");
    let clauses = |text: &str| -> Vec<(String, bool)> {
        asked::contradictions(&l, text, &[])
            .into_iter()
            .map(|f| (f.clause, f.by_id))
            .collect()
    };
    assert_eq!(
        clauses(&format!("{first}\n\n{second}\n\n{second}")),
        [(first.clone(), false), (second.clone(), false)]
    );
    // Once a line names the item, that is the answer.
    assert_eq!(
        clauses(&format!("{first}\n\n{second}\n\nASK-1 is out of scope.")),
        [("ASK-1 is out of scope.".to_owned(), true)]
    );
    let problems = asked::requirements_problems(
        &l,
        "## Acceptance criteria\n\n- AC-1: Works. [asks ASK-1, ASK-2]\n",
        &[NEXT_TO_IT, DROPS_IT].map(|text| asked::ScopeLine {
            text: text.into(),
            drops: None,
        }),
    );
    assert_eq!(problems.len(), 1);
    assert!(!problems[0].left_out);
    let note = asked::retry_note(&problems);
    assert!(
        note.contains(NEXT_TO_IT) && note.contains(DROPS_IT),
        "{note}"
    );
}
