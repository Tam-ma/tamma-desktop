//! The act-event contract (`docs/spec/ACT-EVENTS.md`): every tool call of every provider and
//! every Tamma tool emits `ACT.TOOL.STARTED` / `ACT.TOOL.COMPLETED` with the required fields and
//! no content, and what an agent changes in its checkout is read from the checkout itself.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};
use tamma_core::act_events as act;
use tamma_providers::driver::{ApprovalRequest, SessionInventory, TurnEvent};
use tamma_providers::events::ProviderEvent;
use tamma_providers::tool_actions::ToolSet;
use tamma_providers::turns::{replay_turn, replay_turns};

/// Text a tool's output and input carry in these tests: none of it may reach an event.
/// The thread `replay_turns` tags its turns with: a stage's delegated thread.
const REPLAY_THREAD: &str = "wf-replay:implement";
const SECRET_OUTPUT: &str = "OUTPUT-CONTENT-7f3a";
const FILE_CONTENT: &str = "FILE-CONTENT-91bc";
const ENV_VALUE: &str = "ENV-VALUE-55d0";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "T")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "T")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", dir)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn repo() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(dir.path()).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    std::fs::write(root.join("a.txt"), "one\n").unwrap();
    std::fs::write(root.join("b.txt"), "bee\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "first"]);
    (dir, root)
}

fn started(id: &str, name: &str, input: Value) -> TurnEvent {
    started_in(None, id, name, input)
}

/// A call a harness with tool set `set` started.
fn started_in(set: Option<ToolSet>, id: &str, name: &str, input: Value) -> TurnEvent {
    TurnEvent::ToolCallStarted {
        call_id: id.into(),
        name: name.into(),
        input,
        tool_set: set,
    }
}

fn completed(id: &str) -> TurnEvent {
    TurnEvent::ToolCallCompleted {
        call_id: id.into(),
        output: SECRET_OUTPUT.into(),
        is_error: false,
        exit_code: Some(0),
    }
}

fn acts(events: &[ProviderEvent]) -> Vec<&ProviderEvent> {
    events
        .iter()
        .filter(|e| e.event_type.starts_with("ACT."))
        .collect()
}

/// Every act event: required fields, tags, and no content anywhere.
fn assert_contract(events: &[ProviderEvent]) {
    for e in acts(events) {
        assert!(act::ALL_TYPES.contains(&e.event_type), "{}", e.event_type);
        assert!(
            act::missing_fields(e.event_type, &e.payload).is_empty(),
            "{} {}",
            e.event_type,
            e.payload
        );
        assert!(
            e.payload.get("dropped").is_none(),
            "the recorder emits only contract fields: {} {}",
            e.event_type,
            e.payload
        );
        assert!(
            act::content_keys(&e.payload).is_empty(),
            "{} {}",
            e.event_type,
            e.payload
        );
        let text = e.payload.to_string();
        // The messages name which value leaked by its place, never the value.
        for (i, leaked) in [SECRET_OUTPUT, FILE_CONTENT, ENV_VALUE].iter().enumerate() {
            assert!(
                !text.contains(leaked),
                "{} holds content value #{i}",
                e.event_type
            );
        }
        // One tag, the thread: small, and a thread's acts are one tag query.
        assert_eq!(
            e.tags,
            vec![(act::TAG_THREAD, REPLAY_THREAD.to_owned())],
            "{}",
            e.event_type
        );
        // The thread names the workflow, so it is read from the tag, not stored.
        assert!(e.payload.get("workflowId").is_none(), "{}", e.payload);
        assert_eq!(
            act::envelope(e.event_type, &e.payload, Some(REPLAY_THREAD)).workflow_id,
            Some("wf-replay")
        );
        // What a reader fills back in is never stored (`act::slim`), but for the null
        // `toolName` that marks a completion with no recorded start.
        let p = e.payload.as_object().unwrap();
        assert!(
            p.iter()
                .all(|(k, v)| !v.is_null()
                    || (e.event_type == act::TOOL_COMPLETED && k == "toolName")),
            "{}",
            e.payload
        );
        assert_ne!(
            p.get("decision").and_then(Value::as_str),
            Some(act::default_decision(e.event_type))
        );
        assert_ne!(p.get("decidedBy"), Some(&json!(act::DEFAULT_DECIDED_BY)));
        if let Some(decision) = e.payload.get("decision") {
            assert!(
                ["auto", "asked", "denied", "pending", "unknown"]
                    .contains(&decision.as_str().unwrap()),
                "{}",
                e.payload
            );
        }
        assert!(
            text.len() <= act::MAX_EVENT_BYTES,
            "{} is {} bytes",
            e.event_type,
            text.len()
        );
    }
}

fn of_type<'a>(events: &'a [ProviderEvent], t: &str) -> Vec<&'a Value> {
    events
        .iter()
        .filter(|e| e.event_type == t)
        .map(|e| &e.payload)
        .collect()
}

