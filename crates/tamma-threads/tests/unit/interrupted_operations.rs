#![allow(clippy::unwrap_used)]

use super::*;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};

fn interrupt<T>(lock: &Mutex<T>) {
    let stopped = catch_unwind(AssertUnwindSafe(|| {
        let _guard = lock.lock().unwrap();
        panic!("interrupted while holding the lock");
    }));
    assert!(stopped.is_err());
}

/// Seeds the downloaded store prompts with a sample `tester/write-tests` (and the tester's
/// `_system`), as a device that has been online once holds them.
fn seed_tester_prompts(threads: &Threads) {
    use tamma_workflows::flow_store::{LoadedPrompts, StoredPrompt};
    let mut prompts = std::collections::BTreeMap::new();
    for (action, raw) in [
        ("_system", "---\nversion: 1\n---\nYou are the {{role}}.\n"),
        ("write-tests", "---\nversion: 1\n---\nWrite sample tests.\n"),
    ] {
        let key = format!("tester/{action}");
        prompts.insert(
            key.clone(),
            StoredPrompt {
                key,
                role: "tester".to_owned(),
                action: action.to_owned(),
                sha256: crate::config::sha256_hex(raw.as_bytes()),
                version: Some(1),
                variables: Vec::new(),
                raw: raw.to_owned(),
            },
        );
    }
    threads.set_store_prompts(LoadedPrompts {
        prompts,
        downloading: Default::default(),
        no_index: false,
        seq: Some(1),
        listed: 0,
        refused: Default::default(),
        store_off: false,
    });
}

#[test]
fn interrupted_transaction_rolls_back_and_the_next_writer_commits() {
    let dir = tempfile::tempdir().unwrap();
    let threads =
        Threads::open(ThreadsConfig::new(dir.path().into()), Arc::new(|_| Ok(()))).unwrap();
    let record = |tx: &Transaction<'_>, name: &str| {
        receipt_store(
            tx,
            "scope",
            name,
            &digest(&json!(name)),
            &json!({"saved":name}),
        )
    };
    let stopped = catch_unwind(AssertUnwindSafe(|| {
        threads.tx::<()>(|tx| {
            record(tx, "partial")?;
            panic!("interrupted before commit");
        })
    }));
    assert!(stopped.is_err());
    threads.tx(|tx| record(tx, "complete")).unwrap();
    for (name, saved) in [
        ("partial", None),
        ("complete", Some(json!({"saved":"complete"}))),
    ] {
        let receipt = threads
            .read(|conn| receipt_lookup(conn, "scope", name, &json!(name)))
            .unwrap();
        assert_eq!(receipt.1, saved);
    }
}

#[test]
fn interrupted_delivery_leaves_the_committed_event_ready_to_retry() {
    let dir = tempfile::tempdir().unwrap();
    let first = AtomicBool::new(true);
    let delivered = Arc::new(Mutex::new(Vec::new()));
    let seen = delivered.clone();
    let threads = Threads::open(
        ThreadsConfig::new(dir.path().into()),
        Arc::new(move |e| {
            if first.swap(false, Ordering::SeqCst) {
                panic!("sink interrupted")
            }
            seen.lock().unwrap().push(e.event_type.clone());
            Ok(())
        }),
    )
    .unwrap();
    let stopped = catch_unwind(AssertUnwindSafe(|| {
        threads.tx(|tx| crate::events::ev("THREAD.CREATED", json!({})).emit(tx))
    }));
    assert!(stopped.is_err());
    assert_eq!(threads.outbox_pending().unwrap(), 1);
    threads.flush();
    threads.flush();
    assert_eq!(threads.outbox_pending().unwrap(), 0);
    assert_eq!(*delivered.lock().unwrap(), ["THREAD.CREATED"]);
}

#[test]
fn interrupted_configuration_still_routes_work_and_attributes_actions() {
    let dir = tempfile::tempdir().unwrap();
    let threads =
        Threads::open(ThreadsConfig::new(dir.path().into()), Arc::new(|_| Ok(()))).unwrap();
    interrupt(&threads.local_device);
    threads.set_local_device(Arc::new(|| Some("desktop".into())));
    assert_eq!(threads.device_of("local").as_deref(), Some("desktop"));
    assert_eq!(threads.device_of("device:phone").as_deref(), Some("phone"));
    interrupt(&threads.kicker);
    let (send, receive) = std::sync::mpsc::channel();
    threads.set_kicker(Arc::new(move |id| send.send(id).unwrap()));
    threads.kick("queued-thread");
    assert_eq!(receive.try_recv().unwrap(), "queued-thread");
    let faults = threads.faults();
    interrupt(&faults.armed);
    faults.arm("delivery", 2);
    assert!(!faults.hit("unrelated"));
    assert!(faults.hit("delivery"));
    assert!(faults.hit("delivery"));
    assert!(!faults.hit("delivery"));
}

#[test]
fn a_retry_after_an_interrupted_configuration_edit_publishes_the_saved_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = ThreadsConfig::new(dir.path().join("threads"));
    config.global_dir = Some(dir.path().into());
    let threads = Threads::open(config, Arc::new(|_| Ok(()))).unwrap();
    seed_tester_prompts(&threads);
    interrupt(&threads.config_lock);
    let params = json!({"role":"tester","action":"write-tests"});
    let mut edit = params.clone();
    edit["body"] = json!("Review sample results for {{role}}.");
    assert_eq!(threads.config_prompt_set(edit).unwrap()["source"], "user");
    assert!(threads
        .role_prompt(None, "tester", "write-tests")
        .unwrap()
        .contains("Review sample results"));
    assert_eq!(
        threads.config_prompt_reset(params).unwrap()["source"],
        "builtin"
    );
    let config = threads
        .call(
            "config.set_local",
            "test",
            json!({"path":"config.max_depth","value":5,"scope":"runtime"}),
        )
        .unwrap();
    assert!(config["generation"].as_u64().unwrap() > 0);
    let resolved = threads
        .call("config.resolve", "test", json!({"section":"config"}))
        .unwrap();
    assert_eq!(resolved["value"]["max_depth"], 5);
}

