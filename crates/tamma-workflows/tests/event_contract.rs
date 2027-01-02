//! Every workflow / document / task / orchestrator event the runtime emits appends cleanly to a
//! real `tamma-store` under the projection contract, folds into the read models, redelivers
//! idempotently, and matches the payload fields the desktop projection reads.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;

use common::{pending_task, respond, Harness};
use serde_json::{json, Value};
use tamma_workflows::documents::DocumentTypeKey as K;
use tamma_workflows::events::store_request;
use tamma_workflows::handoff::{HostProject, HostThread, ProjectHost, Workspace};
use tamma_workflows::ports::{
    ChatReply, ImplementPhase, ImplementReport, ImplementRequest, Implementer, PortError, Scripted,
    ToolCall,
};

/// A scripted OS for the recorded-process events: what each process id is now, and whether
/// the boot can be read.
#[derive(Debug, Default)]
struct Processes {
    seen: std::sync::Mutex<std::collections::HashMap<u32, tamma_workflows::processes::Seen>>,
    no_boot: std::sync::atomic::AtomicBool,
}

impl tamma_workflows::processes::ProcessControl for Processes {
    fn seen(&self, pid: u32) -> tamma_workflows::processes::Seen {
        self.seen
            .lock()
            .unwrap()
            .get(&pid)
            .copied()
            .unwrap_or(tamma_workflows::processes::Seen::Gone)
    }
    fn group_of(&self, pid: u32) -> Option<u32> {
        Some(pid)
    }
    fn signal(
        &self,
        target: tamma_workflows::processes::Target,
        _start: u64,
        _signal: tamma_workflows::processes::Signal,
    ) -> std::io::Result<()> {
        self.seen
            .lock()
            .unwrap()
            .insert(target.pid, tamma_workflows::processes::Seen::Gone);
        Ok(())
    }
    fn wait_gone(&self, pid: u32, start: u64, _within: std::time::Duration) -> bool {
        self.seen(pid).gone_for(start)
    }
    fn boot_id(&self) -> Option<String> {
        (!self.no_boot.load(std::sync::atomic::Ordering::SeqCst)).then(|| "boot-1".into())
    }
    /// Every scripted process leads a group of its own, with no other member.
    fn group_alive(&self, group: u32) -> Option<bool> {
        Some(matches!(
            self.seen(group),
            tamma_workflows::processes::Seen::Alive(_)
        ))
    }
    fn signal_group(
        &self,
        group: u32,
        _signal: tamma_workflows::processes::Signal,
    ) -> std::io::Result<()> {
        self.seen
            .lock()
            .unwrap()
            .insert(group, tamma_workflows::processes::Seen::Gone);
        Ok(())
    }
    fn wait_group_gone(&self, group: u32, _within: std::time::Duration) -> bool {
        self.group_alive(group) == Some(false)
    }
    fn group_started_since(&self, _group: u32, _start: u64) -> Option<bool> {
        Some(true)
    }
    fn session_of(&self, _pid: u32) -> Option<u32> {
        Some(1)
    }
    fn group_in_session(&self, _group: u32, session: u32) -> Option<bool> {
        Some(session == 1)
    }
}

/// A machine whose load cannot be read: a heavy step goes on, and says the value was unknown.
#[derive(Debug)]
struct NoLoad;

impl tamma_workflows::machine::LoadSource for NoLoad {
    fn read(
        &self,
        volumes: &[(tamma_workflows::machine::VolumeRole, std::path::PathBuf)],
        _processes: tamma_workflows::machine::ProcessAsk,
    ) -> tamma_workflows::machine::LoadReading {
        let roles: Vec<_> = volumes.iter().map(|(role, _)| *role).collect();
        tamma_workflows::machine::LoadReading::unreadable(
            tamma_workflows::machine::Unreadable::Failed,
            &roles,
        )
    }
}

/// Records what a run of project `proj` starts, as the engine's recorder does.
struct ForRun(tamma_workflows::Workflows);

impl tamma_core::long_lived::RecordSink for ForRun {
    fn record(
        &self,
        spawned: &tamma_core::long_lived::Spawned,
    ) -> Option<Box<dyn std::any::Any + Send>> {
        self.0
            .record_process(
                tamma_workflows::processes::ProcessOwner {
                    project_id: "proj",
                    workflow_id: "run-gone",
                    thread_id: None,
                },
                spawned,
            )
            .unwrap()
            .map(|held| Box::new(held) as Box<dyn std::any::Any + Send>)
    }
}

/// The host's repository list: keeps every repository found.
#[derive(Debug)]
struct KeepsAll;

impl tamma_workflows::shared_flows::RepoRegistry for KeepsAll {
    fn record_found(
        &self,
        _project_id: &str,
        found: &[tamma_git::repos::FoundRepo],
        _on_gone: tamma_workflows::shared_flows::OnGone,
        _stamp: &tamma_workflows::shared_flows::FlowStamp,
    ) -> tamma_workflows::Result<tamma_workflows::shared_flows::RecordSummary> {
        let n = u32::try_from(found.len()).unwrap();
        Ok(tamma_workflows::shared_flows::RecordSummary {
            active: n,
            added: n,
            repo_ids: found.iter().map(|f| f.repo_id.clone()).collect(),
            ..Default::default()
        })
    }
}

#[derive(Debug)]
struct Escaping;

impl Implementer for Escaping {
    fn implement(&self, _req: &ImplementRequest) -> Result<ImplementReport, PortError> {
        Ok(ImplementReport {
            derived: false,
            provider: None,
            provider_instance_id: None,
            models: Default::default(),
            changed_files: vec!["/etc/passwd".into()],
            summary: String::new(),
            needs_person: None,
        })
    }
}

/// Two projects, `proj` and `other`, for the cross-project hand-off.
#[derive(Debug)]
struct Host(std::path::PathBuf, std::sync::Mutex<Vec<HostProject>>);

impl ProjectHost for Host {
    fn projects(&self) -> tamma_workflows::Result<Vec<HostProject>> {
        Ok(self.1.lock().unwrap().clone())
    }
    fn register(&self, folder: &std::path::Path) -> tamma_workflows::Result<HostProject> {
        let p = HostProject {
            id: format!("new-{}", self.1.lock().unwrap().len()),
            title: "New".into(),
            workspace_root: folder.to_path_buf(),
        };
        self.1.lock().unwrap().push(p.clone());
        Ok(p)
    }
    fn default_folder(&self, title: &str) -> tamma_workflows::Result<std::path::PathBuf> {
        Ok(self.0.join(title))
    }
    fn create_thread(
        &self,
        project_id: &str,
        title: &str,
        _task: &str,
        _workspace: &Workspace,
    ) -> tamma_workflows::Result<HostThread> {
        Ok(HostThread {
            thread_id: "handed-1".into(),
            project_id: project_id.into(),
            title: title.into(),
            work_state: "idle".into(),
        })
    }
    fn thread(&self, thread_id: &str) -> tamma_workflows::Result<Option<HostThread>> {
        let project_id = if thread_id == "handed-1" {
            "other"
        } else {
            "proj"
        };
        Ok(Some(HostThread {
            thread_id: thread_id.into(),
            project_id: project_id.into(),
            title: "t".into(),
            work_state: "idle".into(),
        }))
    }
    fn project_thread(&self, project_id: &str) -> tamma_workflows::Result<Option<String>> {
        Ok(Some(format!("chat-{project_id}")))
    }
}

fn has_null(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Array(a) => a.iter().any(has_null),
        Value::Object(o) => o.values().any(has_null),
        _ => false,
    }
}

