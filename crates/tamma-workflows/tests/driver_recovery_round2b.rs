//! What the inbox reports when a run loses its backend or checkout.
#![allow(clippy::unwrap_used)]
mod common;
use common::Harness;
use serde_json::json;

fn seed_wait(h: &Harness, id: &str, thread: &str) {
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let wait = json!({"wait_id":"wait-1","stage_id":"ask","kind":"question","question":"Who uses this?",
        "questions":[{"id":"q1","text":"Who uses this?"}],
        "options":[{"id":"answer","label":"Answer"},{"id":"proceed","label":"Proceed"}]});
    db.execute("INSERT INTO requirements_runs
        (run_id, workflow_id, engine, remote_run_id, project_id, thread_id, wire_thread_id, origin,
         status, phase, stage, waiting_for, wait, bookmark_token, max_rounds, started_at_ms, updated_at_ms)
        VALUES (?1,'desktop-requirements','brain',?1,'shop',?2,?2,'chat',
         'active','human','ask','human',?3,'saved-token',2,0,0)",
        rusqlite::params![id,thread,wait.to_string()]).unwrap();
    db.execute(
        "INSERT INTO requirements_data(run_id,request) VALUES (?1,'Export invoices')",
        [id],
    )
    .unwrap();
}

fn seed_debug_wait(db: &rusqlite::Connection, id: &str, work: &str, thread: &str) {
    let wait = json!({
        "wait_id":"ask-debug", "stage_id":"intake", "kind":"question", "question":"Where does it fail?",
        "options":[{"id":"answer","label":"Answer"}], "questions":[{"id":"q","text":"Which screen?"}]
    });
    db.execute(
        "INSERT INTO dev_runs(run_id,kind,workflow_id,engine,work_workflow_id,project_id,thread_id,
            wire_thread_id,origin,status,phase,stage,waiting_for,wait,started_at_ms,updated_at_ms)
         VALUES (?1,'debug','adl.debug','local',?2,'shop',?3,'wire','chat','active','human','intake','human',?4,0,0)",
        rusqlite::params![id, work, thread, wait.to_string()],
    ).unwrap();
    db.execute(
        "INSERT INTO dev_run_data(run_id,request) VALUES (?1,'Reproduce display issue')",
        [id],
    )
    .unwrap();
}

#[test]
fn disconnected_or_incomplete_runs_keep_the_step_and_report_what_recovery_needs() {
    let h = Harness::new();
    let wf = h.open();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    seed_wait(&h, "disconnected-requirements", "invoices");
    wf.requirements_drive("disconnected-requirements").unwrap();
    let req = h
        .open()
        .requirements_get(json!({"run_id":"disconnected-requirements"}))
        .unwrap();
    assert_eq!(req["wait"]["wait_id"], "wait-1");
    assert_eq!(req["waiting_for_you"], true);
    assert!(req["last_error"]
        .as_str()
        .unwrap()
        .contains("Tamma AI is not connected"));

    for (id, engine, path, why) in [
        (
            "disconnected-debug",
            "brain",
            None,
            "Tamma AI is not connected",
        ),
        ("lost-checkout", "local", None, "no worktree"),
        (
            "lost-agent",
            "local",
            Some(h.base.as_path()),
            "No agent can run debugging",
        ),
    ] {
        seed_debug_wait(&db, id, "missing-parent", id);
        db.execute("UPDATE dev_runs SET engine=?2,phase='step',waiting_for='none',wait=NULL WHERE run_id=?1",rusqlite::params![id,engine]).unwrap();
        if let Some(path) = path {
            db.execute(
                "UPDATE dev_run_data SET worktree=?2 WHERE run_id=?1",
                rusqlite::params![id, path.to_str()],
            )
            .unwrap();
        }
        assert_eq!(wf.devrun_drive(id).unwrap(), "active");
        let saved = h.open().devruns_get(json!({"run_id":id})).unwrap();
        assert!(
            saved["last_error"].as_str().unwrap().contains(why),
            "{id}: {saved}"
        );
        assert_eq!(saved["stage"], "intake");
        assert_eq!(saved["phase"], "step");
        assert_eq!(saved["waiting_for_you"], false);
        assert_eq!(saved["documents"], json!([]));
    }
}

