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