#[test]
fn an_agent_turn_records_its_edits_reads_commits_and_branch_switch() {
    let (_dir, root) = repo();
    let r = root.clone();
    let events = replay_turn(Some(root.clone()), false, |emit| {
        emit(TurnEvent::SessionStarted {
            native_thread_id: "session-1".into(),
        });
        // Edit with a tool.
        let edit =
            json!({"file_path": r.join("a.txt"), "old_string": "one", "new_string": FILE_CONTENT});
        emit(started("t-edit", "Edit", edit));
        std::fs::write(r.join("a.txt"), FILE_CONTENT).unwrap();
        emit(completed("t-edit"));
        // Edit with `sed` in the shell: only the checkout tells.
        // The command line is the act (redacted); the file's new content never shows.
        let sed = format!("SECRET_TOKEN={ENV_VALUE} sed -i '' 's/bee/BEE/' b.txt");
        emit(started("t-sed", "Bash", json!({"command": sed})));
        std::fs::write(r.join("b.txt"), FILE_CONTENT).unwrap();
        emit(completed("t-sed"));
        // A read: path only, and no checkout read after it.
        emit(started(
            "t-read",
            "Read",
            json!({"file_path": r.join("a.txt")}),
        ));
        emit(completed("t-read"));
        // Two commits in two tool calls.
        emit(started(
            "t-c1",
            "Bash",
            json!({"command": "git commit -am one"}),
        ));
        git(&r, &["commit", "-q", "-m", "one", "--", "a.txt"]);
        emit(completed("t-c1"));
        emit(started(
            "t-c2",
            "Bash",
            json!({"command": "git commit -am two"}),
        ));
        git(&r, &["commit", "-q", "-am", "two"]);
        emit(completed("t-c2"));
        // Switch to a new branch.
        emit(started(
            "t-sw",
            "Bash",
            json!({"command": "git switch -c feat"}),
        ));
        git(&r, &["switch", "-q", "-c", "feat"]);
        emit(completed("t-sw"));
    });
    assert_contract(&events);

    let starts = of_type(&events, act::TOOL_STARTED);
    let ends = of_type(&events, act::TOOL_COMPLETED);
    assert_eq!(starts.len(), 6);
    assert_eq!(ends.len(), 6);
    for (s, e) in starts.iter().zip(&ends) {
        assert_eq!(s["toolCallId"], e["toolCallId"], "start and end pair up");
        let (se, ee) = (
            act::envelope(act::TOOL_STARTED, s, Some(REPLAY_THREAD)),
            act::envelope(act::TOOL_COMPLETED, e, Some(REPLAY_THREAD)),
        );
        // Timing ids: both carry the workflow and turn; the start names the stage and phase,
        // which its completion (paired on `turnId` and `toolCallId`) doesn't repeat.
        assert_eq!(s["turnId"], e["turnId"]);
        assert_eq!(se.workflow_id, Some("wf-replay"));
        assert_eq!(ee.workflow_id, Some("wf-replay"));
        assert_eq!(
            (&s["stageId"], &s["phase"]),
            (&json!("implement"), &json!("implement"))
        );
        assert!(e.get("stageId").is_none() && e.get("phase").is_none());
        assert_eq!(e["status"], "ok");
        assert_eq!(e["outputBytes"], SECRET_OUTPUT.len());
        assert_eq!(se.decision, Some("pending"), "no one was asked: {s}");
        assert_eq!(ee.decision, Some("auto"), "no one was asked: {e}");
        assert_eq!(se.decided_by, Some("harness"));
        assert_eq!(
            ee.decided_by, None,
            "a completion with a start names no decider"
        );
        assert!(
            e.get("actionId").is_none() && e.get("toolName").is_none(),
            "a completion with a start repeats none of it: {e}"
        );
    }
    assert_eq!(starts[0]["kind"], "file_write");
    assert_eq!(starts[0]["paths"], json!(["a.txt"]));
    assert_eq!(starts[0]["actionId"], "fs.write");
    assert_eq!(starts[1]["kind"], "shell");
    assert_eq!(starts[1]["program"], "sed");
    assert_eq!(
        starts[1]["command"], "SECRET_TOKEN=[REDACTED] sed -i <arg> <arg> <arg>",
        "the command line, with the environment value hidden"
    );
    assert_eq!(starts[1]["cwd"], ".");
    assert_eq!(starts[2]["kind"], "file_read");
    assert_eq!(starts[2]["paths"], json!(["a.txt"]));
    assert_eq!(starts[2]["actionId"], "fs.read");
    assert_eq!(ends[1]["exitCode"], 0);

    // Each editing call's completion carries the files it changed; the read's carries none, and
    // no standalone file event repeats them.
    assert!(of_type(&events, act::FILES_CHANGED).is_empty());
    let completion = |id: &str| -> &Value {
        of_type(&events, act::TOOL_COMPLETED)
            .into_iter()
            .find(|e| e["toolCallId"] == id)
            .unwrap()
    };
    for (id, path) in [("t-edit", "a.txt"), ("t-sed", "b.txt")] {
        let changed = act::changed_files(act::TOOL_COMPLETED, completion(id)).unwrap();
        assert_eq!(
            changed.files,
            [json!({"path": path, "kind": "modified"})],
            "{id}"
        );
        assert_eq!((changed.total, changed.action_id), (Some(1), "fs.write"));
    }
    assert!(completion("t-read").get("changed").is_none());

    // The commits, with their real shas and parents, each on its own tool call.
    let commits = of_type(&events, act::GIT_COMMITTED);
    assert_eq!(commits.len(), 2);
    let head = git(&root, &["rev-parse", "HEAD"]);
    let parent = git(&root, &["rev-parse", "HEAD~1"]);
    assert_eq!(commits[0]["toolCallId"], "t-c1");
    assert_eq!(commits[0]["sha"], parent);
    assert!(
        commits[0].get("subject").is_none(),
        "never the commit message"
    );
    assert_eq!(commits[0]["actionId"], "git.commit");
    assert_eq!(commits[1]["toolCallId"], "t-c2");
    assert_eq!(commits[1]["sha"], head);
    assert_eq!(commits[1]["parents"], json!([parent]));
    assert_eq!(commits[1]["branch"], "main");

    let created = of_type(&events, act::GIT_BRANCH_CREATED);
    assert_eq!(created.len(), 1);
    assert_eq!(created[0]["branch"], "feat");
    assert_eq!(created[0]["sha"], head);
    let switched = of_type(&events, act::GIT_BRANCH_SWITCHED);
    assert_eq!(switched.len(), 1);
    assert_eq!(
        (switched[0]["from"].as_str(), switched[0]["to"].as_str()),
        (Some("main"), Some("feat"))
    );
    assert_eq!(switched[0]["toolCallId"], "t-sw");
    assert_eq!(switched[0]["actionId"], "git.switch.ref");
    assert_eq!(switched[0]["level"], 20);

    // Nothing else: no stray git or file events, one session start and end.
    let types: Vec<&str> = acts(&events).iter().map(|e| e.event_type).collect();
    let other: Vec<&&str> = types
        .iter()
        .filter(|t| {
            ![
                act::TOOL_STARTED,
                act::TOOL_COMPLETED,
                act::FILES_CHANGED,
                act::GIT_COMMITTED,
                act::GIT_BRANCH_CREATED,
                act::GIT_BRANCH_SWITCHED,
                act::SESSION_STARTED,
                act::SESSION_ENDED,
                act::MCP_CONFIGURED,
            ]
            .contains(t)
        })
        .collect();
    assert!(other.is_empty(), "unexpected act events: {other:?}");
    let ended = of_type(&events, act::SESSION_ENDED);
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0]["toolCalls"], 6);
    assert_eq!(ended[0]["status"], "completed");
}