/// Drives every producer at least once.
fn exercise(h: &Harness, repo: &std::path::Path) {
    // Start from a schema-1 file (daemon-wide agent, no history) so the per-project migration
    // event is produced too.
    let dir = h.base.join("state").join("workflows");
    std::fs::create_dir_all(&dir).unwrap();
    rusqlite::Connection::open(dir.join("workflows.sqlite"))
        .unwrap()
        .execute_batch(&format!(
            "{}\nDELETE FROM orc_messages; DELETE FROM schedules;",
            include_str!("fixtures/workflows-schema1.sql")
        ))
        .unwrap();
    let wf = h.open();
    wf.recover().unwrap();
    let repo_s = repo.to_string_lossy().to_string();

    // D4-1 register + D4-5 dial / overrides.
    wf.document_register(json!({"document_type": "findings", "body": tamma_workflows::documents::examples::valid_example(K::Findings), "issue_id": "ISSUE-1"})).unwrap();
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();

    // D4-3 full ADL with a red/green/fix loop, a crash after the push and a human merge.
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn f() {}\n")]);
    h.runner.outcomes(&[false, false, true]);
    h.faults.arm("effect.after_dispatch", 1);
    let _ = wf.workflow_start(json!({"definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-2", "project_id": "proj", "repo_path": repo_s, "test_command": ["make", "test"]}), "local:test");
    drop(wf);
    let wf = h.open();
    let report = wf.recover().unwrap();
    let id = report["resumed"][0]["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let task = pending_task(&wf, &id);
    // Escalate first (resolves original task and opens a "Needs you" escalation task),
    // then accept the escalated decision card to resume.
    let esc = respond(&wf, &task, "escalate", json!({"reason": "second opinion"}));
    assert_eq!(esc["task"]["state"], "resolved");
    assert_eq!(esc["workflow"]["status"], "escalated");
    respond(&wf, &esc["escalation_task"], "accept", json!({}));
    wf.set_workflow_local_only(&id).unwrap();

    // D4-2 repair, revise, reject at acceptance, clarification, ambiguity escalation.
    // Dial 40: findings (35) and triage_decision (40) self-accept; plan (45) pauses for human review.
    wf.governance_dial_set(json!({"value": 40}), "local:test")
        .unwrap();
    h.agent.push_body(K::Findings, json!({}));
    h.agent.push(
        K::Review,
        Scripted::Review {
            verdict: "request_changes".into(),
            issues: vec![],
        },
    );
    let s = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj"}),
            "local:test",
        )
        .unwrap();
    let t = pending_task(&wf, s["workflow_id"].as_str().unwrap());
    // An engine 8 `match` turn whose locked output changed (WORKFLOW.LOCKED_OUTPUT.CHANGED) or
    // is not kept (WORKFLOW.LOCKED_OUTPUT.MISSING) is refused while its inputs are built.
    {
        use tamma_workflows::cloud_inputs::{CloudStep, PinnedOutput, StepRow};
        let row = wf.workflow_row(s["workflow_id"].as_str().unwrap()).unwrap();
        let locked = StepRow {
            stage_id: "draft".into(),
            step_seq: 1,
            role: "planner".into(),
        };
        wf.keep_cloud_output(&row, "cell-run-pin", "planner", "draft", 1, "the plan")
            .unwrap();
        let turn = |pinned: &StepRow, sha256: &str| {
            wf.cloud_turn_inputs(
                &row,
                &CloudStep {
                    role: "planner",
                    stage_id: "apply",
                    step_seq: 2,
                    run_id: "cell-run-pin",
                    live_turn_id: None,
                    diff: None,
                    checks: None,
                    reads_stages: &[],
                    mutating: false,
                    pinned: Some(PinnedOutput {
                        row: pinned,
                        sha256,
                    }),
                },
            )
            .unwrap_err()
            .stable_code()
            .map(str::to_owned)
        };
        let other = tamma_workflows::requirements::stages::sha256_hex(b"another plan");
        assert_eq!(
            turn(&locked, &other).as_deref(),
            Some(tamma_workflows::inputs::LOCKED_OUTPUT_CHANGED)
        );
        let gone = StepRow {
            step_seq: 9,
            ..locked.clone()
        };
        assert_eq!(
            turn(&gone, &other).as_deref(),
            Some(tamma_workflows::inputs::LOCKED_OUTPUT_MISSING)
        );
    }
    respond(&wf, &t, "reject", json!({"reason": "not now"}));
    h.agent.push_body(K::AmbiguityAssessment, json!({"score": 0.3, "threshold": 0.5, "ambiguities": [{"id": "a1", "kind": "scope", "description": "Which?", "impact": "low"}], "recommendation": "clarify"}));
    let s = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj"}),
            "local:test",
        )
        .unwrap();
    let t = pending_task(&wf, s["workflow_id"].as_str().unwrap());
    respond(
        &wf,
        &t,
        "accept",
        json!({"answers": [{"questionId": "a1", "answer": "All of them."}]}),
    );
    h.agent.push(
        K::Review,
        Scripted::Review {
            verdict: "reject".into(),
            issues: vec![],
        },
    );
    let s = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj"}),
            "local:test",
        )
        .unwrap();
    // A reviewer reject revises the plan instead of terminating; person rejection rejects it.
    let t = pending_task(&wf, s["workflow_id"].as_str().unwrap());
    let r = respond(&wf, &t, "reject", json!({"reason": "person rejected"}));
    assert_eq!(r["workflow"]["status"], "rejected");
    for _ in 0..3 {
        h.agent.push_body(K::TriageDecision, json!({}));
    }
    let _s = wf
        .workflow_start(
            json!({"definition_id": "adl.triage", "project_id": "proj"}),
            "local:test",
        )
        .unwrap();
    h.agent.push_body(
        K::AmbiguityAssessment,
        json!({"score": 0.9, "threshold": 0.5, "ambiguities": [], "recommendation": "escalate"}),
    );
    let s = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj"}),
            "local:test",
        )
        .unwrap();
    let t = pending_task(&wf, s["workflow_id"].as_str().unwrap());
    respond(&wf, &t, "reject", json!({}));
    let s = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj"}),
            "local:test",
        )
        .unwrap();
    wf.workflow_cancel(json!({"workflow_id": s["workflow_id"]}), "local:test")
        .unwrap();

    // A check failing before merge starts the run's one automatic fix round, then holds for
    // the person; accepting as is emits WORKFLOW.COMPLETION.OVERRIDDEN and lets it finish.
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.runner.outcomes(&[false, true, false, true, false]);
    // Its diff review names the worktree with a miscopied id: the run corrects it and emits
    // WORKFLOW.LIFECYCLE.SUBJECT_ID_CORRECTED (see tests/review_subject_id.rs).
    h.agent.miscopy_next_subject_id("diff", "wt-miscopied");
    let fixed = wf.workflow_start(json!({"definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-FIX", "project_id": "proj", "repo_path": repo_s, "test_command": ["make", "test"]}), "local:test").unwrap();
    assert!(
        h.events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.event_type == "WORKFLOW.RUN.FIXING"),
        "{fixed}"
    );
    let not_done_card = pending_task(&wf, fixed["workflow_id"].as_str().unwrap());
    assert_eq!(not_done_card["subject"]["kind"], "not_done");
    respond(
        &wf,
        &not_done_card,
        "accept",
        json!({"feedback": "Accepted in contract exercise."}),
    );
    assert!(
        h.events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.event_type == tamma_workflows::completion::OVERRIDE_EVENT),
        "WORKFLOW.COMPLETION.OVERRIDDEN must be emitted"
    );

    // Failure + resume.
    drop(wf);
    let mut cfg = h.config();
    cfg.ports.implementer = Arc::new(Escaping);
    let events = h.events.clone();
    let wf = tamma_workflows::Workflows::open(
        cfg,
        Arc::new(move |e: &tamma_workflows::WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf.confirm_caller_test_commands_for_tests();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let s = wf.workflow_start(json!({"definition_id": "adl.issue-to-pr", "project_id": "proj", "repo_path": repo_s, "test_command": ["make"]}), "local:test").unwrap();
    assert_eq!(s["status"], "failed");
    wf.workflow_resume(json!({"workflow_id": s["workflow_id"]}), "local:test")
        .unwrap();

    // D4-4 orc.
    h.chat.push(ChatReply {
        models: Default::default(),
        text: "ok".into(),
        tool_calls: vec![
            ToolCall {
                tool: "workflow.list".into(),
                args: json!({}),
            },
            ToolCall {
                tool: "workflow.status".into(),
                args: json!({}),
            },
            ToolCall {
                tool: "secret.request".into(),
                args: json!({"secret_name": "DEPLOY_TOKEN", "purpose": "contract test"}),
            },
            ToolCall {
                tool: "nope".into(),
                args: json!({}),
            },
        ],
        provider_instance_id: None,
        output_tokens: 3,
    });
    // Not status-shaped, so the queued reply (and its tool calls) answers this turn.
    wf.orc_chat(
        json!({"text": "Tell me about the tools.", "project_id": "proj"}),
        "local:test",
    )
    .unwrap();
    // A status question goes to the status-answer flow (no model reply consumed): its events
    // reach the real store below too.
    wf.orc_chat(
        json!({"text": "What's waiting on me?", "project_id": "proj"}),
        "local:test",
    )
    .unwrap();
    // A start that fails, with nothing waiting: the work has not started.
    h.chat.push(ChatReply {
        models: Default::default(),
        text: "Starting it.".into(),
        tool_calls: vec![ToolCall {
            tool: "workflow.start".into(),
            args: json!({"definition_id": "adl.triage", "project_id": "elsewhere"}),
        }],
        provider_instance_id: None,
        output_tokens: 3,
    });
    wf.orc_chat(
        json!({"text": "build it", "project_id": "proj"}),
        "local:test",
    )
    .unwrap();
    // A start proposal the person dismisses.
    h.chat.push(ChatReply {
        models: Default::default(),
        text: "It waits for your approval.".into(),
        tool_calls: vec![ToolCall {
            tool: "workflow.start".into(),
            args: json!({"definition_id": "adl.issue-to-pr", "test_command": ["npm", "test"]}),
        }],
        provider_instance_id: None,
        output_tokens: 3,
    });
    let proposed = wf
        .orc_project_chat(
            json!({"text": "fix it", "project_id": "proj"}),
            "local:test",
            Some(("proj".into(), repo.to_string_lossy().into_owned())),
        )
        .unwrap();
    let proposal = &proposed["tool_results"][0];
    assert_eq!(proposal["status"], "approval_required", "{proposed}");
    wf.orc_dismiss_start(json!({"project_id": "proj", "proposal_id": proposal["proposal_id"]}))
        .unwrap();
    wf.orc_steer_mirror(json!({"sub_thread_id": "st-1", "project_id": "proj", "text": "go"}))
        .unwrap();
    // No flow to run is said in the chat, and once one can run that notice is over.
    assert!(wf
        .say_flows(tamma_workflows::flow_store::Notice::Missing)
        .unwrap());
    wf.flows_usable().unwrap();

    // D4-6 schedules.
    wf.schedule_create(json!({"schedule_id": "c1", "definition_id": "adl.triage", "trigger": {"kind": "cron", "expr": "*/5 * * * *"}}), "local:test").unwrap();
    h.clock.advance(30 * 60_000);
    let t = wf.schedule_tick().unwrap();
    for f in t["fired"].as_array().unwrap() {
        if let Some(w) = f["workflow_id"].as_str() {
            wf.drive(w).unwrap();
        }
    }
    wf.schedule_pause(json!({"schedule_id": "c1"}), "local:test")
        .unwrap();
    wf.schedule_resume(json!({"schedule_id": "c1"}), "local:test")
        .unwrap();
    wf.schedule_create(json!({"schedule_id": "q1", "definition_id": "adl.plan", "overlap": "queue_one", "trigger": {"kind": "file", "path_glob": "docs/**"}}), "local:test").unwrap();
    wf.governance_dial_set(json!({"value": 40}), "local:test")
        .unwrap();
    wf.schedule_trigger(json!({"schedule_id": "q1", "source_key": "a", "wait": true}))
        .unwrap();
    wf.schedule_trigger(json!({"schedule_id": "q1", "source_key": "b"}))
        .unwrap();
    wf.schedule_trigger(json!({"schedule_id": "q1", "source_key": "c"}))
        .unwrap();
    wf.schedule_create(json!({"schedule_id": "w1", "definition_id": "adl.triage", "trigger": {"kind": "webhook"}, "input": {"issue_id": "bad id!"}}), "local:test").unwrap();
    let _ = wf.schedule_trigger(json!({"schedule_id": "w1", "source_key": "d1"}));
    wf.schedule_trigger(json!({"schedule_id": "w1", "source_key": "d0", "occurred_at_ms": 0}))
        .unwrap();
    wf.schedule_create(json!({"schedule_id": "k1", "definition_id": "adl.triage", "trigger": {"kind": "git", "ref": "main"}}), "local:test").unwrap();
    h.faults.arm("schedule.after_claim", 1);
    let _ = wf.schedule_trigger(json!({"schedule_id": "k1", "source_key": "main@1"}));

    // Built-in tools: issues, watchers and wake-ups (a person confirms below the maximum).
    let issues = tamma_workflows::issues::RecordingIssues::new();
    issues.add(tamma_workflows::issues::Issue {
        tracker: tamma_workflows::issues::Tracker::Github,
        reference: "acme/app#1".into(),
        title: "t".into(),
        body: "b".into(),
        state: "open".into(),
        labels: Vec::new(),
        comments: Vec::new(),
        linked_prs: Vec::new(),
        url: "https://github.com/acme/app/issues/1".into(),
        updated_at: "t".into(),
        parent: None,
        children: vec![],
        triaging: false,
        blocked: false,
        source_alert: None,
    });
    wf.set_issue_tracker(issues);
    let person = tamma_workflows::tools::ToolCaller::Person {
        project_id: "proj".into(),
        principal: "local-uid:1".into(),
        confirmed: true,
    };
    wf.builtin_tool_call(&person, "issue.read", json!({"issue": "acme/app#1"}))
        .unwrap();
    let wake = wf
        .builtin_tool_call(&person, "wake.schedule", json!({"in_minutes": 1}))
        .unwrap();
    let cancel = wf
        .builtin_tool_call(&person, "wake.schedule", json!({"in_minutes": 9}))
        .unwrap();
    wf.builtin_tool_call(
        &person,
        "watch.cancel",
        json!({"watch_id": cancel["result"]["watch"]["watch_id"]}),
    )
    .unwrap();
    assert!(wake["result"]["watch"]["watch_id"].is_string());
    h.clock.advance(2 * 60_000);
    wf.watch_tick().unwrap();

    // Issue intake: the verdict, the started run, its progress and the completion check.
    let folder = repo.to_path_buf();
    wf.set_project_folder(std::sync::Arc::new(move |_| Ok(Some(folder.clone()))));
    let intake_issues = tamma_workflows::issues::RecordingIssues::new();
    intake_issues.add(tamma_workflows::issues::Issue {
        tracker: tamma_workflows::issues::Tracker::Github,
        reference: "acme/app#2".into(),
        title: "Saving an empty file crashes".into(),
        body: "Open an empty file and save it. Expected: it saves without an error.".into(),
        state: "open".into(),
        labels: Vec::new(),
        comments: Vec::new(),
        linked_prs: Vec::new(),
        url: "https://github.com/acme/app/issues/2".into(),
        updated_at: "t".into(),
        parent: None,
        children: vec![],
        triaging: false,
        blocked: false,
        source_alert: None,
    });
    wf.set_issue_tracker(intake_issues);
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let intake = wf
        .builtin_tool_call(&person, "issue.work", json!({"issue": "acme/app#2"}))
        .unwrap();
    let run = intake["result"]["workflow_id"].as_str().unwrap().to_owned();
    rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite"))
        .unwrap()
        .execute(
            "UPDATE workflows SET status = 'completed',
                outputs = json_set(outputs, '$.completion_check', json('{\"verdict\":\"all_done\"}'))
             WHERE workflow_id = ?1",
            [&run],
        )
        .unwrap();
    wf.intake_tick().unwrap();

    // Cross-project hand-off: ids and outcomes only, never the brief, note or a path.
    let elsewhere = h.base.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    wf.set_project_host(Arc::new(Host(
        h.base.join("made"),
        std::sync::Mutex::new(vec![
            HostProject {
                id: "proj".into(),
                title: "App".into(),
                workspace_root: repo.to_path_buf(),
            },
            HostProject {
                id: "other".into(),
                title: "Api".into(),
                workspace_root: elsewhere,
            },
        ]),
    )));
    let handoff = |project: &str, tool: &str, args: Value| {
        h.chat.push(ChatReply {
            models: Default::default(),
            text: "ok".into(),
            tool_calls: vec![ToolCall {
                tool: tool.into(),
                args,
            }],
            provider_instance_id: None,
            output_tokens: 1,
        });
        let out = wf
            .orc_chat(json!({"text": "go", "project_id": project}), "local:test")
            .unwrap();
        assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
    };
    handoff(
        "proj",
        "thread_launch",
        json!({"projectId": "other", "title": "Endpoint", "message": "CANARY_HYG_7Q brief",
               "fromIssue": "acme/app#2"}),
    );
    handoff(
        "other",
        "thread_send",
        json!({"threadId": "handed-1", "message": "CANARY_HYG_7Q note",
               "result": {"outcome": "done", "pr": "acme/api#4"}}),
    );
    handoff("proj", "project_create", json!({"title": "Fresh"}));
    // Only network addresses are cloned; point this one at the local repository.
    let gitconfig = h.base.join("gitconfig");
    std::fs::write(
        &gitconfig,
        format!(
            "[url \"{}\"]\n\tinsteadOf = https://github.com/acme/mirror.git\n",
            // A backslash starts an escape in a git config file; git takes `/` on Windows.
            repo_s.replace('\\', "/")
        ),
    )
    .unwrap();
    let previous = std::env::var_os("GIT_CONFIG_GLOBAL");
    std::env::set_var("GIT_CONFIG_GLOBAL", &gitconfig);
    handoff(
        "proj",
        "project_clone",
        json!({"remoteUrl": "https://github.com/acme/mirror.git",
               "destinationPath": h.base.join("made/copy")}),
    );
    match previous {
        Some(v) => std::env::set_var("GIT_CONFIG_GLOBAL", v),
        None => std::env::remove_var("GIT_CONFIG_GLOBAL"),
    }

    // Repository check: a planted secret and folder never reach an event, only counts.
    std::fs::write(repo.join("CANARY_HYG_7Q.env"), "x").unwrap();
    std::fs::create_dir_all(repo.join("canary_dir_7Q/node_modules/m")).unwrap();
    std::fs::write(repo.join("canary_dir_7Q/node_modules/m/i.js"), "x").unwrap();
    let checked = wf
        .repo_hygiene_run(
            json!({"project_id": "proj", "trigger": "project-added", "repo_path": repo_s, "wait": true}),
            "local:test",
        )
        .unwrap();
    assert_eq!(checked["outcome"], "fixed", "{checked}");

    // The secret scan's host store (H6): ids and closed codes only, never the host.
    let granted = wf
        .governance_hosts_grant(
            json!({"project_id": "proj", "kind": "secret", "host": "api.canary-host-7q.example",
                   "port": 8443}),
            "local:test",
        )
        .unwrap();
    wf.governance_hosts_revoke(
        json!({"project_id": "proj", "entry_id": granted["entry_id"]}),
        "local:test",
    )
    .unwrap();
    {
        use tamma_decide::netscan::{CallerAsk, CallerAskReason, HostKey, NetHostSource};
        let source = tamma_workflows::net_hosts::DbNetHosts::new(
            h.config().dir.join("workflows.sqlite"),
            "proj",
        );
        let key = HostKey {
            host: "login.canary-host-7q.example".into(),
            port: None,
        };
        let entry = source
            .record_caller_ask(&key, CallerAsk::new(CallerAskReason::AuthChallenge))
            .unwrap();
        wf.governance_hosts_clear(
            json!({"project_id": "proj", "entry_id": entry}),
            "local:test",
        )
        .unwrap();
    }

    // An agent's commit: the staged file's name and the message never reach an event. Its
    // hook only echoes, so it runs at any dial (`REPO.COMMIT_PUSH.HOOKS_CHECKED`: counts only).
    let hook = repo.join(".git/hooks/pre-commit");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, "#!/bin/sh\necho CANARY_HYG_7Q hook\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(repo.join("CANARY_HYG_7Q.txt"), "x").unwrap();
    common::git(repo, &["add", "CANARY_HYG_7Q.txt"]);
    let committed = wf
        .git_commit_push_start(
            json!({"project_id": "proj", "repo_path": repo_s, "trigger": "agent-commit",
                   "message": "CANARY_HYG_7Q message", "wait": true}),
            "local:test",
        )
        .unwrap();
    assert_eq!(committed["outcome"], "committed", "{committed}");

    // Background thread (side quest): start and finish emit ORC.SIDE_QUEST.STARTED / FINISHED.
    let started_quests: Arc<std::sync::Mutex<Vec<(String, String)>>> = Default::default();
    let capture = started_quests.clone();
    wf.set_side_quest_runner(Arc::new(move |project, id| {
        capture.lock().unwrap().push((project, id));
    }));
    h.chat.push(ChatReply {
        models: Default::default(),
        text: "Running in background.".into(),
        tool_calls: vec![ToolCall {
            tool: "background_agent".into(),
            args: json!({"title": "Status summary", "task": "Check project status."}),
        }],
        provider_instance_id: Some("scripted".into()),
        output_tokens: 4,
    });
    h.chat.push(ChatReply {
        models: Default::default(),
        text: "All clear.".into(),
        tool_calls: Vec::new(),
        provider_instance_id: Some("scripted".into()),
        output_tokens: 3,
    });
    let sq_chat = wf
        .orc_chat(
            json!({"text": "check status", "project_id": "proj"}),
            "local:test",
        )
        .unwrap();
    assert_eq!(
        sq_chat["tool_results"][0]["status"], "completed",
        "{sq_chat}"
    );
    let (sq_project, sq_id) = started_quests.lock().unwrap().pop().unwrap();
    let sq_done = wf.run_side_quest(&sq_project, &sq_id).unwrap();
    assert_eq!(sq_done["status"], "completed", "{sq_done}");

    // The literal in the code is proven by mutations. The test also uses its
    // expected label as input, so the person accepts that label before a fix.
    drop(wf);
    let wf = h.open();
    wf.confirm_caller_test_commands_for_tests();
    h.implementer.on(
        ImplementPhase::Green,
        &[
            ("src/status.rs", "pub fn status() -> &'static str { \"ready: yes\" }\n"),
            ("test/status.test.js", "test('ac1_status', () => {\n  const out = status('label: 1');\n  assert.equal(out.label, 'label: 1');\n});\n"),
        ],
    );
    h.implementer.on(
        ImplementPhase::Fix,
        &[("src/details.rs", "pub fn details() {}\n")],
    );
    // Fail all three mutations of the code literal on each head.
    h.runner.outcomes(&[false, true, true, false, false, false]);
    wf.governance_dial_set(json!({"value": 0}), "local:test")
        .unwrap();
    let exact = wf.workflow_start(json!({"definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-EXACT", "project_id": "proj", "repo_path": repo_s, "brief": "Report readiness.", "test_command": ["make", "test"]}), "local:test").unwrap();
    let exact_id = exact["workflow_id"].as_str().unwrap().to_owned();
    let db = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    db.execute_batch(
        "INSERT INTO requirements_runs
            (run_id, workflow_id, engine, project_id, thread_id, wire_thread_id, origin,
             status, phase, stage, waiting_for, max_rounds, started_at_ms, updated_at_ms)
         VALUES ('req-exact','adl.requirements','local','proj','thread','wire','chat','completed','done','approve','none',1,0,0);
         INSERT INTO requirements_data (run_id,request,document)
         VALUES ('req-exact','Report readiness','## Acceptance criteria\n- AC-1: Shows readiness as ''ready: yes'' and shows ''label: 1''.');",
    )
    .unwrap();
    db.execute(
        "UPDATE workflows SET params=json_set(params,'$.requirements',json(?1),'$.captures_chat_inputs',json('true')) WHERE workflow_id=?2",
        rusqlite::params![
            json!({"state":"accepted","engine":"local","run_id":"req-exact"}).to_string(),
            exact_id
        ],
    )
    .unwrap();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    // The brief and approved requirements. Only the original head lacks details.
    // On the fixed head (idx == 1), push two collapsed 1-group all-true slips before the valid
    // 2-group reply: the opportunistic review read (fail_closed = false) returns None on the first
    // slip, then the synchronous pre-merge gate (fail_closed = true) sees the second slip, retries
    // once (emitting WORKFLOW.COMPLETION.FORMAT_RETRIED), and succeeds on the 2-group reply.
    for (idx, done) in [false, true, true].into_iter().enumerate() {
        if idx == 1 {
            for _ in 0..2 {
                h.chat.push(ChatReply {
                    text: json!({"sources": [
                        [{"text": "CANARY_RAW_COMPLETION_SLIP", "done": true}]
                    ]})
                    .to_string(),
                    models: Default::default(),
                    tool_calls: Vec::new(),
                    provider_instance_id: None,
                    output_tokens: 8,
                });
            }
        }
        h.chat.push(ChatReply {
            text: json!({"sources": [
                [{"text": "Report details", "done": done}],
                [{"text": "Show readiness", "done": true}]
            ]})
            .to_string(),
            models: Default::default(),
            tool_calls: Vec::new(),
            provider_instance_id: None,
            output_tokens: 8,
        });
    }
    respond(&wf, &pending_task(&wf, &exact_id), "accept", json!({}));
    let question = pending_task(&wf, &exact_id);
    assert_eq!(
        question["subject"]["failed_checks"],
        json!(["exact_strings"]),
        "{question}"
    );
    h.runner.outcomes(&[true, true, true, false, false, false]);
    let result = respond(&wf, &question, "accept", json!({}));
    assert_eq!(
        h.events_of(tamma_workflows::completion::OVERRIDE_CARRIED_EVENT)
            .len(),
        1,
        "{result}"
    );
    // The spec flow commits the epic and story files: WORKFLOW.SPEC_DOCS.WRITTEN.
    let spec = wf.workflow_start(json!({"definition_id": "adl.spec", "issue_id": "ISSUE-SPEC", "project_id": "proj", "repo_path": repo_s, "title": "Invoice export"}), "local:test").unwrap();
    assert_eq!(
        h.events_of(tamma_workflows::spec_docs::WRITTEN_EVENT).len(),
        1,
        "{spec}"
    );
    assert!(
        !h.events_of(tamma_workflows::repo_files::PATH_WRITTEN_EVENT)
            .is_empty(),
        "{spec}"
    );
    // A person's own epic file at the same path: the next spec run stops before writing
    // anything, so it records no rollback.
    std::fs::create_dir_all(repo.join("docs/epics")).unwrap();
    std::fs::write(repo.join("docs/epics/invoice-export.md"), "HUMAN EPIC\n").unwrap();
    common::git(repo, &["add", "-A"]);
    common::git(repo, &["commit", "-q", "-m", "a person's epic"]);
    let again = wf.workflow_start(json!({"definition_id": "adl.spec", "issue_id": "ISSUE-SPEC-2", "project_id": "proj", "repo_path": repo_s, "title": "Invoice export"}), "local:test").unwrap();
    assert!(
        h.events_of(tamma_workflows::repo_files::ROLLED_BACK_EVENT)
            .is_empty(),
        "{again}"
    );
    drop(wf);
    // The wake was recorded with no host to run it; mark it as cut off mid-turn.
    rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite"))
        .unwrap()
        .execute(
            "UPDATE orc_messages SET state = 'waking' WHERE channel = 'trigger'",
            [],
        )
        .unwrap();
    let wf = h.open();
    wf.recover().unwrap();

    // A shared local flow starts (WORKFLOW.SHARED_FLOW.START), and one whose definition did
    // not load is off and says so once (SHARED_FLOW.DEFINITION.DISABLED).
    // The project's folder holds one repository, and the host keeps whatever is found, so
    // the run reaches every step (PROJECT.REPOS.FOUND, then PROJECT.REPOS.DISCOVERED).
    let root = h.base.join("contract-project");
    std::fs::create_dir_all(root.join("web")).unwrap();
    common::git(&root.join("web"), &["init", "-q", "-b", "main"]);
    wf.set_registered_project_folder(Arc::new(move |_| Ok(Some(root.clone()))));
    wf.set_repo_registry(Arc::new(KeepsAll));
    // A made-up flow, provided by the test (the app ships no definition).
    wf.set_shared_flows(common::sample_flows(&[]));
    wf.shared_flow_run(
        json!({"flow_id": "sample.repos.scan", "project_id": "proj", "trigger": "project-added", "wait": true}),
        "local:test",
    )
    .unwrap();
    let broken = tamma_workflows::shared_flows::load(&[("broken.flow", "{")]);
    let off = wf
        .shared_flow_run_in(
            &broken,
            json!({"flow_id": "broken.flow", "project_id": "proj", "trigger": "project-added"}),
            "local:test",
        )
        .unwrap_err();
    assert_eq!(off.stable_code(), Some("WORKFLOW.SHARED_FLOW.DISABLED"));

    // Recorded processes (#958): a record and its close; a program whose boot cannot be read
    // is not recorded; a run's leftover is stopped (STOPPING, STOPPED, then the run's
    // PROJECT.PROCESSES.STOPPED); one the OS cannot verify ages out a day later.
    use tamma_core::long_lived::{recording, started};
    use tamma_workflows::processes::{ProcessKind, Seen};
    let os = Arc::new(Processes::default());
    for pid in [4_191_901, 4_191_902, 4_191_903, 4_191_904] {
        os.seen.lock().unwrap().insert(pid, Seen::Alive(111));
    }
    wf.set_process_control(os.clone());
    let sink = Arc::new(ForRun(wf.clone()));
    let record = |pid| recording(sink.clone(), || started(ProcessKind::Preview, pid, true));
    drop(record(4_191_901));
    os.no_boot.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(!record(4_191_902).is_recorded());
    os.no_boot.store(false, std::sync::atomic::Ordering::SeqCst);
    std::mem::forget(record(4_191_903));
    std::mem::forget(record(4_191_904));
    os.seen.lock().unwrap().insert(4_191_904, Seen::Unknown);
    // The run ends with no stop flow provided (SHARED_FLOW.DEFINITION.UNAVAILABLE), then one is.
    wf.drive("run-gone").unwrap_err();
    wf.set_shared_flows(common::sample_flows(&[(
        tamma_workflows::processes::STOP_FLOW,
        &common::sample_stop(),
    )]));
    let stop = || {
        wf.shared_flow_run(
            json!({"flow_id": tamma_workflows::processes::STOP_FLOW, "project_id": "proj", "trigger": "person-request", "wait": true}),
            "local:test",
        )
        .unwrap()
    };
    stop();
    h.clock.advance(86_400_000);
    stop();

    // The machine's load (#959): a heavy step at the gate (MACHINE.LOAD.HELD, here going on
    // with an unknown reading) and a check run (MACHINE.LOAD.CHECKED).
    // Without a check, an unreadable disk lets the step go and says so
    // (MACHINE.LOAD.DISK_UNKNOWN).
    wf.set_shared_flows(tamma_workflows::shared_flows::load(&[]));
    wf.set_load_gate(Arc::new(NoLoad));
    wf.heavy_step(None, tamma_workflows::machine::HeavyKind::TestRun, || ())
        .unwrap();
    wf.set_shared_flows(common::sample_flows(&[(
        tamma_workflows::machine::CHECK_FLOW,
        &common::sample_check(),
    )]));
    wf.set_load_gate(Arc::new(NoLoad));
    wf.heavy_step(None, tamma_workflows::machine::HeavyKind::TestRun, || ())
        .unwrap();
    wf.shared_flow_run(
        json!({"flow_id": tamma_workflows::machine::CHECK_FLOW, "project_id": "proj", "trigger": "status-request", "wait": true}),
        "local:test",
    )
    .unwrap();

    // Unconfined project check allowed at the unsandboxed shell autonomy level (85):
    // emits `WORKFLOW.UNCONFINED_CHECK.ALLOWED` without local paths or secret arguments.
    #[derive(Debug)]
    struct UnconfinedContractRunner;
    impl tamma_workflows::ports::CommandRunner for UnconfinedContractRunner {
        fn run(
            &self,
            _cwd: &std::path::Path,
            _argv: &[String],
            _timeout: std::time::Duration,
        ) -> tamma_workflows::ports::CommandOutcome {
            tamma_workflows::ports::CommandOutcome {
                exit_code: Some(0),
                timed_out: false,
                output_tail: "ok".into(),
                full_output: None,
                report: None,
            }
        }
        fn is_confined(&self) -> bool {
            false
        }
    }
    let mut ucfg = h.config();
    ucfg.ports.runner = Arc::new(UnconfinedContractRunner);
    let events_sink = h.events.clone();
    let changed_sink = h.events_changed.clone();
    let uwf = tamma_workflows::Workflows::open(
        ucfg,
        Arc::new(move |e: &tamma_workflows::WorkflowEvent| {
            events_sink.lock().unwrap().push(e.clone());
            changed_sink.notify_all();
            Ok(())
        }),
    )
    .unwrap();
    uwf.governance_dial_set(json!({"value": 85, "surface": "settings"}), "local:test")
        .unwrap();
    let u_wid = uwf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "wait": false,
            }),
            "local:test",
        )
        .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let u_row = uwf.workflow_row(&u_wid).unwrap();
    assert_eq!(
        uwf.authorize_unconfined_check_for_tests(
            Some(&u_row),
            Some(repo),
            &["cargo".to_owned(), "test".to_owned()],
            || false,
        ),
        tamma_workflows::engine::CheckAuth::Allowed
    );
}