#[test]
fn a_corrupt_receipt_is_reported_without_advancing_the_saved_step() {
    let h = Harness::new();
    let wf = h.open();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    seed_debug_wait(&db, "bad-receipt", "invoice-work", "invoices");
    db.execute("UPDATE dev_runs SET phase='step', wait=NULL, waiting_for='none', pending_receipt='unfinished' WHERE run_id='bad-receipt'",[]).unwrap();
    let err = wf.devrun_drive("bad-receipt").unwrap_err();
    assert_eq!(err.code, tamma_core::ErrorCode::Internal);
    assert!(err.message.starts_with("encoding failure:"));
    let saved = h
        .open()
        .devruns_get(json!({"run_id":"bad-receipt"}))
        .unwrap();
    assert_eq!(saved["stage"], "intake");
    assert_eq!(saved["documents"], json!([]));
}

#[test]
fn retry_after_account_loss_preserves_the_run_until_the_user_cancels_it() {
    use tamma_workflows::devruns::stages::UnavailableDevAgent;
    let h = Harness::new();
    let mut cfg = h.config();
    cfg.ports.dev_agent = Some(std::sync::Arc::new(UnavailableDevAgent));
    let wf = common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    seed_debug_wait(&db, "no-account", "invoice-work", "invoices");
    db.execute(
        "UPDATE dev_runs SET phase='step',wait=NULL,waiting_for='none' WHERE run_id='no-account'",
        [],
    )
    .unwrap();
    db.execute(
        "UPDATE dev_run_data SET worktree=?1 WHERE run_id='no-account'",
        [h.base.to_str()],
    )
    .unwrap();
    assert_eq!(wf.devrun_drive("no-account").unwrap(), "active");
    let saved = wf.devruns_get(json!({"run_id":"no-account"})).unwrap();
    assert_eq!(saved["last_error_code"], "DEVRUN.AGENT.UNAVAILABLE");
    assert!(saved["documents"].as_array().unwrap().is_empty());
    wf.devrun_stop("no-account").unwrap();
    let ended = h
        .open()
        .devruns_get(json!({"run_id":"no-account"}))
        .unwrap();
    assert_eq!(ended["status"], "cancelled");
    assert_eq!(ended["waiting_for_you"], false);
}

#[test]
fn masking_codes_from_the_verification_reply_reach_the_rejection_reason() {
    use tamma_workflows::devruns::{debug, stages, Kind};
    for code in debug::MASKING_CODES {
        let raw=json!({"masking":[code,format!(" {} ",code.to_uppercase()),"unknown"],"repro_passed":true,
            "matches_root_cause":true,"notes":"Invoice check needs revision"}).to_string();
        let parsed = stages::read_reply(Kind::Debug, debug::VERIFY, 0, &raw, &Default::default());
        assert_eq!(
            parsed.facts.notes.as_deref(),
            Some("Invoice check needs revision")
        );
        let mut receipt = parsed.receipt.unwrap();
        receipt.tests_passed = Some(true);
        assert_eq!(
            debug::verify_rejection(&debug::State::initial(60), &receipt),
            [format!("masking:{code}")]
        );
    }
}