#[test]
fn a_cut_off_turn_still_records_what_it_changed() {
    let (_dir, root) = repo();
    let r = root.clone();
    let events = replay_turn(Some(root), true, |emit| {
        emit(started("t-run", "Bash", json!({"command": "./build.sh"})));
        std::fs::write(r.join("a.txt"), FILE_CONTENT).unwrap();
        git(&r, &["commit", "-q", "-am", "mid-turn"]);
        std::fs::write(r.join("new.txt"), FILE_CONTENT).unwrap();
        // The turn is cut off before the tool reports its end.
    });
    assert_contract(&events);
    let ends = of_type(&events, act::TOOL_COMPLETED);
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0]["status"], "cut_off");
    assert_eq!(ends[0]["toolCallId"], "t-run");
    let files = of_type(&events, act::FILES_CHANGED);
    assert_eq!(files.len(), 1);
    assert_eq!(
        files[0]["toolCallId"],
        Value::Null,
        "read at the turn's end"
    );
    assert_eq!(
        files[0]["files"],
        json!([{"path": "new.txt", "kind": "created"}])
    );
    let commits = of_type(&events, act::GIT_COMMITTED);
    assert_eq!(commits.len(), 1);
    assert!(
        commits[0].get("subject").is_none(),
        "never the commit message"
    );
    assert_eq!(
        of_type(&events, act::SESSION_ENDED)[0]["status"],
        "cancelled"
    );
}

/// A turn with no checkout reads nothing, and its end says so; it is told apart from one whose
/// checkout couldn't be read.
#[test]
fn a_turn_with_no_checkout_says_so_at_its_end() {
    let dir = tempfile::tempdir().unwrap();
    let plain = tamma_core::paths::canonicalize(dir.path()).unwrap();
    for cwd in [Some(plain.clone()), None] {
        let p = plain.clone();
        let events = replay_turn(cwd, false, |emit| {
            emit(started("t-edit", "Edit", json!({"file_path": "a.txt"})));
            std::fs::write(p.join("a.txt"), FILE_CONTENT).unwrap();
            emit(completed("t-edit"));
        });
        assert_contract(&events);
        assert!(of_type(&events, act::FILES_CHANGED).is_empty());
        assert_eq!(of_type(&events, act::SESSION_ENDED)[0]["checkout"], "none");
    }
}