#[test]
fn an_idle_thread_can_be_driven_again_after_driver_registry_interruption() {
    let dir = tempfile::tempdir().unwrap();
    let threads =
        Threads::open(ThreadsConfig::new(dir.path().into()), Arc::new(|_| Ok(()))).unwrap();
    let created = threads
        .call(
            "thread.create",
            "test",
            json!({"project_id":"sample","title":"Plan","role":"planner"}),
        )
        .unwrap();
    let id = created["thread_id"].as_str().unwrap();
    interrupt(&threads.driving);
    interrupt(&threads.steer_channels);
    for _ in 0..2 {
        let detail = threads
            .call("thread.drive", "test", json!({"thread_id":id}))
            .unwrap();
        assert_eq!(detail["thread"]["thread_id"], id);
        assert_eq!(detail["thread"]["work_state"], "idle");
    }
}

#[test]
fn user_prompt_edits_without_a_config_root_report_the_missing_folder() {
    let dir = tempfile::tempdir().unwrap();
    let threads =
        Threads::open(ThreadsConfig::new(dir.path().into()), Arc::new(|_| Ok(()))).unwrap();
    seed_tester_prompts(&threads);
    let input = json!({"role":"tester","action":"write-tests","body":"Review samples"});
    let err = threads.config_prompt_set(input).unwrap_err();
    assert!(
        err.message.contains("user config folder"),
        "names the user config folder"
    );
    assert!(!threads
        .role_prompt(None, "tester", "write-tests")
        .unwrap()
        .contains("Review samples"));
}

#[test]
fn retrying_one_outbox_row_preserves_its_delivery_identity_even_if_the_stored_key_is_malformed() {
    let dir = tempfile::tempdir().unwrap();
    let conn = crate::db::open(&dir.path().join("threads.db")).unwrap();
    conn.execute(
        "INSERT INTO event_outbox(event_key,event_type,payload,tags,created_at)
         VALUES ('damaged','THREAD.CREATED','{}','[]',?1)",
        [tamma_core::now_rfc3339()],
    )
    .unwrap();
    let read = || crate::events::pending(&conn, 1).unwrap().pop().unwrap();
    let (first_row, first_event) = read();
    let (next_row, next_event) = read();
    assert_eq!(first_row, next_row);
    assert_eq!(
        first_event.key, next_event.key,
        "redelivery must reuse the store receipt"
    );
}

#[test]
fn a_wait_after_an_interrupted_database_operation_still_reports_the_settled_thread() {
    let dir = tempfile::tempdir().unwrap();
    let threads =
        Threads::open(ThreadsConfig::new(dir.path().into()), Arc::new(|_| Ok(()))).unwrap();
    let thread = threads
        .call(
            "thread.create",
            "test",
            json!({"project_id":"sample", "title":"Draft", "role":"planner"}),
        )
        .unwrap();
    interrupt(&threads.conn);
    let reply = threads
        .call(
            "thread.wait",
            "test",
            json!({"thread_id":thread["thread_id"], "timeout_ms":1000}),
        )
        .unwrap();
    assert_eq!(reply["timed_out"], false);
    assert_eq!(reply["work_state"], "idle");
    assert!(reply["last_attempt"].is_null());
    let pending = threads
        .call(
            "thread.queue",
            "test",
            json!({"thread_id":thread["thread_id"],"text":"Draft a revision"}),
        )
        .unwrap();
    let timed = threads.call("thread.wait","test",json!({
        "thread_id":thread["thread_id"], "after_message_id":pending["message_id"], "timeout_ms":1000
    })).unwrap();
    assert_eq!(timed["timed_out"], true);
    assert_eq!(timed["work_state"], "working");
    assert!(timed["last_attempt"].is_null());
}

#[test]
fn an_expired_turn_cannot_claim_a_pending_steer_after_an_interruption() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = ThreadsConfig::new(dir.path().into());
    cfg.auto_drive = false;
    let threads = Threads::open(cfg, Arc::new(|_| Ok(()))).unwrap();
    let created = threads
        .call(
            "thread.create",
            "test",
            json!({"project_id":"sample", "role":"planner", "title":"Plan"}),
        )
        .unwrap();
    let id = created["thread_id"].as_str().unwrap();
    threads
        .call(
            "thread.queue",
            "test",
            json!({"thread_id":id,"text":"Draft a plan"}),
        )
        .unwrap();
    interrupt(&threads.driving);
    interrupt(&threads.steer_channels);
    let queued = threads
        .call(
            "thread.steer",
            "test",
            json!({"thread_id":id,"text":"Include estimates"}),
        )
        .unwrap();
    let message = queued["message_id"].as_str().unwrap();
    assert_eq!(queued["delivery"], "next_boundary");
    let old = threads.steer_execution(id, "expired-attempt");
    let (ack, result) = std::sync::mpsc::channel();
    threads.steer_channels.lock().unwrap_err().into_inner()[id]
        .send((message.to_owned(), ack))
        .unwrap();
    interrupt(&threads.conn);
    assert!(old.try_steer().is_none());
    assert_eq!(
        result.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Disconnected)
    );
    let page = threads
        .call("thread.messages", "test", json!({"thread_id":id}))
        .unwrap();
    let item = page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["message_id"] == message)
        .unwrap();
    assert_eq!(item["state"], "pending");
    assert_eq!(item["body"], "Include estimates");
}
