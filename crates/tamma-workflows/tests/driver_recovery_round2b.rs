//! What the inbox reports when a run loses its backend or checkout.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use common::Harness;
use serde_json::json;
use std::sync::{Arc, Mutex};
use tamma_workflows::devruns::{
    debug, receipt::StepReceipt, stages::ScriptedDevAgent, DevAdvance, DevBackend, DevDecision,
    Kind, StartSpec,
};
use tamma_workflows::requirements::RunContext;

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
        let mut receipt = parsed.receipt;
        receipt.tests_passed = Some(true);
        assert_eq!(
            debug::verify_rejection(&debug::State::initial(60), &receipt),
            [format!("masking:{code}")]
        );
    }
}

/// A saved approval takes a requested change, and its card answers it. A generic yes
/// ("Looks good!") approves nothing under the exact rule: the card stays and the person is told
/// the word. The exact word in chat approves nothing either when the saved run has no document
/// to name the version it approves: the card answers it.
#[test]
fn a_saved_requirements_approval_accepts_chat_or_hands_the_requested_change_to_the_driver() {
    for (choice, text) in [
        ("approve", "approve"),
        ("approve", "Looks good!"),
        ("change", ""),
    ] {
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
                    json!({"project_id":"shop","text":text}),
                    "local-uid:501",
                    None,
                    true,
                )
                .unwrap();
            if text != "approve" {
                assert_eq!(
                    reply["requirements"],
                    json!({"run_id":"requirements-invoices","route":"not_exact"})
                );
                let saved = h
                    .open()
                    .requirements_get(json!({"run_id":"requirements-invoices"}))
                    .unwrap();
                assert_eq!(saved["waiting_for_you"], true, "the card is still shown");
                assert_eq!(saved["wait"]["wait_id"], "review-1");
                let queued: Option<String> = db
                    .query_row(
                        "SELECT pending_choice FROM requirements_runs WHERE run_id='requirements-invoices'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(queued, None, "nothing is approved");
                continue;
            }
            // This seeded run has no document, so the word in chat cannot name the version it
            // approves: it approves nothing (`not_taken`; #1109, it fails closed). Only the card
            // approves the recovered wait. (With a document, see
            // `a_saved_approval_never_shown_in_chat_is_not_approved_from_chat`.)
            assert_eq!(
                reply["requirements"],
                json!({"run_id":"requirements-invoices","route":"not_taken"})
            );
            let saved = wf
                .requirements_get(json!({"run_id":"requirements-invoices"}))
                .unwrap();
            assert_eq!(saved["waiting_for_you"], true, "the card is still shown");
            let queued: Option<String> = db
                .query_row(
                    "SELECT pending_choice FROM requirements_runs WHERE run_id='requirements-invoices'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(queued, None, "nothing is approved from chat");
            wf.requirements_respond(
                json!({"run_id":"requirements-invoices","wait_id":"review-1","choice":"approve"}),
                "local:test",
            )
            .unwrap();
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

/// #1109 re-review 5: a saved approval with its document, but no record of being shown in chat
/// (waits saved before 0.1.69 have none): "approve" in chat approves nothing, and the reason is
/// that the person was not shown it there (`not_shown`). The card stays.
#[test]
fn a_saved_approval_never_shown_in_chat_is_not_approved_from_chat() {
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
    db.execute(
        "UPDATE requirements_data SET document = ?1",
        ["# Requirements\n\n## Acceptance criteria\n\n- AC-1: Admins export invoices.\n"],
    )
    .unwrap();
    let reply = wf
        .orc_project_chat_from(
            json!({"project_id":"shop","text":"approve"}),
            "local-uid:501",
            None,
            true,
        )
        .unwrap();
    assert_eq!(
        reply["requirements"],
        json!({"run_id":"requirements-invoices","route":"not_shown"})
    );
    let saved = wf
        .requirements_get(json!({"run_id":"requirements-invoices"}))
        .unwrap();
    assert_eq!(saved["waiting_for_you"], true, "the card is still shown");
    let queued: Option<String> = db
        .query_row(
            "SELECT pending_choice FROM requirements_runs WHERE run_id='requirements-invoices'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(queued, None, "nothing is approved from chat");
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
        action_key: None,
        assumed: false,
        assumption_reason: None,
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

/// A run whose data is missing (an older release, a restored store) and that failed a call does
/// not stop the runs after it from going on after a restart.
#[test]
fn missing_run_data_does_not_keep_other_runs_from_going_on_after_a_restart() {
    use std::sync::{Arc, Mutex};
    let h = Harness::new();
    let wf = h.open();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    for id in ["no-data", "whole"] {
        seed_debug_wait(&db, id, "parent", "billing");
    }
    db.execute(
        "UPDATE dev_runs SET phase='step', waiting_for='step', wait=NULL, last_error='offline'",
        [],
    )
    .unwrap();
    db.execute("DELETE FROM dev_run_data WHERE run_id='no-data'", [])
        .unwrap();
    let scheduled = Arc::new(Mutex::new(Vec::new()));
    let calls = scheduled.clone();
    wf.set_kicker(Arc::new(move |id| calls.lock().unwrap().push(id)));
    wf.devruns_resume(json!({"project_id":"shop","thread_id":"billing"}))
        .unwrap();
    let mut scheduled = scheduled.lock().unwrap().clone();
    scheduled.sort();
    assert_eq!(scheduled, ["no-data", "whole"]);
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

#[derive(Debug)]
struct Waiting {
    kind: Kind,
    receipts: Mutex<Vec<(String, u32, String, StepReceipt)>>,
}
impl Waiting {
    fn new(kind: Kind) -> Arc<Self> {
        Arc::new(Self {
            kind,
            receipts: Mutex::default(),
        })
    }
}
impl DevBackend for Waiting {
    fn kind(&self) -> Kind {
        self.kind
    }
    fn workflow_id(&self) -> &'static str {
        self.kind.brain_workflow_id()
    }
    fn engine(&self) -> &'static str {
        "brain"
    }
    fn start(
        &self,
        _: &str,
        _: &RunContext,
        _: &StartSpec,
        _: i64,
    ) -> tamma_workflows::Result<DevAdvance> {
        panic!("the remote run already exists")
    }
    fn next_step(
        &self,
        token: &str,
        seq: u32,
        stage: &str,
        receipt: &StepReceipt,
        _: i64,
    ) -> tamma_workflows::Result<DevAdvance> {
        self.receipts
            .lock()
            .unwrap()
            .push((token.into(), seq, stage.into(), receipt.clone()));
        Ok(DevAdvance{token:"new-token".into(),remote_run_id:None,stale:false,
            decision:DevDecision::Await(serde_json::from_value(json!({"wait_id":"ask-debug","stage_id":stage,"kind":"question","question":"Which project?",
                "questions":[{"id":"q1","text":"Server wording"}],"options":[{"id":"answer","label":"Answer"}]})).unwrap())})
    }
    fn respond(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: Option<&str>,
        _: Option<&str>,
        _: i64,
    ) -> tamma_workflows::Result<DevAdvance> {
        panic!("no person has answered")
    }
    fn cancel(&self, _: &str) -> tamma_workflows::Result<DevAdvance> {
        panic!("the step is active")
    }
}

#[test]
fn a_restarted_remote_debug_step_uses_the_local_brief_and_reuses_the_existing_question() {
    let (mut h, repo) = Harness::new().with_git();
    let agent = ScriptedDevAgent::new();
    h.dev_agent = Some(agent.clone());
    let wf = h.open();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    wf.set_kicker(Arc::new(|_| {}));
    let work = wf.workflow_start(json!({"definition_id":"adl.plan","project_id":"shop","brief":"Correct invoice totals.","wait":false}), "local:test").unwrap();
    let id = work["workflow_id"].as_str().unwrap();
    let generation = common::status(&wf, id)["generation"].as_i64().unwrap();
    db.execute("INSERT INTO lifecycle_runs(run_id,workflow_id,stage_id,generation,document_type,lineage_id,phase,
        repair_attempt,round,spec,context,created_at,updated_at)
        VALUES(?1,?2,'ambiguity',?3,'ambiguity-assessment','saved-clarification','done',0,0,'{}',?4,'yesterday','yesterday')",
        rusqlite::params![format!("{id}:ambiguity:g{generation}"),id,generation,json!({"clarifications":{"clarified_requirement":"Include credit notes in the total."}}).to_string()]).unwrap();
    seed_debug_wait(&db, "saved-debug", id, "billing");
    db.execute("UPDATE dev_runs SET engine='brain',phase='step',step_seq=7,bookmark_token='old-token' WHERE run_id='saved-debug'",[]).unwrap();
    // The base commit a started run records: the repository's HEAD.
    let base = common::git(&repo, &["rev-parse", "HEAD"]);
    db.execute(
        "UPDATE dev_run_data SET worktree=?1,facts=?2 WHERE run_id='saved-debug'",
        rusqlite::params![repo.to_str(), json!({"base_oid": base}).to_string()],
    )
    .unwrap();
    drop(wf);
    let wf = h.open();
    let backend = Waiting::new(Kind::Debug);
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
    assert!(turns[0]
        .prompt
        .contains("Include credit notes in the total."));
    assert_eq!(turns[0].workflow_id, id);
    let manifests = h.events_of(tamma_workflows::inputs::EVENT);
    let manifest = manifests
        .iter()
        .find(|m| m["turn_id"] == turns[0].op_id)
        .unwrap();
    assert!(
        manifest.to_string().contains("answers:ambiguity"),
        "{manifest}"
    );
    let receipts = backend.receipts.lock().unwrap();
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

#[test]
fn a_restarted_coding_handoff_preserves_lint_and_frozen_tests_for_a_single_debug_child() {
    use tamma_workflows::devruns::{DevStart, Kind};
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.set_kicker(std::sync::Arc::new(|_| {}));
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let wait = json!({"wait_id":"invoice-attempt","stage_id":"green","kind":"question",
        "question":"Debug invoice totals","reason_code":"needs_debug","options":[],"questions":[]});
    db.execute("INSERT INTO dev_runs(run_id,kind,workflow_id,engine,work_workflow_id,work_stage,project_id,
        thread_id,wire_thread_id,origin,status,phase,stage,waiting_for,wait,started_at_ms,updated_at_ms)
        VALUES ('billing-parent','coding','desktop-coding','local','invoice-export','implement','shop',
        'billing','wire-billing','issue','active','human','green','debug',?1,0,0)",[wait.to_string()]).unwrap();
    db.execute("INSERT INTO dev_run_data(run_id,request,worktree,facts) VALUES
        ('billing-parent','Export euros',?1,?2)",rusqlite::params![repo.to_str().unwrap(),
        json!({"last_lint_output":"currency.rs: remove float arithmetic","last_test_output":"invoice total differs",
            "red_files":["tests/invoice.rs"],"test_command":["cargo","test"]}).to_string()]).unwrap();
    assert_eq!(wf.devrun_drive("billing-parent").unwrap(), "active");
    let events = h.events_of("DEVRUN.HANDOFF.STARTED");
    assert_eq!(events.len(), 1);
    let child = events[0]["debugRunId"].as_str().unwrap();
    let start = DevStart {
        kind: Kind::Debug,
        project_id: "shop".into(),
        thread_id: Some("billing".into()),
        work_workflow_id: "invoice-export".into(),
        work_stage: "implement".into(),
        parent_run_id: Some("billing-parent".into()),
        request: "Duplicate request".into(),
        labels: vec![],
        worktree: repo,
        origin: "issue".into(),
        request_id: Some("invoice-attempt".into()),
        test_command: None,
        lint_command: None,
        base_oid: None,
        single_session: false,
        direct_fix_reason: None,
    };
    let next = h.open();
    assert_eq!(next.devrun_start(&start).unwrap(), child);
    let (brief, facts): (String, String) = db
        .query_row(
            "SELECT request,facts FROM dev_run_data WHERE run_id=?1",
            [child],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    for expected in [
        "Export euros",
        "invoice total differs",
        "tests/invoice.rs",
        "The last lint output:\ncurrency.rs: remove float arithmetic",
    ] {
        assert!(brief.contains(expected), "{brief}");
    }
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&facts).unwrap()["test_command"],
        json!(["cargo", "test"])
    );
    assert_eq!(
        next.devruns_get(json!({"run_id":child})).unwrap()["parent_run_id"],
        "billing-parent"
    );
}

#[test]
fn a_coding_step_keeps_the_measured_test_report_and_counts_only_new_tests_in_an_existing_file() {
    use std::{path::Path, time::Duration};
    use tamma_workflows::{
        devruns::coding,
        ports::{CommandOutcome, CommandRunner},
    };
    #[derive(Debug)]
    struct InvoiceRunner {
        output: &'static str,
        code: i32,
    }
    impl CommandRunner for InvoiceRunner {
        fn run(&self, _: &Path, argv: &[String], _: Duration) -> CommandOutcome {
            assert_eq!(argv, ["cargo", "test"]);
            CommandOutcome {
                exit_code: Some(self.code),
                timed_out: false,
                output_tail: self.output.into(),
                full_output: None,
                report: None,
            }
        }

        fn is_confined(&self) -> bool {
            true
        }
    }
    let existing = "#[test]\nfn invoices() { assert!(true); }\n";
    let updated = format!("{existing}#[test]\nfn euro_cents() {{ cents(); }}\n");
    for stage in [coding::RED, coding::VERIFY] {
        let (mut h, repo) = Harness::new().with_git();
        let agent = ScriptedDevAgent::new();
        h.dev_agent = Some(agent.clone());
        let (output, code) = if stage == coding::RED {
            ("error[E0425]: cannot find function `cents` in this scope\n --> tests/invoices.rs:4:18",101)
        } else {
            ("test result: ok. 2 passed; 0 failed", 0)
        };
        h.test_runner = Some(Arc::new(InvoiceRunner { output, code }));
        std::fs::create_dir(repo.join("tests")).unwrap();
        std::fs::write(repo.join("tests/invoices.rs"), existing).unwrap();
        common::git(&repo, &["add", "tests/invoices.rs"]);
        common::git(&repo, &["commit", "-qm", "Existing invoice test"]);
        let wf = h.open();
        let backend = Waiting::new(Kind::Coding);
        wf.set_dev_brain(backend.clone());
        let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
        let id = "saved-invoice-coding";
        let base = common::git(&repo, &["rev-parse", "HEAD"]);
        db.execute("INSERT INTO dev_runs(run_id,kind,workflow_id,engine,work_workflow_id,work_stage,project_id,
            thread_id,wire_thread_id,origin,status,phase,stage,waiting_for,step_seq,bookmark_token,started_at_ms,updated_at_ms)
            VALUES(?1,'coding','desktop-coding','brain','invoice-work','implement','shop','billing','wire','issue','active','step',?2,'step',5,'old-token',0,0)",
            rusqlite::params![id,stage]).unwrap();
        db.execute("INSERT INTO dev_run_data(run_id,request,worktree,facts) VALUES(?1,'Export in cents',?2,?3)",
            rusqlite::params![id,repo.to_str(),json!({"test_command":["cargo","test"],"baseline":{"passed":true,"total":1,"failed":0},
                "baseline_failing":[],"base_oid":base}).to_string()]).unwrap();
        let design = "Invoice totals use integer cents.";
        db.execute("INSERT INTO dev_run_docs(run_id,stage,step_seq,kind,sha256,byte_len,body,created_at_ms)
            VALUES (?1,?2,1,'plan',?3,?4,?5,0)",rusqlite::params![id,coding::DESIGN,
            tamma_workflows::requirements::stages::sha256_hex(design.as_bytes()),design.len(),design]).unwrap();
        let claim = json!({"status":"succeeded","document":"unverified model result","tests_written":99,"tests_failed":99});
        if stage == coding::RED {
            agent.on_with_files(
                Kind::Coding,
                stage,
                claim,
                &[("tests/invoices.rs", &updated)],
            );
        } else {
            agent.on(Kind::Coding, stage, claim);
        }
        wf.devrun_drive(id).unwrap();
        let receipts = backend.receipts.lock().unwrap();
        assert_eq!(
            receipts.len(),
            1,
            "{stage} {}",
            wf.devruns_get(json!({"run_id":id})).unwrap()
        );
        let receipt = &receipts[0].3;
        let measured: String = db
            .query_row(
                "SELECT body FROM dev_run_docs WHERE run_id=?1 AND kind='test_report' AND stage=?2",
                rusqlite::params![id, stage],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!measured.contains("unverified model result"));
        if stage == coding::RED {
            let coding = receipt.coding.as_ref().unwrap();
            assert_eq!(
                (coding.tests_written, coding.tests_failed),
                (Some(1), Some(1))
            );
            assert_eq!(coding.fail_reason.as_deref(), Some("missing_code"));
            assert!(measured.contains("cents"), "{measured}");
        } else {
            assert_eq!(receipt.tests_passed, Some(true));
            assert!(measured.contains("2 passed"), "{measured}");
        }
    }
}