/// A checkout that can't be read is recorded as unread, never as nothing changed: on each call
/// until a read works (that read becomes the first, so its own call's changes stay unknown), on
/// a later call whose read fails, and at the turn's end, which says the first read failed.
#[cfg(unix)]
#[test]
fn an_unreadable_checkout_is_recorded_as_unread() {
    let (_dir, root) = repo();
    let r = root.clone();
    // A linked `.git` is refused (the checkout's git folders must be its own).
    let unlink = |r: &Path| {
        std::fs::remove_file(r.join(".git")).unwrap();
        std::fs::rename(r.join("git-real"), r.join(".git")).unwrap();
    };
    let link = |r: &Path| {
        std::fs::rename(r.join(".git"), r.join("git-real")).unwrap();
        std::os::unix::fs::symlink(r.join("git-real"), r.join(".git")).unwrap();
    };
    link(&root);
    let events = replay_turn(Some(root), false, |emit| {
        let edit = |id: &str, file: &str| {
            emit(started(id, "Edit", json!({"file_path": file})));
            std::fs::write(r.join(file), FILE_CONTENT).unwrap();
            emit(completed(id));
        };
        edit("t-1", "one.txt");
        unlink(&r);
        edit("t-2", "two.txt");
        edit("t-3", "three.txt");
        link(&r);
        edit("t-4", "four.txt");
    });
    assert_contract(&events);
    let files = of_type(&events, act::FILES_CHANGED);
    let unread = |e: &Value| {
        e["files"] == json!([]) && e["count"] == Value::Null && e["truncated"] == json!(true)
    };
    let ids: Vec<(&Value, bool)> = files
        .iter()
        .map(|e| (&e["toolCallId"], unread(e)))
        .collect();
    // An unread read is its own event, never folded into the call's completion; t-3's read
    // worked, so its change rides on its completion.
    assert_eq!(
        ids,
        vec![
            (&json!("t-1"), true),
            (&json!("t-2"), true),
            (&json!("t-4"), true),
            (&Value::Null, true),
        ]
    );
    let changed: Vec<(&Value, Option<&Value>)> = of_type(&events, act::TOOL_COMPLETED)
        .iter()
        .map(|e| (&e["toolCallId"], e.get("changed")))
        .collect();
    let three = json!({"files": [{"path": "three.txt", "kind": "created"}]});
    assert_eq!(
        changed,
        vec![
            (&json!("t-1"), None),
            (&json!("t-2"), None),
            (&json!("t-3"), Some(&three)),
            (&json!("t-4"), None),
        ]
    );
    assert_eq!(
        of_type(&events, act::SESSION_ENDED)[0]["checkout"],
        "unreadable"
    );
}

/// A harness that names no call (an empty id, as some extra harnesses report) gets
/// `toolCallId: null`: its calls can't be paired, and none takes another's place.
#[test]
fn calls_without_an_id_are_recorded_unpaired() {
    let (_dir, root) = repo();
    let events = replay_turn(Some(root), true, |emit| {
        emit(started("", "Bash", json!({"command": "ls"})));
        emit(started("", "Edit", json!({"file_path": "a.txt"})));
        emit(completed(""));
        // The second call is still open when the turn is cut off: no `cut_off` end is
        // invented for a call with no id.
    });
    assert_contract(&events);
    let starts = of_type(&events, act::TOOL_STARTED);
    let ends = of_type(&events, act::TOOL_COMPLETED);
    assert_eq!((starts.len(), ends.len()), (2, 1));
    for e in starts.iter().chain(&ends) {
        assert_eq!(e["toolCallId"], Value::Null, "{e}");
    }
    // The end is recorded as one with no start: it names nothing it can't know, but says
    // where it ran, since no start does.
    assert_eq!(
        ends[0].get("toolName"),
        Some(&Value::Null),
        "kept: it marks no start"
    );
    assert_eq!(ends[0]["durationMs"], Value::Null);
    assert_eq!(
        (&ends[0]["stageId"], &ends[0]["phase"]),
        (&json!("implement"), &json!("implement"))
    );
}

/// A harness's own tool name is read against its own tool set, as the gate reads its approval
/// requests: a call that ran without asking records the action the gate decides when the same
/// call asks. Without the set, the same name is another action (or none).
#[test]
fn each_harness_tool_records_the_action_the_gate_decides_for_it() {
    let (_dir, root) = repo();
    let cases: [(ToolSet, &str, Value); 5] = [
        (ToolSet::Claude, "LS", json!({"path": "."})),
        (ToolSet::Codex, "permissions", json!({})),
        (ToolSet::OpenCode, "list", json!({"path": "."})),
        (ToolSet::Pi, "bash", json!({"command": "ls"})),
        (
            ToolSet::Acp,
            "edit: Edit a.txt",
            json!({"path": "a.txt", "locations": [{"path": "a.txt"}]}),
        ),
    ];
    for (i, (set, name, input)) in cases.iter().enumerate() {
        let events = replay_turn(Some(root.clone()), false, |emit| {
            // Asked: the gate decides it, and its answer is the event's action id.
            emit(TurnEvent::ApprovalRequested(ApprovalRequest {
                request_id: "asked".into(),
                tool_name: (*name).into(),
                input: input.clone(),
                tool_use_id: Some("asked".into()),
                suggestions: None,
                tool_set: Some(*set),
            }));
            emit(started_in(Some(*set), "asked", name, input.clone()));
            emit(completed("asked"));
            // The same call, run without asking.
            emit(started_in(Some(*set), "ran", name, input.clone()));
            emit(completed("ran"));
            // The same name with no tool set.
            emit(started_in(None, "bare", name, input.clone()));
            emit(completed("bare"));
        });
        assert_contract(&events);
        let action = |id: &str| {
            of_type(&events, act::TOOL_STARTED)
                .into_iter()
                .find(|e| e["toolCallId"] == id)
                .map(|e| e["actionId"].clone())
                .unwrap_or_else(|| panic!("case #{i}: no start for {id}"))
        };
        let gate = action("asked");
        assert!(gate.is_string(), "case #{i}: {gate}");
        assert_eq!(action("ran"), gate, "case #{i}: {set:?}");
        assert_ne!(action("bare"), gate, "case #{i}: {set:?} without its set");
    }
}