#[test]
fn every_emitted_event_appends_to_a_real_store() {
    let (h, repo) = Harness::new().with_git();
    exercise(&h, &repo);
    let events = h.events.lock().unwrap().clone();
    assert!(events.len() > 150, "{} events", events.len());

    let store_dir = h.base.join("store");
    std::fs::create_dir_all(&store_dir).unwrap();
    let store = tamma_store::Store::open_at(
        &store_dir.join("tamma.db"),
        &store_dir.join("blobs"),
        tamma_store::StoreConfig::default(),
    )
    .unwrap();
    let base = h.base.to_string_lossy().to_string();
    let mut seen = BTreeSet::new();
    for e in &events {
        seen.insert(e.event_type.clone());
        assert!(
            !has_null(&e.payload),
            "{} carries a null (merge-patch would delete fields): {}",
            e.event_type,
            e.payload
        );
        let raw = serde_json::to_string(&e.payload).unwrap();
        assert!(
            !raw.contains(&base),
            "{} leaks a local path: {raw}",
            e.event_type
        );
        for name in ["CANARY_HYG_7Q", "canary_dir_7Q", "canary-host-7q"] {
            assert!(
                !raw.contains(name),
                "{} leaks a file name: {raw}",
                e.event_type
            );
        }
        if let Some(s) = e.payload.get("status") {
            assert!(
                s.as_str().is_some_and(|s| !s.is_empty() && s.len() <= 64),
                "{} status {s}",
                e.event_type
            );
        }
        let key = match e.event_type.split('.').next().unwrap() {
            "WORKFLOW" => Some("workflow_id"),
            "DOCUMENT" => Some("document_id"),
            "TASK" => Some("task_id"),
            _ => None,
        };
        if let Some(k) = key {
            assert!(
                e.payload[k].as_str().is_some_and(|v| !v.is_empty()),
                "{} lacks {k}",
                e.event_type
            );
        }
        let out = store
            .append(store_request(e).unwrap())
            .unwrap_or_else(|err| panic!("{} rejected: {err}", e.event_type));
        assert!(!out.replayed && !out.is_conflict(), "{}", e.event_type);
        // Redelivery (crash before `delivered_at`) replays the receipt, never duplicates.
        let again = store.append(store_request(e).unwrap()).unwrap();
        assert!(again.replayed, "{} redelivery must replay", e.event_type);
    }
    assert_eq!(
        store.head().unwrap().as_sql(),
        i64::try_from(events.len()).unwrap(),
        "one stored event per outbox row"
    );

    // Read models folded.
    let snap = store.snapshot().unwrap();
    let rows = |name: &str| {
        snap.tables
            .iter()
            .find(|t| t.name == name)
            .map_or(0, |t| t.rows.len())
    };
    assert!(rows("workflows") >= 5);
    assert!(rows("documents") >= 10);
    assert!(rows("tasks_inbox") >= 4);

    // Desktop PROJECTED_TYPES payload shapes.
    let first = |ty: &str| {
        events
            .iter()
            .find(|e| e.event_type == ty)
            .unwrap_or_else(|| panic!("no {ty}"))
            .payload
            .clone()
    };
    for ty in [
        "NET.HOST.GRANTED",
        "NET.HOST.REVOKED",
        "NET.CALLER_INFO.ASKED",
        "NET.CALLER_INFO.CLEARED",
    ] {
        let p = first(ty);
        assert!(
            p["project_id"] == "proj" && p["entry_id"].is_string(),
            "{ty}: {p}"
        );
    }
    let m = first("ORC.MESSAGE.APPENDED");
    assert!(m["projectId"].is_string() && m["text"].is_string() && m["author"] == "orc");
    let m = first("ORC.MESSAGE.SUBMITTED");
    assert_eq!(m["author"], "user");
    let n = first("ORC.WORK.NOT_STARTED");
    assert!(n["projectId"] == "proj" && n["messageId"].is_string() && n["code"] == "failed");
    let d = first("ORC.START.DISMISSED");
    assert!(d["projectId"] == "proj" && d["proposalId"].is_string());
    let sqs = first("ORC.SIDE_QUEST.STARTED");
    assert!(
        sqs["sideQuestId"].is_string()
            && sqs["projectId"] == "proj"
            && sqs["tool"] == "background_agent"
    );
    let sqf = first("ORC.SIDE_QUEST.FINISHED");
    assert!(
        sqf["sideQuestId"] == sqs["sideQuestId"]
            && sqf["projectId"] == "proj"
            && sqf["status"] == "completed"
    );
    let st = first("SUBTHREAD.STEER.SUBMITTED");
    assert!(
        st["subThreadId"].is_string()
            && st["text"].is_string()
            && st["mentionsOrc"] == false
            && st["orcTokens"] == 0
    );
    for ty in ["SUBTHREAD.SPAWN.RECORDED", "SUBTHREAD.STATUS.CHANGED"] {
        for e in events.iter().filter(|e| e.event_type == ty) {
            let p = &e.payload;
            assert!(
                p["subThreadId"].is_string()
                    && p["projectId"].is_string()
                    && p["agent"].is_string()
                    && p["title"].is_string()
            );
            assert!(
                ["running", "waiting", "error", "done"].contains(&p["status"].as_str().unwrap()),
                "{p}"
            );
        }
    }
    for e in events
        .iter()
        .filter(|e| e.event_type == "POLICY.AUTONOMY.CHANGED")
    {
        let v = e.payload["value"].as_i64().unwrap();
        assert!((0..=100).contains(&v));
    }
    let d = first("LAWH.DECISION.PUBLISHED");
    assert!(
        d["decisionId"].is_string()
            && d["projectId"].is_string()
            && d["title"].is_string()
            && d["summary"].is_string()
            && d["url"].is_string()
    );
    assert!(["normal", "always_escalate"].contains(&d["severity"].as_str().unwrap()));
    for o in d["options"].as_array().unwrap() {
        assert!(
            o["id"].is_string()
                && o["label"].is_string()
                && o["votes"].is_number()
                && o["recommended"].is_boolean()
        );
    }
    let r = first("REPO.HYGIENE.RECORDED");
    assert!(r["projectId"].is_string() && r["workflowId"].is_string());
    assert_eq!(
        (
            r["secret"].as_u64(),
            r["generated"].as_u64(),
            r["local"].as_u64(),
            r["trackedSecret"].as_u64()
        ),
        (Some(1), Some(1), Some(0), Some(0))
    );
    let k = first("REPO.COMMIT_PUSH.HOOKS_CHECKED");
    let keys: BTreeSet<_> = k.as_object().unwrap().keys().cloned().collect();
    assert_eq!(
        keys,
        [
            "commands",
            "hooks",
            "level",
            "op",
            "opaque",
            "opaque_codes",
            "projectId",
            "raised_by",
            "trigger",
            "workflowId",
            "workflow_id"
        ]
        .into_iter()
        .map(str::to_owned)
        .collect()
    );
    assert_eq!(
        (k["hooks"].as_u64(), k["level"].as_u64()),
        (Some(1), Some(1))
    );
    let c = first("REPO.COMMIT_PUSH.RECORDED");
    assert!(c["projectId"].is_string() && c["workflowId"].is_string());
    assert_eq!(
        (
            c["outcome"].as_str(),
            c["secret"].as_u64(),
            c["files"].as_u64()
        ),
        (Some("committed"), Some(0), Some(1))
    );
    // A turn's input set: ids, kinds and counts only.
    let recorded: Vec<Value> = events
        .iter()
        .filter(|e| e.event_type == "WORKFLOW.INPUTS.RECORDED")
        .map(|e| e.payload.clone())
        .collect();
    assert!(recorded.iter().any(|i| i["total"].as_u64() > Some(0)));
    for i in &recorded {
        assert!(
            i["workflow_id"].is_string() && i["stage_id"].is_string() && i["turn_id"].is_string()
        );
        let items = i["inputs"].as_array().unwrap();
        for item in items {
            let keys: BTreeSet<_> = item.as_object().unwrap().keys().cloned().collect();
            assert_eq!(keys, BTreeSet::from(["id".to_owned(), "kind".to_owned()]));
            let id = item["id"].as_str().unwrap();
            assert!(
                !id.contains('/') && !id.contains('\\') && !id.contains(' '),
                "{id}"
            );
        }
        assert_eq!(i["total"].as_u64(), Some(items.len() as u64));
    }
    // A mutation run of an asked exact string: ids, the point, the failing tests (count and
    // names) and the time, never the string itself.
    let m = first("WORKFLOW.EXACT_STRING.MUTATED");
    let keys: BTreeSet<_> = m.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        BTreeSet::from([
            "workflow_id",
            "project_id",
            "origin",
            "occurrence",
            "point",
            "caught",
            "failed_tests",
            "failed_test_names",
            "duration_ms"
        ]),
        "{m}"
    );
    // The failing tests' names: bounded, each relative to the checkout.
    let names = m["failed_test_names"].as_array().unwrap();
    assert!(names.len() <= 20 && names.len() as u64 <= m["failed_tests"].as_u64().unwrap());
    assert!(
        names
            .iter()
            .all(|n| !n.as_str().unwrap().contains("tamma-verify-")),
        "{m}"
    );
    assert!(!m.to_string().contains("ready: yes"), "{m}");
    let fr = first(tamma_workflows::completion::FORMAT_RETRY_EVENT);
    let fr_keys: BTreeSet<_> = fr.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        fr_keys,
        BTreeSet::from([
            "workflow_id",
            "status",
            "project_id",
            "generation",
            "stage",
            "attempt",
            "category",
            "expected_sources",
            "got_sources",
        ]),
        "{fr}"
    );
    assert_eq!(fr["attempt"], 2);
    assert_eq!(fr["category"], "source_count_mismatch");
    assert!(
        !fr.to_string().contains("CANARY_RAW_COMPLETION_SLIP"),
        "{fr}"
    );
    let l = first("LAWH.DECISION.LOCKED");
    assert!(l["decisionId"].is_string() && l["optionId"].is_string());
    // Projected PROJECT.* events carry the store's key (`project_id`), or the store refuses
    // them; a definition that did not load says so once.
    for ty in ["PROJECT.REPOS.FOUND", "PROJECT.REPOS.DISCOVERED"] {
        let p = first(ty);
        assert_eq!(p["project_id"], "proj", "{ty}: {p}");
    }
    assert_eq!(first("PROJECT.REPOS.DISCOVERED")["outcome"], "changed");
    assert_eq!(first("MACHINE.LOAD.HELD")["outcome"], "proceeded_unknown");
    assert_eq!(first("MACHINE.LOAD.CHECKED")["trigger"], "status-request");
    for ty in [
        "PROJECT.PROCESS.RECORDED",
        "PROJECT.PROCESS.CLOSED",
        "PROJECT.PROCESS.NOT_RECORDED",
        "PROJECT.PROCESS.STOPPING",
        "PROJECT.PROCESS.STOPPED",
        "PROJECT.PROCESS.AGED_OUT",
        "PROJECT.PROCESSES.STOPPED",
    ] {
        let p = first(ty);
        assert_eq!(p["project_id"], "proj", "{ty}: {p}");
    }
    let off = first("SHARED_FLOW.DEFINITION.DISABLED");
    assert_eq!(off["flowId"], "broken.flow", "{off}");
    let absent = first("SHARED_FLOW.DEFINITION.UNAVAILABLE");
    assert_eq!(absent["trigger"], "run-ended", "{absent}");

    // Coverage: every event literal in the runtime source was produced by the scenario.
    let re = regex::Regex::new(r#""([A-Z][A-Z0-9_]*\.[A-Z][A-Z0-9_]*\.[A-Z][A-Z0-9_]*)""#).unwrap();
    let mut declared = BTreeSet::new();
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for entry in std::fs::read_dir(&src).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|x| x == "rs") {
            let text = std::fs::read_to_string(&path).unwrap();
            for c in re.captures_iter(&text) {
                let ty = c[1].to_owned();
                // Stable error codes share the grammar; only event producers count.
                if [
                    "WORKFLOW.",
                    "DOCUMENT.",
                    "TASK.",
                    "ORC.",
                    "SUBTHREAD.",
                    "POLICY.AUTONOMY",
                    "LAWH.",
                    "SCHEDULE.OCCURRENCE",
                    "SCHEDULE.DEFINITION",
                    "REPO.",
                    "STATUS.",
                    "PROJECT.",
                    "SHARED_FLOW.",
                    "MACHINE.",
                ]
                .iter()
                .any(|p| ty.starts_with(p))
                    && !ty.contains(".FAILED\"")
                    && ![
                        "DOCUMENT.TYPE.UNKNOWN",
                        "DOCUMENT.STATE.ILLEGAL_TRANSITION",
                        "DOCUMENT.REVISION.EXISTS",
                        "DOCUMENT.VALIDATE.FAILED",
                        "WORKFLOW.DEFINITION.UNKNOWN",
                        "WORKFLOW.STATE.TERMINAL",
                        "WORKFLOW.INPUT.MISSING",
                        // Closed error codes for invalid `reads_stages` declarations or
                        // missing/truncated required stage outputs (carried in workflow/stage
                        // error payloads, not standalone event types; tested in
                        // tests/reads_stages.rs and tests/flow_check.rs).
                        "WORKFLOW.INPUT.INVALID_READS_STAGES",
                        "WORKFLOW.STAGE_OUTPUT.MISSING",
                        "WORKFLOW.STAGE_OUTPUT.TRUNCATED",
                        "TASK.REVISION.CONFLICT",
                        "POLICY.AUTONOMY.CHANGED_UNUSED",
                        // Closed codes of a refused Orchestrator start, carried in
                        // ORC.TOOL.FAILED (see orc_governance).
                        "ORC.START.BAD_ARGUMENTS",
                        "ORC.START.NO_FOLDER",
                        // Recorded only when a docs step fails after writing (a commit the
                        // secret guard stops); a refused check writes nothing and records no
                        // rollback. Produced by tests/spec_files_guard.rs
                        // (a_secret_named_file_in_the_worktree_stops_the_docs_commit) and the
                        // repo_files unit tests.
                        "WORKFLOW.DOCS.ROLLED_BACK",
                        // Recorded only when the status-answer done check finds a claim with no
                        // source and sends the run back to gather; the public API gives no way to
                        // make a claim unsourced. Produced by the status_answer unit test
                        // workflow_loops_back_to_gather_on_unsourced_claim_and_flags_stale_docs.
                        "WORKFLOW.STAGE.RETRIED",
                        // Recorded only when status-answer finds a stale document to flag; the
                        // public API gives no way to seed one. Produced by the same status_answer
                        // unit test, and by the status_fix_stale unit tests.
                        "STATUS.STALE.FLAGGED",
                        // Recorded only when status-answer's fix-stale step edits a stale PR
                        // description or label; the public API gives no way to seed one. Produced
                        // by the status_fix_stale unit tests
                        // (an_edit_under_the_dial_runs_at_once_without_asking).
                        "STATUS.STALE.UPDATED",
                        // Closed codes of a refused shared-flow start (a start not made by
                        // workflow.shared.run, and a flow that is off), carried in the error;
                        // produced in exercise() and by tests/shared_flows.rs.
                        "WORKFLOW.SHARED_FLOW.START",
                        "WORKFLOW.SHARED_FLOW.DISABLED",
                        // Closed codes of an engine 8 `match` turn refused while its inputs
                        // are built (locked output changed or not kept), carried in the
                        // error, not events; produced in exercise().
                        "WORKFLOW.LOCKED_OUTPUT.CHANGED",
                        "WORKFLOW.LOCKED_OUTPUT.MISSING",
                        // Closed codes of a refused cancel of a kept store flow start (it
                        // started already, or is no longer kept), carried in the error;
                        // produced by tests/flow_store.rs.
                        "WORKFLOW.HELD_START.STARTED",
                        "WORKFLOW.HELD_START.GONE",
                        // Closed codes of a start refused a keep past a code floor (too many
                        // for its project, too large), carried in the error; produced by
                        // tests/shared_flows.rs.
                        "WORKFLOW.HELD_START.TOO_MANY",
                        "WORKFLOW.HELD_START.TOO_LARGE",
                        // A start kept while its flow downloads, and a kept start cancelled:
                        // exercise() has no flow store that may still bring a flow. Produced
                        // by tests/shared_flows.rs and tests/flow_store.rs.
                        "WORKFLOW.HELD_START.KEPT",
                        "WORKFLOW.HELD_START.CANCELLED",
                        // Closed codes of a heavy step the load gate did not let run, carried
                        // in the error; produced by tests/machine_load.rs.
                        "MACHINE.LOAD.BUSY",
                        "MACHINE.LOAD.DISK_FULL",
                        "MACHINE.LOAD.CANCELLED",
                    ]
                    .contains(&ty.as_str())
                {
                    declared.insert(ty);
                }
            }
        }
    }
    // `automation:schedule.dispatch` cannot be disabled through the public API, so the denied
    // branch is defensive only (same builder as every other occurrence event).
    let missing: Vec<_> = declared
        .difference(&seen)
        .filter(|t| *t != "SCHEDULE.OCCURRENCE.DENIED")
        .collect();
    assert!(
        missing.is_empty(),
        "never produced (untested contract): {missing:?}"
    );
}