#[test]
fn a_saved_requirements_approval_accepts_chat_or_hands_the_requested_change_to_the_driver() {
    for choice in ["approve", "change"] {
        let h = Harness::new();
        let wf = h.open();
        wf.set_kicker(std::sync::Arc::new(|_| {}));
        seed_wait(&h, "requirements-invoices", "orc:shop");
        let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
        let wait = json!({"wait_id":"review-1","stage_id":"approve","kind":"plan_decision","question":"Use these requirements?",
            "options":[{"id":"approve","label":"Approve"},{"id":"change","label":"Request changes"}]});
        db.execute(
            "UPDATE requirements_runs SET stage='approve', wait=?1",
            [wait.to_string()],
        )
        .unwrap();
        if choice == "approve" {
            let reply = wf
                .orc_project_chat_from(
                    json!({"project_id":"shop","text":"Looks good!"}),
                    "local-uid:501",
                    None,
                    true,
                )
                .unwrap();
            assert_eq!(
                reply["requirements"],
                json!({"run_id":"requirements-invoices","route":"approve"})
            );
        } else {
            let mut p = json!({"run_id":"requirements-invoices","wait_id":"review-1","choice":"change","change":"  "});
            let err = wf
                .requirements_respond(p.clone(), "local:test")
                .unwrap_err();
            assert_eq!(err.message, "Say what to change.");
            assert_eq!(
                wf.requirements_get(json!({"run_id":"requirements-invoices"}))
                    .unwrap()["waiting_for_you"],
                true
            );
            p["change"] = json!("  Export JSON only.  ");
            wf.requirements_respond(p, "local:test").unwrap();
        }
        let saved = h
            .open()
            .requirements_get(json!({"run_id":"requirements-invoices"}))
            .unwrap();
        assert_eq!(saved["phase"], "respond");
        let queued: String = db
            .query_row(
                "SELECT pending_choice FROM requirements_runs WHERE run_id='requirements-invoices'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(queued, choice);
        assert_eq!(saved["waiting_for_you"], false);
        let change: Option<String> = db
            .query_row(
                "SELECT change_request FROM requirements_data WHERE run_id='requirements-invoices'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            change.as_deref(),
            (choice == "change").then_some("Export JSON only.")
        );
    }
}

#[test]
fn replaying_a_saved_question_only_increments_the_round_for_a_new_wait() {
    use tamma_workflows::requirements::{policy, ReceiptStatus, ReqReceipt};
    let h = Harness::new();
    let wf = h.open();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let mut token = policy::State::initial(2, 60);
    token.stage = policy::ASK.into();
    token.pending = Some(policy::PendingWait {
        wait_id: "wait-1".into(),
        kind: "question".into(),
        reason_code: "unclear".into(),
        question: "Who uses this?".into(),
        options: vec![],
        questions: vec![],
        expires_at_ms: 500,
    });
    for (id, old_wait, expected_round) in [
        ("same-wait", "wait-1", 1),
        ("replaced-wait", "older-wait", 2),
    ] {
        seed_wait(&h, id, id);
        let receipt = ReqReceipt::with_status(ReceiptStatus::Succeeded);
        db.execute("UPDATE requirements_runs SET engine='local',phase='step',round=1,
             wait=json_set(wait,'$.wait_id',?2),bookmark_token=?3,pending_receipt=?4 WHERE run_id=?1",
            rusqlite::params![id,old_wait,serde_json::to_string(&token).unwrap(),serde_json::to_string(&receipt).unwrap()]).unwrap();
        wf.requirements_drive(id).unwrap();
        let latest = h.open().requirements_get(json!({"run_id":id})).unwrap();
        assert_eq!(latest["round"], expected_round, "{latest}");
        assert_eq!(latest["wait"]["wait_id"], "wait-1");
        assert_eq!(latest["waiting_for_you"], true);
    }
}

#[test]
fn the_red_reviewer_gets_only_the_frozen_tests_diff_and_the_saved_lint_evidence() {
    use tamma_workflows::devruns::{coding, stages::ScriptedDevAgent, Kind};
    use tamma_workflows::ports::{PortError, DAEMON_STOPPING};
    let (mut h, repo) = Harness::new().with_git();
    let agent = ScriptedDevAgent::new();
    h.dev_agent = Some(agent.clone());
    let wf = h.open();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    std::fs::write(repo.join("invoice_test.rs"), "baseline\n").unwrap();
    common::git(&repo, &["add", "invoice_test.rs"]);
    common::git(&repo, &["commit", "-qm", "Baseline invoice test"]);
    std::fs::write(repo.join("invoice_test.rs"), "assert_invoice_currency\n").unwrap();
    std::fs::write(repo.join("README.md"), "unrelated_invoice_implementation\n").unwrap();
    seed_debug_wait(&db, "invoice-red", "invoice-project", "invoice-thread");
    db.execute("UPDATE dev_runs SET kind='coding',workflow_id='adl.coding',stage=?1,phase='step',waiting_for='step',wait=NULL WHERE run_id='invoice-red'",[coding::RED_REVIEW]).unwrap();
    let design = "Invoice currency comes from its stored amount.";
    db.execute(
        "INSERT INTO dev_run_docs(run_id,stage,step_seq,kind,sha256,byte_len,body,created_at_ms)
        VALUES('invoice-red','design',1,'plan',?1,?2,?3,0)",
        rusqlite::params![
            tamma_workflows::requirements::stages::sha256_hex(design.as_bytes()),
            design.len(),
            design
        ],
    )
    .unwrap();
    let facts = json!({"base_oid":"HEAD","red_files":["invoice_test.rs"],"last_test_output":"   ","last_lint_output":"lint: invoice check failed"});
    db.execute(
        "UPDATE dev_run_data SET worktree=?1,facts=?2 WHERE run_id='invoice-red'",
        rusqlite::params![repo.to_str(), facts.to_string()],
    )
    .unwrap();
    agent.fail(
        Kind::Coding,
        coding::RED_REVIEW,
        PortError {
            reason: Some(DAEMON_STOPPING.into()),
            ..PortError::retryable("shutting down")
        },
    );
    wf.devrun_drive("invoice-red").unwrap();
    let calls = agent.calls();
    assert_eq!(
        calls.len(),
        1,
        "{:?}",
        wf.devruns_get(json!({"run_id":"invoice-red"}))
    );
    let prompt = &calls[0].prompt;
    assert!(prompt.contains("+assert_invoice_currency"), "{prompt}");
    assert!(prompt.contains("lint: invoice check failed"));
    assert!(prompt.contains(design));
    assert!(!prompt.contains("unrelated_invoice_implementation"));
    assert_eq!(
        h.open()
            .devruns_get(json!({"run_id":"invoice-red"}))
            .unwrap()["stage"],
        coding::RED_REVIEW
    );
}

#[test]
fn a_standalone_requirements_run_keeps_its_id_and_reports_provider_loss_on_its_own_thread() {
    use tamma_workflows::requirements::stages::{
        RequirementsModel, RequirementsTurn, UnavailableRequirementsModel,
    };
    #[derive(Debug, Default)]
    struct Offline(std::sync::Mutex<Vec<String>>);
    impl RequirementsModel for Offline {
        fn turn(
            &self,
            turn: &RequirementsTurn,
        ) -> Result<String, tamma_workflows::ports::PortError> {
            self.0.lock().unwrap().push(turn.workflow_id.clone());
            UnavailableRequirementsModel.turn(turn)
        }
    }
    let h = Harness::new();
    let mut cfg = h.config();
    let offline = std::sync::Arc::new(Offline::default());
    cfg.ports.requirements = offline.clone();
    let wf = common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap();
    seed_wait(&h, "only-requirements", "invoices");
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute("UPDATE requirements_runs SET engine='local',workflow_id='adl.requirements',phase='start',wait=NULL,waiting_for='step',bookmark_token=NULL",[]).unwrap();
    wf.requirements_drive("only-requirements").unwrap();
    let saved = h
        .open()
        .requirements_get(json!({"run_id":"only-requirements"}))
        .unwrap();
    assert_eq!(saved["thread_id"], "invoices");
    assert_eq!(saved["stage"], "assess");
    assert_eq!(saved["waiting_for_you"], false);
    assert!(saved["last_error"]
        .as_str()
        .unwrap()
        .contains("stage failed repeatedly"));
    assert_eq!(
        offline.0.lock().unwrap().as_slice(),
        ["only-requirements"; 3]
    );
}

#[test]
fn resuming_a_thread_only_schedules_its_own_open_runs() {
    use std::sync::{Arc, Mutex};
    let h = Harness::new();
    let wf = h.open();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    for (id, thread) in [("billing-debug", "billing"), ("help-debug", "help")] {
        seed_debug_wait(&db, id, "parent", thread);
    }
    let scheduled = Arc::new(Mutex::new(Vec::new()));
    let calls = scheduled.clone();
    wf.set_kicker(Arc::new(move |id| calls.lock().unwrap().push(id)));
    let listed = wf
        .devruns_resume(json!({"project_id":"shop","thread_id":"billing"}))
        .unwrap();
    assert_eq!(listed["runs"].as_array().unwrap().len(), 1);
    assert_eq!(listed["runs"][0]["run_id"], "billing-debug");
    assert_eq!(*scheduled.lock().unwrap(), ["billing-debug"]);
    assert_eq!(
        wf.devruns_get(json!({"run_id":"help-debug"})).unwrap()["wait"]["wait_id"],
        "ask-debug"
    );
}

#[test]
fn missing_run_data_leaves_a_debug_wait_answerable_after_the_data_is_restored() {
    let h = Harness::new();
    let wf = h.open();
    wf.set_kicker(std::sync::Arc::new(|_| {}));
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    seed_debug_wait(&db, "dbg-restore", "parent", "billing");
    db.execute("DELETE FROM dev_run_data WHERE run_id='dbg-restore'", [])
        .unwrap();
    let answer = json!({"run_id":"dbg-restore","wait_id":"ask-debug","choice":"answer","note":"Only on invoices.","command_id":"billing-answer"});
    assert_eq!(
        wf.devruns_respond(answer.clone(), "local:test")
            .unwrap_err()
            .message,
        "No debugging or coding run with that id."
    );
    db.execute(
        "INSERT INTO dev_run_data(run_id,request) VALUES ('dbg-restore','Check invoice totals')",
        [],
    )
    .unwrap();
    let waiting = wf.devruns_get(json!({"run_id":"dbg-restore"})).unwrap();
    assert_eq!(waiting["wait"]["wait_id"], "ask-debug");
    let saved = wf.devruns_respond(answer, "local:test").unwrap();
    assert_eq!(saved["phase"], "respond");
    let answers: String = db
        .query_row(
            "SELECT json_extract(facts,'$.answers') FROM dev_run_data WHERE run_id='dbg-restore'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&answers).unwrap(),
        json!(["Only on invoices."])
    );
}

#[test]
fn a_restarted_remote_debug_step_uses_the_local_brief_and_reuses_the_existing_question() {
    use std::sync::{Arc, Mutex};
    use tamma_workflows::devruns::{
        debug, receipt::StepReceipt, stages::ScriptedDevAgent, DevAdvance, DevBackend, DevDecision,
        Kind, StartSpec,
    };
    use tamma_workflows::requirements::RunContext;
    use tamma_workflows::Result;
    #[derive(Debug, Default)]
    struct Waiting(Mutex<Vec<(String, u32, String, StepReceipt)>>);
    impl DevBackend for Waiting {
        fn kind(&self) -> Kind {
            Kind::Debug
        }
        fn workflow_id(&self) -> &'static str {
            Kind::Debug.brain_workflow_id()
        }
        fn engine(&self) -> &'static str {
            "brain"
        }
        fn start(&self, _: &str, _: &RunContext, _: &StartSpec, _: i64) -> Result<DevAdvance> {
            panic!("the remote run already exists")
        }
        fn next_step(
            &self,
            token: &str,
            seq: u32,
            stage: &str,
            receipt: &StepReceipt,
            _: i64,
        ) -> Result<DevAdvance> {
            self.0
                .lock()
                .unwrap()
                .push((token.into(), seq, stage.into(), receipt.clone()));
            Ok(DevAdvance{token:"new-token".into(),remote_run_id:None,stale:false,
                decision:DevDecision::Await(serde_json::from_value(json!({"wait_id":"ask-debug","stage_id":"intake","kind":"question","question":"Which project?",
                    "questions":[{"id":"q1","text":"Server wording"}],"options":[{"id":"answer","label":"Answer"}]})).unwrap())})
        }
        fn respond(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: Option<&str>,
            _: i64,
        ) -> Result<DevAdvance> {
            panic!("no person has answered")
        }
        fn cancel(&self, _: &str) -> Result<DevAdvance> {
            panic!("the debug step is active")
        }
    }
    let (mut h, repo) = Harness::new().with_git();
    let agent = ScriptedDevAgent::new();
    h.dev_agent = Some(agent.clone());
    let wf = h.open();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    seed_debug_wait(&db, "saved-debug", "invoice-work", "billing");
    db.execute("UPDATE dev_runs SET engine='brain',phase='step',step_seq=7,bookmark_token='old-token' WHERE run_id='saved-debug'",[]).unwrap();
    db.execute(
        "UPDATE dev_run_data SET worktree=?1 WHERE run_id='saved-debug'",
        [repo.to_str()],
    )
    .unwrap();
    drop(wf);
    let wf = h.open();
    let backend = Arc::new(Waiting::default());
    wf.set_dev_brain(backend.clone());
    agent.on(Kind::Debug,debug::INTAKE,json!({"status":"succeeded","document":"Totals fail on the invoice screen.","environment":"local","verdict":"clarify","questions":[{"text":"Which invoice?","options":["Paid","Pending"]}]}));
    wf.devrun_drive("saved-debug").unwrap();
    let turns = agent.calls();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].action, "triage-intake");
    assert!(turns[0]
        .prompt
        .contains("Write the bug report from the user's request"));
    assert!(turns[0].prompt.contains("Reproduce display issue"));
    let receipts = backend.0.lock().unwrap();
    assert_eq!(receipts.len(), 1);
    let (token, seq, stage, receipt) = &receipts[0];
    assert_eq!(
        (token.as_str(), *seq, stage.as_str()),
        ("old-token", 7, "intake")
    );
    assert!(!receipt.documents.is_empty());
    let state = wf.devruns_get(json!({"run_id":"saved-debug"})).unwrap();
    assert_eq!(state["wait"]["wait_id"], "ask-debug");
    assert_eq!(state["waiting_for_you"], true);
    assert!(h.events_of("DEVRUN.RUN.WAITING").is_empty());
}