/// Tool names every driver streams (each harness's own names) and Tamma's own MCP tools. A
/// tool's event never depends on its name being known: the list proves it for the names that
/// exist today, and the system-tool registry is enumerated, not copied.
fn every_tool_name() -> Vec<String> {
    let mut names: Vec<String> = [
        // Claude Code.
        "Bash",
        "Read",
        "Edit",
        "Write",
        "MultiEdit",
        "Grep",
        "Glob",
        "LS",
        "WebFetch",
        "WebSearch",
        "TodoWrite",
        "Task",
        "Agent",
        "NotebookEdit",
        "ExitPlanMode",
        "Skill",
        "KillShell",
        "BashOutput",
        "AskUserQuestion",
        // Codex (its items, as the driver names them).
        "shell",
        "apply_patch",
        "mcp:github/get_issue",
        "webSearch",
        "imageView",
        "collabAgentToolCall",
        // OpenCode, Pi.
        "bash",
        "read",
        "edit",
        "write",
        "glob",
        "grep",
        "list",
        "todowrite",
        "task",
        "webfetch",
        // Gemini CLI.
        "run_shell_command",
        "read_file",
        "write_file",
        "replace",
        "search_file_content",
        "list_directory",
        "google_web_search",
        "web_fetch",
        "save_memory",
        // ACP harnesses name a call by its title.
        "Read file src/main.rs",
        "Run cargo test",
        // An MCP server Tamma did not configure.
        "mcp__someserver__do_thing",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    names.extend(tamma_mcp_tool_names());
    names
}

/// Tamma's own MCP tools, read from the registry the `tamma mcp` server serves.
fn tamma_mcp_tool_names() -> Vec<String> {
    let src = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../tamma-mcp/src/lib.rs"),
    )
    .expect("the tamma-mcp tool registry is readable");
    let registry = src
        .split("pub static TOOLS: &[ToolDef] = &[")
        .nth(1)
        .expect("tamma-mcp declares its TOOLS registry")
        .split("\n];")
        .next()
        .unwrap_or_default();
    let names: Vec<String> = registry
        .lines()
        .filter_map(|l| l.trim().strip_prefix("name: \""))
        .filter_map(|l| l.split('"').next())
        .map(|n| format!("mcp__tamma__{n}"))
        .collect();
    assert!(names.len() > 10, "found {} Tamma tools", names.len());
    names
}

#[test]
fn every_tool_of_every_driver_and_every_tamma_tool_emits_its_events() {
    let names = every_tool_name();
    let events = replay_turn(None, false, |emit| {
        for (i, name) in names.iter().enumerate() {
            let id = format!("c{i}");
            let input = json!({
                "command": "echo hi", "file_path": "/tmp/x", "url": "https://h.example/p?q=1",
                "thread_id": "thread-other", "body": FILE_CONTENT, "env": {"K": ENV_VALUE},
            });
            emit(started(&id, name, input));
            emit(TurnEvent::ToolCallCompleted {
                call_id: id,
                output: SECRET_OUTPUT.into(),
                is_error: i % 2 == 0,
                exit_code: None,
            });
        }
    });
    assert_contract(&events);
    let starts = of_type(&events, act::TOOL_STARTED);
    let ends = of_type(&events, act::TOOL_COMPLETED);
    assert_eq!(starts.len(), names.len());
    assert_eq!(ends.len(), names.len());
    for (i, name) in names.iter().enumerate() {
        let id = format!("c{i}");
        let s = starts
            .iter()
            .find(|s| s["toolCallId"] == id.as_str())
            .unwrap();
        let e = ends
            .iter()
            .find(|e| e["toolCallId"] == id.as_str())
            .unwrap();
        // An identifier, or null for an ACP harness's free-text title.
        assert_eq!(
            s["toolName"].as_str(),
            (!name.contains(' ')).then_some(name.as_str()),
            "{name}"
        );
        assert!(
            s["actionId"].as_str().is_some_and(|a| !a.is_empty()),
            "{name}"
        );
        assert_eq!(
            e["status"],
            if i % 2 == 0 { "error" } else { "ok" },
            "{name}"
        );
        if let Some(tool) = name.strip_prefix("mcp__tamma__") {
            assert_eq!(s["kind"], "tamma", "{name}");
            assert_eq!(s["tool"], tool);
            assert_eq!(s["targetThreadId"], "thread-other");
        }
    }
    let web = starts.iter().find(|s| s["toolName"] == "WebFetch").unwrap();
    assert_eq!(
        web["kind"], "shell",
        "a request with a command is judged as a shell call"
    );
}