#[test]
fn a_failed_dependency_recheck_keeps_the_step_for_recovery_before_calling_the_agent() {
    let (mut h, repo) = Harness::new().with_git();
    let agent = ScriptedDevAgent::new();
    h.dev_agent = Some(agent.clone());
    let ws = h.workspace.as_ref().unwrap();
    let rec = ws
        .create(&tamma_git::CreateRequest {
            repo_path: repo,
            workflow_id: "invoice-debug".into(),
            base_ref: "main".into(),
            mode: tamma_git::CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    let wf = h.open();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let id = "saved-deps-debug";
    seed_debug_wait(&db, id, "invoice-export", "billing");
    db.execute("UPDATE dev_runs SET engine='brain',phase='step',step_seq=7,bookmark_token='old-token' WHERE run_id=?1",[id]).unwrap();
    db.execute(
        "UPDATE dev_run_data SET worktree=?2 WHERE run_id=?1",
        rusqlite::params![id, rec.worktree_path.to_str()],
    )
    .unwrap();
    let backend = Waiting::new(Kind::Debug);
    wf.set_dev_brain(backend.clone());
    // The checkout gained a Cargo manifest. Recording that change must succeed
    // before the workflow hands the checkout to the next stage.
    std::fs::write(rec.worktree_path.join("Cargo.toml"), "[workspace]\n").unwrap();
    let registry = h.base.join("state/worktrees/registry.json");
    let original = registry.with_extension("saved");
    std::fs::rename(&registry, &original).unwrap();
    std::fs::create_dir(&registry).unwrap();
    wf.devrun_drive(id).unwrap();
    let saved = wf.devruns_get(json!({"run_id":id})).unwrap();
    assert_eq!(saved["last_error_code"], "IMPLEMENT.DEPS.FAILED", "{saved}");
    assert!(agent.calls().is_empty());
    assert!(backend.receipts.lock().unwrap().is_empty());
    std::fs::remove_dir(&registry).unwrap();
    std::fs::rename(original, registry).unwrap();
    agent.on(Kind::Debug,debug::INTAKE,json!({"status":"succeeded","document":"Invoice totals are wrong.","environment":"local","verdict":"clarify","questions":[{"text":"Which invoice?","options":["Paid","Pending"]}]}));
    wf.devrun_drive(id).unwrap();
    let receipts = backend.receipts.lock().unwrap();
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].1, 7);
    assert!(!receipts[0].3.documents.is_empty());
    let recovered = wf.devruns_get(json!({"run_id":id})).unwrap();
    assert!(recovered["last_error_code"].is_null(), "{recovered}");
    assert_eq!(recovered["wait"]["wait_id"], "ask-debug");
}