/// #360: `ORC.TOOL.APPROVAL_REQUIRED` for a start proposal carries only ids and closed codes
/// (`proposalId`, `flowKind`, etc.) — never the project folder path, proposed test/lint commands,
/// or free-form proposal text. Full details are read through the local-only `orc.start_proposal`
/// IPC call.
#[test]
fn start_proposal_event_carries_no_path_or_commands() {
    let h = Harness::new();
    let wf = h.open();
    let canary_folder = "/home/dev/canary-folder-360-secret";
    let canary_test = vec![
        "cargo".to_owned(),
        "test".to_owned(),
        "--canary-test-360".to_owned(),
    ];
    let canary_lint = vec![
        "cargo".to_owned(),
        "clippy".to_owned(),
        "--canary-lint-360".to_owned(),
    ];
    let canary_title = "CANARY_PROPOSAL_TITLE_360";
    let canary_brief = "CANARY_PROPOSAL_BRIEF_360";

    h.chat.push(ChatReply {
        models: Default::default(),
        text: "Please review and approve this start proposal.".into(),
        tool_calls: vec![ToolCall {
            tool: "workflow.start".into(),
            args: json!({
                "definition_id": "adl.issue-to-pr",
                "title": canary_title,
                "brief": canary_brief,
                "test_command": canary_test,
                "lint_command": canary_lint,
            }),
        }],
        provider_instance_id: Some("scripted".into()),
        output_tokens: 12,
    });

    let chat_req = json!({"text": "Fix the bug", "project_id": "shop", "command_id": "chat-360"});
    let chat = wf
        .orc_project_chat(
            chat_req.clone(),
            "local:test",
            Some(("shop".into(), canary_folder.into())),
        )
        .unwrap();
    let result = &chat["tool_results"][0];
    assert_eq!(result["status"], "approval_required", "{chat}");
    assert_eq!(result["flow_kind"], "adl.issue-to-pr", "{chat}");
    assert!(
        result.get("proposal").is_none(),
        "orc.chat response must not embed `proposal`: {result}"
    );
    let chat_raw = serde_json::to_string(&chat).unwrap();
    for canary in [
        canary_folder,
        "canary-folder-360-secret",
        "--canary-test-360",
        "--canary-lint-360",
        canary_title,
        canary_brief,
        "cargo",
    ] {
        assert!(
            !chat_raw.contains(canary),
            "orc.chat response leaked `{canary}`: {chat_raw}"
        );
    }
    let proposal_id = result["proposal_id"].as_str().unwrap().to_owned();

    // Legacy replayed receipts stored before #360 must also have `proposal` stripped on replay.
    {
        let db =
            rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
        let stored_receipt: String = db
            .query_row(
                "SELECT response FROM receipts WHERE scope = 'orc.chat' AND command_id = 'chat-360'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let mut legacy_receipt: Value = serde_json::from_str(&stored_receipt).unwrap();
        legacy_receipt["tool_results"][0]["proposal"] = json!({
            "repo_path": canary_folder,
            "test_command": canary_test,
            "lint_command": canary_lint,
            "title": canary_title,
            "brief": canary_brief,
        });
        db.execute(
            "UPDATE receipts SET response = ?1 WHERE scope = 'orc.chat' AND command_id = 'chat-360'",
            [serde_json::to_string(&legacy_receipt).unwrap()],
        )
        .unwrap();
    }
    let replayed = wf
        .orc_project_chat(
            chat_req,
            "local:test",
            Some(("shop".into(), canary_folder.into())),
        )
        .unwrap();
    assert_eq!(replayed["replayed"], true);
    assert_eq!(
        replayed["tool_results"][0]["proposal_id"],
        json!(proposal_id)
    );
    assert!(
        replayed["tool_results"][0].get("proposal").is_none(),
        "replayed orc.chat receipt must strip legacy `proposal`: {replayed}"
    );
    let replayed_raw = serde_json::to_string(&replayed).unwrap();
    for canary in [
        canary_folder,
        "canary-folder-360-secret",
        "--canary-test-360",
        "--canary-lint-360",
        canary_title,
        canary_brief,
        "cargo",
    ] {
        assert!(
            !replayed_raw.contains(canary),
            "replayed orc.chat receipt leaked `{canary}`: {replayed_raw}"
        );
    }

    let events = h.events.lock().unwrap().clone();
    let approval_ev = events
        .iter()
        .find(|e| e.event_type == "ORC.TOOL.APPROVAL_REQUIRED")
        .expect("ORC.TOOL.APPROVAL_REQUIRED must be emitted");

    let payload = &approval_ev.payload;
    assert_eq!(payload["proposalId"], json!(proposal_id));
    assert_eq!(payload["projectId"], json!("shop"));
    assert_eq!(payload["tool"], json!("workflow.start"));
    assert_eq!(
        payload["actionKey"],
        json!("platform-task:workflow.control")
    );
    assert_eq!(payload["flowKind"], json!("adl.issue-to-pr"));
    assert!(
        payload.get("proposal").is_none(),
        "start proposal event must not embed `proposal`: {payload}"
    );
    assert!(
        payload.get("flowTitle").is_none(),
        "start proposal event should carry closed `flowKind` only: {payload}"
    );

    let keys: BTreeSet<&str> = payload
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        BTreeSet::from([
            "orcId",
            "projectId",
            "tool",
            "messageId",
            "actionKey",
            "proposalId",
            "flowKind",
            "keepsCards",
        ]),
        "unexpected fields on ORC.TOOL.APPROVAL_REQUIRED: {payload}"
    );

    let raw = serde_json::to_string(payload).unwrap();
    for canary in [
        canary_folder,
        "canary-folder-360-secret",
        "--canary-test-360",
        "--canary-lint-360",
        canary_title,
        canary_brief,
        "cargo",
    ] {
        assert!(
            !raw.contains(canary),
            "ORC.TOOL.APPROVAL_REQUIRED leaked `{canary}`: {raw}"
        );
    }

    // Local IPC method returns the full proposal details for the owning project only.
    let details = wf
        .orc_start_proposal(json!({"project_id": "shop", "proposal_id": proposal_id}))
        .unwrap();
    assert_eq!(details["proposal_id"], json!(proposal_id));
    assert_eq!(details["project_id"], json!("shop"));
    assert_eq!(details["state"], json!("recorded"));
    assert_eq!(details["flow_kind"], json!("adl.issue-to-pr"));
    assert_eq!(details["flow_title"], json!("Fix and merge"));
    assert_eq!(details["title"], json!(canary_title));
    assert_eq!(details["brief"], json!(canary_brief));
    assert_eq!(details["repo_path"], json!(canary_folder));
    assert_eq!(details["test_command"], json!(canary_test));
    assert_eq!(details["lint_command"], json!(canary_lint));

    // Another project cannot read this proposal (fails closed as not found).
    let wrong_project = wf
        .orc_start_proposal(json!({"project_id": "other", "proposal_id": proposal_id}))
        .unwrap_err();
    assert_eq!(wrong_project.code, tamma_core::ErrorCode::NotFound);
}

#[test]
fn the_static_store_principal_is_a_valid_principal_id() {
    // `store_request` relies on this to build every outbox command identity.
    assert!(tamma_core::PrincipalId::new(tamma_workflows::events::STORE_PRINCIPAL).is_ok());
}