#[test]
fn web_mcp_and_session_facts_carry_targets_never_bodies() {
    let events = replay_turn(None, false, |emit| {
        let cred = ["us", "er:p", "w"].concat();
        emit(started(
            "w",
            "WebFetch",
            json!({"url": format!("https://{cred}@docs.example.com/a/b?sig=abc#x"), "prompt": FILE_CONTENT}),
        ));
        emit(completed("w"));
        emit(started("s", "WebSearch", json!({"query": FILE_CONTENT})));
        emit(completed("s"));
        emit(started(
            "m",
            "mcp__linear__create_issue",
            json!({"title": FILE_CONTENT}),
        ));
        emit(completed("m"));
        emit(started(
            "a",
            "Task",
            json!({"subagent_type": "reviewer", "prompt": FILE_CONTENT}),
        ));
        emit(completed("a"));
        emit(started(
            "todo",
            "TodoWrite",
            json!({"todos": [{"content": FILE_CONTENT}]}),
        ));
        emit(completed("todo"));
        emit(TurnEvent::SessionInventory(SessionInventory {
            mcp_servers: vec![
                ("tamma".into(), "connected".into()),
                ("linear".into(), "needs-auth".into()),
            ],
            plugins: vec!["superpowers".into()],
            skills: vec!["brainstorming".into()],
            slash_commands: vec!["review".into()],
            agents: vec![],
            tools: 12,
            ..SessionInventory::default()
        }));
        emit(TurnEvent::SessionInventory(SessionInventory::default()));
    });
    assert_contract(&events);
    let starts = of_type(&events, act::TOOL_STARTED);
    assert_eq!(starts[0]["kind"], "web_fetch");
    assert_eq!(starts[0]["scheme"], "https");
    assert_eq!(starts[0]["host"], "docs.example.com");
    assert_eq!(starts[0]["path"], "/<arg>");
    assert_eq!(starts[0]["hostClass"], "public");
    let all =
        serde_json::to_string(&events.iter().map(|e| &e.payload).collect::<Vec<_>>()).unwrap();
    for (i, part) in ["er:pw", "/a/b", "sig=abc", "#x"].iter().enumerate() {
        assert!(
            !all.contains(part),
            "URL part #{i} (credentials, path, query, fragment) was stored"
        );
    }
    assert_eq!(starts[1]["kind"], "web_search");
    assert_eq!(starts[2]["kind"], "mcp");
    assert_eq!(
        (starts[2]["server"].as_str(), starts[2]["tool"].as_str()),
        (Some("linear"), Some("create_issue"))
    );
    assert_eq!(starts[3]["kind"], "agent");
    assert_eq!(starts[3]["agentType"], "reviewer");
    assert_eq!(starts[4]["kind"], "todo");
    assert_eq!(starts[4]["items"], 1);
    let status = of_type(&events, act::MCP_STATUS);
    assert_eq!(status.len(), 1);
    assert_eq!(
        status[0]["servers"][1],
        json!({"name": "linear", "status": "needs-auth"})
    );
    let loaded = of_type(&events, act::PLUGINS_LOADED);
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0]["plugins"]["names"], json!(["superpowers"]));
    assert_eq!(loaded[0]["tools"], 12);
    // Outside a checkout there is nothing to read.
    assert!(of_type(&events, act::FILES_CHANGED).is_empty());
}

#[test]
fn path_lists_are_capped_with_a_count_for_the_rest() {
    let (_dir, root) = repo();
    let r = root.clone();
    let events = replay_turn(Some(root), false, |emit| {
        emit(started("gen", "Bash", json!({"command": "./generate"})));
        for i in 0..(act::MAX_PATHS + 7) {
            std::fs::write(r.join(format!("gen-{i:03}.txt")), "x").unwrap();
        }
        emit(completed("gen"));
        emit(started("rm", "Bash", json!({"command": "rm b.txt"})));
        std::fs::remove_file(r.join("b.txt")).unwrap();
        emit(completed("rm"));
    });
    assert_contract(&events);
    let done = of_type(&events, act::TOOL_COMPLETED);
    let generated = act::changed_files(act::TOOL_COMPLETED, done[0]).unwrap();
    assert_eq!(generated.files.len(), act::MAX_PATHS);
    assert_eq!(generated.total, Some(act::MAX_PATHS as u64 + 7));
    assert_eq!(done[0]["changed"]["more"], 7);
    let removed = act::changed_files(act::TOOL_COMPLETED, done[1]).unwrap();
    assert_eq!(removed.action_id, "fs.delete");
    assert_eq!(removed.files, [json!({"path": "b.txt", "kind": "deleted"})]);
}

