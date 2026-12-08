//! #549: a thread's failure reaches a paired phone as a closed code (`last_error_code`), never
//! as prose, and the code clears when the thread recovers.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{ok, Fx};
use serde_json::{json, Value};
use tamma_providers::driver::{ErrorKind, ProviderError};
use tamma_providers::usage::WindowKind;

fn get(t: &tamma_threads::Threads, id: &str) -> Value {
    ok(t, "thread.get", json!({"thread_id": id}))
}

fn code(t: &tamma_threads::Threads, id: &str) -> Value {
    get(t, id)["thread"]["last_error_code"].clone()
}

fn root(t: &tamma_threads::Threads) -> String {
    ok(
        t,
        "thread.create",
        json!({"title": "Ship payments", "role": "orc", "project_id": "payments"}),
    )["thread_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn child(t: &tamma_threads::Threads, parent: &str, extra: Value) -> String {
    let mut p = json!({"parent_thread_id": parent, "role": "planner", "task": "Plan the API", "one_shot": false});
    if let (Some(p), Value::Object(extra)) = (p.as_object_mut(), extra) {
        p.extend(extra);
    }
    ok(t, "thread.delegate", p)["thread"]["thread_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// A planner child that ran one turn, then a second turn the only account refuses with `err`.
fn refused(fx: &Fx, t: &tamma_threads::Threads, err: ProviderError) -> String {
    let parent = root(t);
    let id = child(t, &parent, json!({}));
    ok(t, "thread.drive", json!({"thread_id": id}));
    assert!(code(t, &id).is_null(), "a fresh thread has no failure code");
    fx.factory.account("claude-work").fail_next_turn(err);
    ok(
        t,
        "thread.queue",
        json!({"thread_id": id, "text": "Add the error cases"}),
    );
    ok(t, "thread.drive", json!({"thread_id": id}));
    id
}

fn tree_node<'a>(tree: &'a Value, id: &str) -> Option<&'a Value> {
    if tree["thread_id"] == id {
        return Some(tree);
    }
    tree["children"]
        .as_array()?
        .iter()
        .find_map(|c| tree_node(c, id))
}

/// The code read through every view a client lists threads by.
fn listed_code(t: &tamma_threads::Threads, id: &str) -> Value {
    let root = get(t, id)["thread"]["root_thread_id"].clone();
    let list = ok(t, "thread.list", json!({}));
    let listed = list["threads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["thread_id"] == id)
        .unwrap()["last_error_code"]
        .clone();
    let tree = ok(t, "thread.tree", json!({"thread_id": root}));
    let node = tree_node(&tree["root"], id).unwrap_or_else(|| panic!("{id} in {tree}"));
    assert_eq!(
        node["last_error_code"], listed,
        "thread.tree agrees with thread.list"
    );
    assert_eq!(code(t, id), listed, "thread.get agrees with thread.list");
    listed
}

fn manual_clock() -> std::sync::Arc<tamma_providers::clock::ManualClock> {
    std::sync::Arc::new(tamma_providers::clock::ManualClock::new(
        i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap(),
    ))
}

#[test]
fn an_account_out_of_usage_is_a_quota_code_and_a_completed_turn_clears_it() {
    use tamma_providers::clock::Clock;
    let clock = manual_clock();
    let fx = Fx::with_clock(clock.clone());
    let t = fx.threads();
    let resets = clock.now_ms() + 300;
    let id = refused(
        &fx,
        &t,
        ProviderError::quota("session", WindowKind::Session, Some(resets)),
    );
    let thread = get(&t, &id)["thread"].clone();
    assert_eq!(thread["work_state"], "idle");
    assert_eq!(listed_code(&t, &id), "PROVIDER.QUOTA.EXHAUSTED");

    // The limit resets: the thread resumes, its queued work completes and the code is gone.
    clock.set(resets);
    fx.hub.recheck_stale();
    let resumed = t
        .resume_waiting(&|accounts| fx.hub.ready_to_resume(accounts))
        .unwrap();
    assert_eq!(resumed, vec![id.clone()]);
    ok(&t, "thread.drive", json!({"thread_id": id}));
    let thread = get(&t, &id)["thread"].clone();
    assert!(thread["last_error"].is_null(), "{thread}");
    assert!(listed_code(&t, &id).is_null(), "{thread}");
}

#[test]
fn a_signed_out_account_is_the_signed_out_code() {
    let fx = Fx::new();
    let t = fx.threads();
    let id = refused(
        &fx,
        &t,
        ProviderError::new(
            ErrorKind::AuthExpired,
            "sign in again: /example/home/.claude",
        ),
    );
    assert_eq!(listed_code(&t, &id), "PROVIDER.ACCOUNT.SIGNED_OUT");
}

#[test]
fn switching_a_stalled_thread_clears_its_code_before_the_next_turn() {
    use tamma_providers::clock::Clock;
    let clock = manual_clock();
    let fx = Fx::with_clock(clock.clone());
    let t = fx.threads();
    let parent = root(&t);
    let id = child(
        &t,
        &parent,
        json!({"role": "implementer", "task": "Build the API"}),
    );
    ok(&t, "thread.drive", json!({"thread_id": id}));
    // Every account the implementer ranks is out; codex-work only briefly.
    let soon = clock.now_ms() + 300;
    for (account, resets) in [
        ("claude-work", 4_102_444_800_000),
        ("claude-personal", 4_102_444_800_000),
        ("codex-work", soon),
    ] {
        fx.factory
            .account(account)
            .fail_next_turn(ProviderError::quota(
                "session",
                WindowKind::Session,
                Some(resets),
            ));
    }
    ok(
        &t,
        "thread.queue",
        json!({"thread_id": id, "text": "Add the error cases"}),
    );
    ok(&t, "thread.drive", json!({"thread_id": id}));
    let thread = get(&t, &id)["thread"].clone();
    assert_eq!(thread["work_state"], "idle", "{thread}");
    assert_eq!(listed_code(&t, &id), "PROVIDER.QUOTA.EXHAUSTED");

    // codex-work is back; the person switches the thread to it by hand. The wait, and its
    // code, are over before any turn runs.
    clock.set(soon);
    fx.hub.recheck_stale();
    let switched = t
        .call(
            "thread.switch_provider",
            "test",
            json!({"thread_id": id, "instance_id": "codex-work"}),
        )
        .map(|v| v["provider_instance_id"].clone());
    assert_eq!(switched.ok(), Some(json!("codex-work")));
    let thread = get(&t, &id)["thread"].clone();
    assert!(thread["last_error"].is_null(), "{thread}");
    assert!(thread["last_error_code"].is_null(), "{thread}");
}

#[test]
fn a_turn_that_may_have_changed_the_workspace_fails_with_the_reconcile_code() {
    let fx = Fx::new();
    let t = fx.threads();
    let id = refused(
        &fx,
        &t,
        ProviderError::new(ErrorKind::Unavailable, "socket closed at /tmp/x.sock").uncertain(),
    );
    assert_eq!(get(&t, &id)["thread"]["work_state"], "failed");
    assert_eq!(listed_code(&t, &id), "THREAD.RECONCILE_REQUIRED");
}

#[test]
fn a_full_disk_is_the_disk_full_code_and_names_itself() {
    let fx = Fx::new();
    let t = fx.threads();
    let id = refused(
        &fx,
        &t,
        ProviderError::new(ErrorKind::DiskFull, "No space left on device (os error 28)"),
    );
    assert_eq!(listed_code(&t, &id), "DISK.FULL");
    let thread = get(&t, &id)["thread"].clone();
    assert_eq!(thread["last_error"], "suspended: disk_full", "{thread}");
}

#[test]
fn a_full_disk_after_tools_ran_is_still_the_disk_full_code() {
    let fx = Fx::new();
    let t = fx.threads();
    // The tool may have changed the workspace before the disk filled up: the reconcile flag is
    // set, but the reason it stopped is the full disk.
    let id = refused(
        &fx,
        &t,
        ProviderError::new(ErrorKind::DiskFull, "No space left on device").uncertain(),
    );
    let thread = get(&t, &id)["thread"].clone();
    assert_eq!(thread["work_state"], "failed");
    assert_eq!(listed_code(&t, &id), "DISK.FULL");
    let said = thread["last_error"].as_str().unwrap();
    assert!(
        said.contains("disk is full") && said.contains("inspect its state"),
        "{said}"
    );
}

#[test]
fn an_unnamed_provider_failure_is_a_generic_suspension_with_no_text() {
    let fx = Fx::new();
    let t = fx.threads();
    let id = refused(
        &fx,
        &t,
        ProviderError::new(ErrorKind::Unknown, "boom in /example/home/repo/src/lib.rs"),
    );
    let code = listed_code(&t, &id);
    assert_eq!(code, "THREAD.SUSPENDED");
}

#[test]
fn a_rejected_review_is_its_own_code() {
    let fx = Fx::new();
    let t = fx.threads();
    let parent = root(&t);
    let id = child(
        &t,
        &parent,
        json!({"role": "architect", "task": "Draft the ADR", "requires_approval": true, "one_shot": true}),
    );
    ok(&t, "thread.drive", json!({"thread_id": id}));
    assert_eq!(get(&t, &id)["thread"]["work_state"], "waiting_for_approval");
    assert!(code(&t, &id).is_null());
    ok(
        &t,
        "thread.respond",
        json!({"thread_id": id, "decision": "reject"}),
    );
    assert_eq!(get(&t, &id)["thread"]["work_state"], "failed");
    assert_eq!(listed_code(&t, &id), "THREAD.REVIEW_REJECTED");
}

#[test]
fn a_used_up_turn_budget_is_its_own_code() {
    let fx = Fx::new();
    let t = fx.threads();
    let parent = root(&t);
    let id = child(&t, &parent, json!({}));
    ok(&t, "thread.drive", json!({"thread_id": id}));
    ok(
        &t,
        "config.set_local",
        json!({"scope": "runtime", "path": "roles.planner.max_turns", "value": 1}),
    );
    ok(
        &t,
        "thread.queue",
        json!({"thread_id": id, "text": "One more"}),
    );
    ok(&t, "thread.drive", json!({"thread_id": id}));
    let thread = get(&t, &id)["thread"].clone();
    assert_eq!(thread["work_state"], "failed", "{thread}");
    assert_eq!(listed_code(&t, &id), "THREAD.TURN_BUDGET_EXHAUSTED");
}

#[test]
fn work_nobody_ranked_accounts_for_is_the_ranking_code() {
    let fx = Fx::new();
    let t = fx.threads();
    let parent = root(&t);
    let id = child(
        &t,
        &parent,
        json!({"role": "implementer", "task": "Build the API"}),
    );
    for chain in ["review", "impl"] {
        fx.hub
            .remove_chain(serde_json::from_value(json!({"chain_id": chain})).unwrap())
            .unwrap();
    }
    let _ = t.call("thread.drive", "test", json!({"thread_id": id}));
    assert_eq!(listed_code(&t, &id), "ROLES.NEEDS_RANKING");
}

#[test]
fn without_a_provider_hub_the_code_says_no_provider_is_set_up() {
    let fx = Fx::new();
    let mut cfg = fx.config();
    cfg.providers = std::sync::Arc::new(tamma_threads::NoProviders);
    let t = tamma_threads::Threads::open(cfg, fx.sink()).unwrap();
    let parent = root(&t);
    ok(
        &t,
        "thread.queue",
        json!({"thread_id": parent, "text": "Start"}),
    );
    let _ = t.call("thread.drive", "test", json!({"thread_id": parent}));
    let thread = get(&t, &parent)["thread"].clone();
    assert_eq!(thread["work_state"], "failed", "{thread}");
    assert_eq!(listed_code(&t, &parent), "PROVIDER.NOT_CONFIGURED");
}

#[test]
fn a_rule_tightened_while_waiting_is_the_resume_blocked_code() {
    let clock = manual_clock();
    let fx = Fx::with_clock(clock.clone());
    let t = fx.threads();
    let resets = {
        use tamma_providers::clock::Clock;
        clock.now_ms() + 300
    };
    let id = refused(
        &fx,
        &t,
        ProviderError::quota("session", WindowKind::Session, Some(resets)),
    );
    assert_eq!(code(&t, &id), "PROVIDER.QUOTA.EXHAUSTED");
    ok(
        &t,
        "config.set_local",
        json!({"scope": "runtime", "path": "governance.denied_actions", "value": ["agent-action:delegate.planner"]}),
    );
    clock.advance(400);
    fx.hub.recheck_stale();
    let resumed = t
        .resume_waiting(&|accounts| fx.hub.ready_to_resume(accounts))
        .unwrap();
    assert!(resumed.is_empty());
    assert_eq!(listed_code(&t, &id), "THREAD.RESUME_BLOCKED");

    // A note written before the code existed (a v4 database) gets its code on the next
    // check, without saying the same thing twice.
    let db = rusqlite::Connection::open(fx.home.join("threads/threads.sqlite")).unwrap();
    db.execute(
        "UPDATE threads SET last_error_code = NULL WHERE thread_id = ?1",
        [&id],
    )
    .unwrap();
    drop(db);
    assert!(t
        .resume_waiting(&|accounts| fx.hub.ready_to_resume(accounts))
        .unwrap()
        .is_empty());
    assert_eq!(code(&t, &id), "THREAD.RESUME_BLOCKED");
    assert_eq!(fx.count("THREAD.RESUME.BLOCKED"), 1);
}

#[test]
fn a_database_from_before_the_code_migrates_and_reads_no_code() {
    let fx = Fx::new();
    let id;
    {
        let t = fx.threads();
        id = refused(
            &fx,
            &t,
            ProviderError::quota("session", WindowKind::Session, Some(4_102_444_800_000)),
        );
    }
    let path = fx.home.join("threads/threads.sqlite");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "ALTER TABLE threads DROP COLUMN last_error_code;
         UPDATE meta SET value='4' WHERE key='schema_version';",
    )
    .unwrap();
    drop(db);

    let t = fx.threads();
    let thread = get(&t, &id)["thread"].clone();
    assert_eq!(
        thread["last_error"],
        "suspended: all_candidates_unavailable"
    );
    assert!(thread["last_error_code"].is_null(), "{thread}");
    drop(t);
    let db = rusqlite::Connection::open(&path).unwrap();
    let has: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('threads') WHERE name = 'last_error_code')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(has);
    let version: String = db
        .query_row(
            "SELECT value FROM meta WHERE key='schema_version'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(version, tamma_threads::db::SCHEMA_VERSION.to_string());
    drop(db);
    // Opening again (already migrated) is a no-op, not a second ALTER.
    drop(fx.threads());
    // A stray value outside the closed set (a hand edit, a newer build) is never read back.
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute(
        "UPDATE threads SET last_error_code = 'auth failed for /example/home' WHERE thread_id = ?1",
        [&id],
    )
    .unwrap();
    drop(db);
    let t = fx.threads();
    assert!(code(&t, &id).is_null());
}