/// A run saved before this build, at red again (red review sent it back), is measured by
/// this build: the red hash it records is this build's way, so a green that changes the
/// production code above the inline tests is not an edit of the tests.
#[test]
fn a_pre_upgrade_run_that_red_measures_again_records_the_current_hash() {
    use std::{path::Path, time::Duration};
    use tamma_workflows::{
        devruns::coding,
        ports::{CommandOutcome, CommandRunner},
    };
    #[derive(Debug)]
    struct Runner;
    impl CommandRunner for Runner {
        fn run(&self, _: &Path, _: &[String], _: Duration) -> CommandOutcome {
            CommandOutcome {
                exit_code: Some(101),
                timed_out: false,
                output_tail:
                    "error[E0425]: cannot find function `cents` in this scope\n --> src/lib.rs:4:18"
                        .into(),
                full_output: None,
                report: None,
            }
        }

        fn is_confined(&self) -> bool {
            true
        }
    }
    let (mut h, repo) = Harness::new().with_git();
    let agent = ScriptedDevAgent::new();
    h.dev_agent = Some(agent.clone());
    h.test_runner = Some(Arc::new(Runner));
    std::fs::create_dir(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/lib.rs"), "pub fn a() -> u8 { 1 }\n").unwrap();
    common::git(&repo, &["add", "src/lib.rs"]);
    common::git(&repo, &["commit", "-qm", "lib"]);
    let wf = h.open();
    let backend = Waiting::new(Kind::Coding);
    wf.set_dev_brain(backend.clone());
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let id = "saved-pre-upgrade";
    let base = common::git(&repo, &["rev-parse", "HEAD"]);
    db.execute("INSERT INTO dev_runs(run_id,kind,workflow_id,engine,work_workflow_id,work_stage,project_id,
        thread_id,wire_thread_id,origin,status,phase,stage,waiting_for,step_seq,bookmark_token,started_at_ms,updated_at_ms)
        VALUES(?1,'coding','desktop-coding','brain','invoice-work','implement','shop','billing','wire','issue','active','step',?2,'step',5,'old-token',0,0)",
        rusqlite::params![id, coding::RED]).unwrap();
    // Saved by the build before this one: red files recorded, no guarded files.
    db.execute("INSERT INTO dev_run_data(run_id,request,worktree,facts) VALUES(?1,'Export in cents',?2,?3)",
        rusqlite::params![id, repo.to_str(), json!({"test_command":["cargo","test"],"baseline":{"passed":true,"total":1,"failed":0},
            "baseline_failing":[],"base_oid":base,"red_files":["src/lib.rs"],"red_tests_sha256":"ab"}).to_string()]).unwrap();
    let design = "Invoice totals use integer cents.";
    db.execute(
        "INSERT INTO dev_run_docs(run_id,stage,step_seq,kind,sha256,byte_len,body,created_at_ms)
        VALUES (?1,?2,1,'plan',?3,?4,?5,0)",
        rusqlite::params![
            id,
            coding::DESIGN,
            tamma_workflows::requirements::stages::sha256_hex(design.as_bytes()),
            design.len(),
            design
        ],
    )
    .unwrap();
    let inline = "pub fn a() -> u8 { 1 }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn cents() { assert_eq!(super::cents(), 1); }\n}\n";
    agent.on_with_files(
        Kind::Coding,
        coding::RED,
        json!({"status":"succeeded","document":"A test."}),
        &[("src/lib.rs", inline)],
    );
    wf.devrun_drive(id).unwrap();
    let facts: String = db
        .query_row(
            "SELECT facts FROM dev_run_data WHERE run_id=?1",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    let facts: serde_json::Value = serde_json::from_str(&facts).unwrap();
    assert_eq!(facts["whole_file_red_hash"], false, "{facts}");
}