/// The same change reads the same whether a tool call made it (its completion carries the
/// files) or the turn's end found it with no call to carry it (a standalone
/// `ACT.FILES.CHANGED`).
#[test]
fn a_change_reads_the_same_from_its_call_or_from_the_turns_end() {
    let change = |r: &Path| {
        std::fs::write(r.join("a.txt"), FILE_CONTENT).unwrap();
        std::fs::remove_file(r.join("b.txt")).unwrap();
    };
    let (_dir, root) = repo();
    let r = root.clone();
    let by_call = replay_turn(Some(root), false, |emit| {
        emit(started("t-edit", "Bash", json!({"command": "./edit.sh"})));
        change(&r);
        emit(completed("t-edit"));
    });
    let (_dir, root) = repo();
    let r = root.clone();
    let at_end = replay_turn(Some(root), false, |_| change(&r));
    assert_contract(&by_call);
    assert_contract(&at_end);
    assert!(of_type(&by_call, act::FILES_CHANGED).is_empty());
    let folded = of_type(&by_call, act::TOOL_COMPLETED)[0];
    let standalone = of_type(&at_end, act::FILES_CHANGED);
    assert_eq!(standalone.len(), 1);
    assert!(standalone[0].get("toolCallId").is_none());
    let read = act::changed_files(act::TOOL_COMPLETED, folded).unwrap();
    assert_eq!(
        read,
        act::changed_files(act::FILES_CHANGED, standalone[0]).unwrap()
    );
    assert_eq!((read.files.len(), read.total), (2, Some(2)));
}

/// Twenty tool calls of every common kind, file changes and a commit: one realistic turn
/// (`turn` keeps each turn's files apart). The session and its full inventory come first.
fn realistic_turn(r: &Path, turn: usize, emit: &dyn Fn(TurnEvent)) {
    emit(TurnEvent::SessionStarted {
        native_thread_id: format!("0b5c1e7a-61a9-4d3e-9a51-3f0e6f0b2c1{turn}"),
    });
    let names = |p: &str, n: usize| (0..n).map(|i| format!("{p}-{i}")).collect::<Vec<_>>();
    emit(TurnEvent::SessionInventory(SessionInventory {
        mcp_servers: vec![
            ("tamma".into(), "connected".into()),
            ("linear".into(), "connected".into()),
        ],
        plugins: names("plugin", 6),
        skills: names("skill-name", 30),
        slash_commands: names("command", 20),
        agents: names("agent", 5),
        tools: 40,
        ..SessionInventory::default()
    }));
    let call = |kind: &str, i: usize| format!("toolu_01{kind}{turn}{i:09}");
    for i in 0..5 {
        let id = call("Read", i);
        emit(started(
            &id,
            "Read",
            json!({"file_path": r.join("src/lib.rs")}),
        ));
        emit(completed(&id));
    }
    for i in 0..3 {
        let id = call("Grep", i);
        emit(started(
            &id,
            "Grep",
            json!({"pattern": FILE_CONTENT, "path": "src"}),
        ));
        emit(completed(&id));
    }
    for i in 0..6 {
        let id = call("Edit", i);
        let file = format!("t{turn}-f{i}.txt");
        emit(started(
            &id,
            "Edit",
            json!({"file_path": r.join(&file), "old_string": "a", "new_string": FILE_CONTENT}),
        ));
        std::fs::write(r.join(&file), FILE_CONTENT).unwrap();
        emit(completed(&id));
    }
    for (i, cmd) in [
        "cargo test -p tamma-core --lib act_events -- --nocapture",
        "rg -n \"fn shown_command\" crates/tamma-core/src",
        "git status --short && git diff --stat",
        "npm run build -- --mode production 2>&1 | tail -20",
        "ls -la src/components/ui",
    ]
    .iter()
    .enumerate()
    {
        let id = call("Bash", i);
        emit(started(&id, "Bash", json!({"command": cmd})));
        emit(completed(&id));
    }
    let id = call("Commit", 0);
    emit(started(
        &id,
        "Bash",
        json!({"command": "git add -A && git commit -m \"Add the feature\""}),
    ));
    git(r, &["add", "-A"]);
    git(r, &["commit", "-q", "-m", "feature"]);
    emit(completed(&id));
}

/// Store A's bytes for one event, as the bench measurements count them: the row's fixed columns
/// and indexes (event id twice, type, time, correlation id twice: about 300 bytes), the payload,
/// and each tag twice (key, a UUID-length value, the sequence; primary key and lookup index).
fn stored_bytes(e: &ProviderEvent) -> usize {
    300 + e.payload.to_string().len()
        + e.tags
            .iter()
            .map(|(k, _)| (k.len() + 36 + 8) * 2 + 10)
            .sum::<usize>()
}

/// Store A's budget for act events per tool call (its start and completion, the files it changed
/// riding on the completion). A recorded run that outgrows it fails here, so growth is a decision,
/// not an accident.
const TOOL_CALL_BUDGET: usize = 1_300;
/// Store A's bytes per turn today (before #532), on the three bench runs: the smallest,
/// tabby-currency's 2,878,594 B over 69 turns, counted as [`stored_bytes`] counts. A turn may
/// store no more than that, every event included. To be lowered when `turn_finished`'s output
/// moves to store B.
const TURN_BUDGET: usize = 41_700;
/// The streamed chunks #554 stops storing (its `LIVE_ONLY`, but for the deltas a replay doesn't
/// store), since `ACT.*` and `COST.TURN.RECORDED` record them. Left out of a turn's bytes here
/// until #554 is on main; then this list goes and the count is what the store holds.
const LIVE_ONLY_WITH_554: [&str; 4] = [
    "session_started",
    "tool_call_started",
    "tool_call_completed",
    "usage_updated",
];

#[test]
fn a_turn_stays_within_its_store_budget_and_repeats_no_configuration() {
    let (_dir, root) = repo();
    let r = root.clone();
    let events = replay_turns(Some(root), false, 2, |turn, emit| {
        realistic_turn(&r, turn, emit)
    });
    assert_contract(&events);
    let ended: Vec<usize> = events
        .iter()
        .enumerate()
        .filter(|(_, e)| e.event_type == act::SESSION_ENDED)
        .map(|(i, _)| i)
        .collect();
    assert_eq!(ended.len(), 2);
    let (first, second) = events.split_at(ended[0] + 1);
    let bytes = |evs: &[ProviderEvent], f: &dyn Fn(&ProviderEvent) -> bool| -> usize {
        evs.iter().filter(|e| f(e)).map(stored_bytes).sum()
    };
    let kept = |e: &ProviderEvent| {
        e.event_type != "PROVIDER_RUN.TURN.STREAMED"
            || !LIVE_ONLY_WITH_554.contains(&e.payload["event"]["type"].as_str().unwrap_or(""))
    };
    for (i, turn) in [first, second].iter().enumerate() {
        let tools = bytes(turn, &|e| {
            e.event_type == act::TOOL_STARTED || e.event_type == act::TOOL_COMPLETED
        });
        let stored = bytes(turn, &kept);
        eprintln!("turn {i}: tool events {tools} B for 20 calls, the turn {stored} B");
        assert!(
            tools <= 20 * TOOL_CALL_BUDGET,
            "turn {i}: {tools} B of tool events"
        );
        assert!(stored <= TURN_BUDGET, "turn {i}: {stored} B stored");
    }
    // The configuration is stored with the first turn; the second only refers to it.
    for t in [act::MCP_STATUS, act::PLUGINS_LOADED] {
        assert_eq!(of_type(first, t).len(), 1, "{t}");
        assert!(of_type(second, t).is_empty(), "{t} repeated");
    }
    let unchanged = &of_type(second, act::SESSION_ENDED)[0]["unchanged"];
    assert_eq!(
        unchanged["pluginsLoaded"],
        of_type(first, act::PLUGINS_LOADED)[0]["hash"]
    );
    assert_eq!(
        unchanged["mcpStatus"],
        of_type(first, act::MCP_STATUS)[0]["hash"]
    );
    assert!(of_type(first, act::SESSION_ENDED)[0]
        .get("unchanged")
        .is_none());
}

#[test]
fn a_changed_configuration_is_stored_again() {
    let events = replay_turns(None, false, 3, |turn, emit| {
        let plugins = if turn == 2 {
            vec!["new-plugin".to_owned()]
        } else {
            vec!["superpowers".to_owned()]
        };
        emit(TurnEvent::SessionInventory(SessionInventory {
            plugins,
            ..SessionInventory::default()
        }));
    });
    let loaded = of_type(&events, act::PLUGINS_LOADED);
    assert_eq!(
        loaded.len(),
        2,
        "first turn and the changed third: {loaded:?}"
    );
    assert_eq!(loaded[1]["plugins"]["names"], json!(["new-plugin"]));
    assert_ne!(loaded[0]["hash"], loaded[1]["hash"]);
}

/// The turn's session start names the CLI that ran: its name, version and place, with the home
/// folder as `~`, so a delay inside the CLI can be told apart afterwards.
#[test]
fn the_session_start_names_the_cli_with_its_version_and_home_free_place() {
    let home = tamma_core::homes::local_homes()
        .into_iter()
        .next()
        .expect("this computer has a home folder");
    let place = PathBuf::from(&home)
        .join(".local")
        .join("bin")
        .join("claude");
    let events = tamma_providers::turns::replay_turn_on_cli(
        tamma_providers::detect::TurnCli::Program {
            name: "claude".into(),
            version: "2.1.337".into(),
            path: Some(place),
        },
        |emit| {
            emit(TurnEvent::SessionStarted {
                native_thread_id: "native-1".into(),
            })
        },
    );
    assert_contract(&events);
    let started = of_type(&events, act::SESSION_STARTED);
    assert_eq!(started.len(), 1);
    let cli = &started[0]["cli"];
    assert_eq!(cli["kind"], "program");
    assert_eq!(cli["name"], "claude");
    assert_eq!(cli["version"], "2.1.337");
    let shown = cli["path"].as_str().unwrap();
    assert!(
        !shown.contains(&home),
        "the home folder is scrubbed: {shown}"
    );
    assert!(
        shown.starts_with('~') && shown.ends_with("claude"),
        "{shown}"
    );
}

/// A turn on the Agent SDK's own CLI says so, never naming another program; one on an account
/// that runs no CLI says it ran none.
#[test]
fn the_session_start_says_when_the_cli_is_the_sdk_s_own_or_none_ran() {
    for (cli, recorded) in [
        (
            tamma_providers::detect::TurnCli::Bundled,
            json!({"kind": "bundled", "name": "claude"}),
        ),
        (
            tamma_providers::detect::TurnCli::None,
            json!({"kind": "none"}),
        ),
    ] {
        let events = tamma_providers::turns::replay_turn_on_cli(cli, |emit| {
            emit(TurnEvent::SessionStarted {
                native_thread_id: "native-1".into(),
            })
        });
        assert_contract(&events);
        assert_eq!(of_type(&events, act::SESSION_STARTED)[0]["cli"], recorded);
    }
}
