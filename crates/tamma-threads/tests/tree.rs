//! D9-1 / D9-2: the durable tree, local delegation, message modes, failover handoff,
//! restart recovery, merge-back, cancellation and review panels — against the real D3 hub
//! (scripted drivers), a real Git workspace and a real `tamma-store`.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{err_code, ok, Fx};
use serde_json::{json, Value};
use std::sync::Arc;
use tamma_providers::clock::{Clock, ManualClock};
use tamma_providers::driver::{ErrorKind, ProviderError};
use tamma_providers::usage::WindowKind;

fn outcome(text: &str) -> tamma_providers::driver::TurnOutcome {
    serde_json::from_value(
        json!({"output": text, "usage": {"input_tokens": 12, "output_tokens": 34}}),
    )
    .unwrap()
}

fn now_ms() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

fn root(fx: &Fx, t: &tamma_threads::Threads, with_repo: bool) -> String {
    let mut p = json!({"title": "Ship payments", "role": "orc", "project_id": "payments"});
    if with_repo {
        p["repo_path"] = json!(fx.repo_str());
    }
    let v = ok(t, "thread.create", p);
    assert_eq!(v["role_id"], "orchestrator", "legacy alias `orc` resolves");
    v["thread_id"].as_str().unwrap().to_owned()
}

fn get(t: &tamma_threads::Threads, id: &str) -> Value {
    ok(t, "thread.get", json!({"thread_id": id}))
}

fn state(t: &tamma_threads::Threads, id: &str) -> String {
    get(t, id)["thread"]["work_state"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn worktree_child_runs_merges_back_and_cancel_preserves_dirty_edits() {
    let fx = Fx::new();
    let t = fx.threads();
    // A parent that works in the person's own checkout (a root thread otherwise gets its own
    // worktree).
    let parent = ok(
        &t,
        "thread.create",
        json!({"title": "Ship payments", "role": "orc", "project_id": "payments", "repo_path": fx.repo_str(), "workspace_mode": "shared"}),
    )["thread_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let d = ok(
        &t,
        "thread.delegate",
        json!({"parent_thread_id": parent, "role": "developer", "task": "Implement the ledger", "isolation": "worktree"}),
    );
    assert_eq!(d["launch"], "local");
    let child = d["thread"]["thread_id"].as_str().unwrap().to_owned();
    assert_eq!(d["thread"]["role_id"], "implementer");
    assert_eq!(d["thread"]["workspace_state"], "ready");
    let wt = std::path::PathBuf::from(d["thread"]["worktree_path"].as_str().unwrap());
    assert!(wt.join("README.md").exists());
    assert_eq!(state(&t, &parent), "waiting_for_children");

    fx.factory.account("claude-work").next_turn(outcome(
        r#"Done. {"documents": [{"type": "plan", "document_id":"ledger-plan", "title": "Ledger plan", "body": {"points": 3}}]}"#,
    ));
    ok(&t, "thread.drive", json!({"thread_id": child}));
    assert_eq!(state(&t, &child), "completed");
    // The durable notice woke the parent; with no children left it settled back to idle.
    assert_eq!(state(&t, &parent), "idle");
    let pd = get(&t, &parent);
    assert!(pd["notices"]
        .as_array()
        .unwrap()
        .iter()
        .all(|n| n["consumed_at"].is_string()));
    assert_eq!(
        pd["thread"]["turns"], 0,
        "a child completing costs the parent no turns"
    );

    std::fs::write(wt.join("ledger.rs"), "pub fn post() {}\n").unwrap();
    let m = ok(&t, "thread.merge_back", json!({"thread_id": child}));
    assert_eq!(m["replayed"], false);
    assert_eq!(m["documents"].as_array().unwrap().len(), 1);
    assert_eq!(m["documents"][0]["type"], "plan");
    assert_eq!(m["documents"][0]["ref"], "ledger-plan");
    assert!(m["diff"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f == "ledger.rs"));
    // The parent is the person's own checkout on that branch: it is never written.
    assert_eq!(m["diff"]["landing"], "ready_to_merge", "{m}");
    assert!(m["diff"]["message"]
        .as_str()
        .unwrap()
        .starts_with("Your work is on branch tamma/"));
    assert!(!fx.repo.join("ledger.rs").exists());
    let again = ok(&t, "thread.merge_back", json!({"thread_id": child}));
    assert_eq!(again["replayed"], true);
    assert_eq!(again["transfer_id"], m["transfer_id"]);
    let ctx = get(&t, &parent)["context"].clone();
    assert_eq!(
        ctx.as_array()
            .unwrap()
            .iter()
            .filter(|c| c["kind"] == "merge_back")
            .count(),
        1
    );

    // A second worktree child with uncommitted edits: cancel fences it and preserves the edits.
    let d2 = ok(
        &t,
        "thread.delegate",
        json!({"parent_thread_id": parent, "role": "implementer", "task": "Refactor", "isolation": "worktree"}),
    );
    let child2 = d2["thread"]["thread_id"].as_str().unwrap().to_owned();
    let wt2 = std::path::PathBuf::from(d2["thread"]["worktree_path"].as_str().unwrap());
    std::fs::write(wt2.join("wip.txt"), "unsaved work\n").unwrap();
    let c = ok(
        &t,
        "thread.cancel",
        json!({"thread_id": child2, "reason": "superseded"}),
    );
    assert_eq!(c["outcomes"][0]["outcome"], "preserved_dirty");
    assert!(
        wt2.join("wip.txt").exists(),
        "dirty edits survive cancellation"
    );
    assert_eq!(state(&t, &child2), "cancelled");
    assert_eq!(
        err_code(
            &t,
            "thread.queue",
            json!({"thread_id": child2, "text": "more"})
        ),
        "THREAD.CANCEL_FENCED"
    );
    // Driving a fenced thread never reaches a provider.
    let before = fx.factory.account("claude-work").requests().len();
    ok(&t, "thread.drive", json!({"thread_id": child2}));
    assert_eq!(fx.factory.account("claude-work").requests().len(), before);
    assert!(
        fx.rejected().is_empty(),
        "store rejected: {:?}",
        fx.rejected()
    );
}

/// A repository nested in the checkout that can't be checked safely (here a partial clone) may
/// hold edits: cancelling keeps the checkout. The reply says which repository it was, the record does not.
#[test]
fn cancel_keeps_a_checkout_with_an_unverifiable_nested_repository_and_names_it() {
    let fx = Fx::new();
    let t = fx.threads();
    let parent = root(&fx, &t, true);
    let d = ok(
        &t,
        "thread.delegate",
        json!({"parent_thread_id": parent, "role": "implementer", "task": "Vendor it", "isolation": "worktree"}),
    );
    let child = d["thread"]["thread_id"].as_str().unwrap();
    let wt = std::path::PathBuf::from(d["thread"]["worktree_path"].as_str().unwrap());
    let git = |dir: &std::path::Path, args: &[&str]| {
        let identity = ["-c", "user.name=T", "-c", "user.email=t@example.invalid"];
        common::git(dir, &[&identity, args].concat())
    };
    let nested = wt.join("vendored");
    std::fs::create_dir(&nested).unwrap();
    git(&nested, &["init", "-q"]);
    git(&nested, &["commit", "-q", "--allow-empty", "-m", "n"]);
    git(&wt, &["add", "vendored"]);
    git(&wt, &["commit", "-q", "--no-verify", "-m", "vendor"]);
    git(&nested, &["config", "remote.origin.promisor", "true"]);

    let c = ok(&t, "thread.cancel", json!({"thread_id": child}));
    let outcome = &c["outcomes"][0];
    assert_eq!(outcome["outcome"], "preserved_dirty", "{c}");
    let reason = outcome["detail"]["reason"].as_str().unwrap();
    assert!(reason.contains("a repository nested"), "{reason}");
    assert!(!reason.contains("vendored"), "{reason}");
    assert_eq!(outcome["detail"][tamma_threads::NESTED], "\"vendored\"");
    // What is stored reaches models (`tamma_thread_read`): no name there.
    let stored = get(&t, child)["cleanup"].clone();
    assert_eq!(stored[0]["detail"]["reason"], reason);
    assert!(!stored.to_string().contains("vendored"), "{stored}");
    assert!(nested.join(".git").exists());
}

/// A `scratch` thread names no project folder, but it is a conversation, not an advisory turn:
/// it works in a folder of its own, `<threads root>/scratch/<thread>` (`0700`), the same one
/// every turn, so its second turn resumes the first one's session there. The folder stays when
/// the thread completes (a cancel of a finished thread does nothing).
#[test]
fn a_scratch_thread_resumes_in_its_own_folder() {
    let fx = Fx::new();
    let t = fx.threads();
    let parent = root(&fx, &t, false);
    let d = ok(
        &t,
        "thread.delegate",
        json!({"parent_thread_id": parent, "role": "planner", "task": "Plan the migration"}),
    );
    let child = d["thread"]["thread_id"].as_str().unwrap().to_owned();
    assert_eq!(d["thread"]["workspace_mode"], "scratch");
    ok(
        &t,
        "thread.queue",
        json!({"thread_id": child, "text": "Then estimate effort"}),
    );
    ok(&t, "thread.drive", json!({"thread_id": child}));

    let account = fx.factory.account("claude-work");
    let reqs = account.requests();
    assert_eq!(reqs.len(), 2, "brief then the queued follow-up");
    let folder =
        tamma_core::paths::canonicalize(fx.home.join("threads").join("scratch").join(&child))
            .expect("the thread's own folder is there");
    assert_eq!(
        account.cwd_seen(),
        vec![Some(folder.clone()), Some(folder.clone())],
        "both turns run in the thread's own folder"
    );
    assert_eq!(
        reqs[0].native_thread_id, None,
        "the first turn starts a session"
    );
    assert!(
        reqs[1].native_thread_id.is_some(),
        "the second turn resumes the first one's session"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&folder).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
    assert_eq!(state(&t, &child), "completed");
    assert!(folder.is_dir());
}

/// Cancelling a `scratch` thread that is still working removes its folder (`cleanup_workspace`):
/// here it is stopped between its first turn, which made the folder, and its second.
#[test]
fn cancelling_a_working_scratch_thread_removes_its_folder() {
    let fx = Fx::new();
    let t = fx.threads();
    let parent = root(&fx, &t, false);
    let d = ok(
        &t,
        "thread.delegate",
        json!({"parent_thread_id": parent, "role": "planner", "task": "Plan the migration"}),
    );
    let child = d["thread"]["thread_id"].as_str().unwrap().to_owned();
    assert_eq!(d["thread"]["workspace_mode"], "scratch");
    ok(
        &t,
        "thread.queue",
        json!({"thread_id": child, "text": "Then estimate effort"}),
    );
    let folder = fx.home.join("threads").join("scratch").join(&child);
    // Each attempt reads agent messaging before it commits. Once the first turn has made the
    // folder, the next attempt stops after it commits and before its turn, as at a crash.
    let (faults, seen, armed) = (
        fx.faults.clone(),
        folder.clone(),
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    );
    fx.faults.on(
        "messaging.after_read",
        std::sync::Arc::new(move || {
            if seen.is_dir() && !armed.swap(true, std::sync::atomic::Ordering::SeqCst) {
                faults.arm("drive.before_turn", 1);
            }
        }),
    );
    ok(&t, "thread.drive", json!({"thread_id": child}));
    assert_eq!(fx.factory.account("claude-work").requests().len(), 1);
    assert_eq!(state(&t, &child), "working");
    assert!(folder.is_dir(), "the first turn made the thread's folder");

    let c = ok(&t, "thread.cancel", json!({"thread_id": child}));
    assert_eq!(
        c["outcomes"][0]["outcome"], "removed",
        "outcome {}",
        c["outcomes"][0]["outcome"]
    );
    assert!(!folder.exists(), "cancelling the thread removes its folder");
}

/// A `scratch` thread whose folder cannot be made (here `scratch` is a link out of the threads
/// folder) does not run the turn anywhere else: the thread fails with
/// `THREAD.WORKSPACE_UNAVAILABLE`, no account is asked, and nothing is made behind the link.
#[cfg(unix)]
#[test]
fn a_scratch_thread_whose_folder_cannot_be_made_runs_no_turn() {
    let fx = Fx::new();
    let t = fx.threads();
    let elsewhere = fx.base.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, fx.home.join("threads").join("scratch")).unwrap();
    let parent = root(&fx, &t, false);
    let d = ok(
        &t,
        "thread.delegate",
        json!({"parent_thread_id": parent, "role": "planner", "task": "Plan the migration"}),
    );
    let child = d["thread"]["thread_id"].as_str().unwrap().to_owned();
    assert_eq!(d["thread"]["workspace_mode"], "scratch");
    ok(&t, "thread.drive", json!({"thread_id": child}));

    assert!(
        fx.factory.account("claude-work").requests().is_empty(),
        "no turn ran"
    );
    let got = get(&t, &child);
    assert_eq!(
        got["thread"]["work_state"], "failed",
        "state {}",
        got["thread"]["work_state"]
    );
    assert_eq!(
        got["thread"]["last_error_code"], "THREAD.WORKSPACE_UNAVAILABLE",
        "code {}",
        got["thread"]["last_error_code"]
    );
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
}

#[test]
fn steer_mirrors_silently_and_queue_is_durable_fifo() {
    let fx = Fx::new();
    let t = fx.threads();
    let parent = root(&fx, &t, false);
    let d = ok(
        &t,
        "thread.delegate",
        json!({"parent_thread_id": parent, "role": "planner", "task": "Plan the migration"}),
    );
    let child = d["thread"]["thread_id"].as_str().unwrap().to_owned();
    assert_eq!(d["thread"]["workspace_mode"], "scratch");

    let s = ok(
        &t,
        "thread.steer",
        json!({"thread_id": child, "text": "Prioritise the rollback path"}),
    );
    assert_eq!(s["delivery"], "next_boundary");
    assert_eq!(s["mirrored_to_parent"], true);
    assert_eq!(s["parent_turns"], 0);
    assert_eq!(s["parent_tokens"], 0);
    let q = ok(
        &t,
        "thread.queue",
        json!({"thread_id": child, "text": "Then estimate effort"}),
    );
    assert_eq!(q["ahead"], 1);
    let auto = ok(
        &t,
        "thread.send",
        json!({"thread_id": child, "text": "Keep it short", "mode": "auto"}),
    );
    assert_eq!(auto["mode"], "steer", "auto on a working thread steers");

    ok(&t, "thread.drive", json!({"thread_id": child}));
    let reqs = fx.factory.account("claude-work").requests();
    assert_eq!(reqs.len(), 2, "brief then the queued follow-up");
    assert!(reqs[0].input.contains("Plan the migration"));
    assert!(reqs[0]
        .input
        .contains("[steer] Prioritise the rollback path"));
    assert!(reqs[0].input.contains("[steer] Keep it short"));
    assert!(reqs[1].input.contains("Then estimate effort"));
    assert_eq!(state(&t, &child), "completed");

    // The parent saw the intervention in its context but spent nothing on it.
    let pd = get(&t, &parent);
    assert_eq!(pd["thread"]["turns"], 0);
    assert_eq!(pd["thread"]["tokens"], 0);
    let mirrors: Vec<&Value> = pd["context"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["kind"] == "steer_mirror")
        .collect();
    assert_eq!(mirrors.len(), 2);
    assert_eq!(fx.count("SUBTHREAD.STEER.SUBMITTED"), 2);
    assert_eq!(fx.count("THREAD.INTERVENTION.MIRRORED"), 2);
    assert_eq!(fx.count("SUBTHREAD.STEER.REPLIED"), 2);
    {
        let seen = fx.seen.lock().unwrap();
        for e in seen
            .events
            .iter()
            .filter(|e| e.event_type == "SUBTHREAD.STEER.SUBMITTED")
        {
            assert_eq!(e.payload["orcTokens"], 0);
            assert_eq!(e.payload["mentionsOrc"], false);
        }
    }
    assert_eq!(
        err_code(
            &t,
            "thread.steer",
            json!({"thread_id": parent, "text": "x"})
        ),
        "THREAD.STEER_UNSUPPORTED",
        "steer needs a running turn"
    );
    assert!(
        fx.rejected().is_empty(),
        "store rejected: {:?}",
        fx.rejected()
    );
}

#[test]
fn quota_failover_switches_accounts_with_an_inspectable_handoff() {
    let fx = Fx::new();
    let t = fx.threads();
    let parent = root(&fx, &t, false);
    let d = ok(
        &t,
        "thread.delegate",
        json!({"parent_thread_id": parent, "role": "implementer", "task": "Build the API", "one_shot": false}),
    );
    let child = d["thread"]["thread_id"].as_str().unwrap().to_owned();
    ok(&t, "thread.drive", json!({"thread_id": child}));
    assert_eq!(
        get(&t, &child)["thread"]["provider_instance_id"],
        "claude-work"
    );
    assert_eq!(state(&t, &child), "idle");

    fx.factory
        .account("claude-work")
        .fail_next_turn(ProviderError::quota(
            "weekly",
            WindowKind::Weekly,
            Some(now_ms() + 86_400_000),
        ));
    ok(
        &t,
        "thread.queue",
        json!({"thread_id": child, "text": "Add pagination"}),
    );
    ok(&t, "thread.drive", json!({"thread_id": child}));
    let g = get(&t, &child);
    let fallback = g["thread"]["provider_instance_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(
        fallback, "claude-work",
        "failed over to another chain account"
    );
    let last = g["attempts"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["state"], "completed");
    assert_eq!(last["switched_from"], "claude-work");
    assert!(
        last["handoff"]["strategy"].is_string(),
        "handoff is inspectable"
    );
    assert!(
        last["handoff"].get("target_native_thread_id").is_none(),
        "native ids stay private"
    );
    assert_eq!(fx.count("THREAD.PROVIDER.SWITCHED"), 1);
    let ctx = get(&t, &parent)["context"].clone();
    assert!(ctx
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["payload"]["kind"] == "provider_switched"));

    // Interrupt: seals nothing running here, bumps the generation and queues at the head.
    let gen = g["thread"]["generation"].as_i64().unwrap();
    let i = ok(
        &t,
        "thread.interrupt",
        json!({"thread_id": child, "text": "Stop and write tests instead"}),
    );
    assert_eq!(i["generation"].as_i64().unwrap(), gen + 1);
    ok(&t, "thread.drive", json!({"thread_id": child}));
    let served = get(&t, &child)["thread"]["provider_instance_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let reqs = fx.factory.account(&served).requests();
    assert!(
        reqs.last().unwrap().input.contains("write tests instead"),
        "the revised instruction runs next"
    );

    // Explicit manual switch through hub admission.
    let target = if fallback == "codex-work" {
        "claude-personal"
    } else {
        "codex-work"
    };
    let sw = ok(
        &t,
        "thread.switch_provider",
        json!({"thread_id": child, "instance_id": target}),
    );
    assert_eq!(sw["provider_instance_id"], target);
    assert_eq!(fx.count("THREAD.PROVIDER.SWITCHED"), 2);
    assert!(
        fx.rejected().is_empty(),
        "store rejected: {:?}",
        fx.rejected()
    );
}

#[test]
fn a_live_switch_lasts_one_turn_then_the_ranking_decides_again() {
    let fx = Fx::new();
    let t = fx.threads();
    let parent = root(&fx, &t, false);
    let d = ok(
        &t,
        "thread.delegate",
        json!({"parent_thread_id": parent, "role": "implementer", "task": "Build the API", "one_shot": false}),
    );
    let child = d["thread"]["thread_id"].as_str().unwrap().to_owned();
    ok(&t, "thread.drive", json!({"thread_id": child}));
    let served = |t: &tamma_threads::Threads| {
        get(t, &child)["thread"]["provider_instance_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(served(&t), "claude-work", "the ranking's first account");

    // An account outside the role's ranking is refused.
    assert_eq!(
        err_code(
            &t,
            "thread.switch_provider",
            json!({"thread_id": child, "instance_id": "gemini-work"})
        ),
        "DELEGATION.ADMISSION_DENIED"
    );
    // A ranked account takes the next turn only.
    ok(
        &t,
        "thread.switch_provider",
        json!({"thread_id": child, "instance_id": "codex-work"}),
    );
    ok(
        &t,
        "thread.queue",
        json!({"thread_id": child, "text": "Add pagination"}),
    );
    ok(&t, "thread.drive", json!({"thread_id": child}));
    assert_eq!(served(&t), "codex-work", "the switch applies to one turn");
    assert!(
        get(&t, &child)["thread"]["target_instance_id"].is_null(),
        "never a lasting pin"
    );
    ok(
        &t,
        "thread.queue",
        json!({"thread_id": child, "text": "Add tests"}),
    );
    ok(&t, "thread.drive", json!({"thread_id": child}));
    assert_eq!(served(&t), "claude-work", "back to the role's ranking");
    assert!(
        fx.rejected().is_empty(),
        "store rejected: {:?}",
        fx.rejected()
    );
}

#[test]
fn panels_and_turns_without_a_ranking_ask_instead_of_choosing() {
    let fx = Fx::new();
    let t = fx.threads();
    let parent = root(&fx, &t, false);
    // Delegated while developer work was still ranked.
    let d = ok(
        &t,
        "thread.delegate",
        json!({"parent_thread_id": parent, "role": "implementer", "task": "Build the API"}),
    );
    for chain in ["review", "impl"] {
        fx.hub
            .remove_chain(serde_json::from_value(json!({"chain_id": chain})).unwrap())
            .unwrap();
    }
    // A panel needs the reviewer ranking: no account is chosen on the person's behalf.
    assert_eq!(
        err_code(
            &t,
            "thread.panel",
            json!({"parent_thread_id": parent, "subject": "PR #12 ledger", "members": 2})
        ),
        "ROLES.NEEDS_RANKING"
    );
    // A new child for unranked work is refused at once…
    assert_eq!(
        err_code(
            &t,
            "thread.delegate",
            json!({"parent_thread_id": parent, "role": "implementer", "task": "Build the API"})
        ),
        "ROLES.NEEDS_RANKING"
    );
    // …and one delegated before the ranking was removed never runs on any account.
    let child = d["thread"]["thread_id"].as_str().unwrap().to_owned();
    let _ = t.call("thread.drive", "test", json!({"thread_id": child}));
    for acct in [
        "claude-work",
        "claude-personal",
        "codex-work",
        "gemini-work",
    ] {
        assert_eq!(fx.factory.account(acct).counters().turns, 0, "{acct}");
    }
    let thread = get(&t, &child)["thread"].clone();
    assert!(thread["provider_instance_id"].is_null(), "{thread}");
    assert!(
        thread["last_error"]
            .as_str()
            .is_some_and(|e| e.contains("Settings → AI accounts → Roles")),
        "{thread}"
    );
    // Restarting it, or sending it a message that would start a turn, is refused at once.
    for mode in ["restart", "auto"] {
        assert_eq!(
            err_code(
                &t,
                "thread.send",
                json!({"thread_id": child, "text": "Try again", "mode": mode})
            ),
            "ROLES.NEEDS_RANKING",
            "{mode}"
        );
    }
}

#[test]
fn restart_redelivers_child_wakeups_and_keeps_pending_approvals() {
    let fx = Fx::new();
    let parent;
    let approver;
    let worker;
    {
        let t = fx.threads();
        parent = root(&fx, &t, false);
        approver = ok(
            &t,
            "thread.delegate",
            json!({"parent_thread_id": parent, "role": "architect", "task": "Draft the ADR", "requires_approval": true}),
        )["thread"]["thread_id"]
            .as_str()
            .unwrap()
            .to_owned();
        worker = ok(
            &t,
            "thread.delegate",
            json!({"parent_thread_id": parent, "role": "planner", "task": "Plan sprints"}),
        )["thread"]["thread_id"]
            .as_str()
            .unwrap()
            .to_owned();
        // "Crash" after the child's notice commits but before the parent wake is processed…
        fx.faults.arm("wake.before_process", 1000);
        ok(&t, "thread.drive", json!({"thread_id": approver}));
        assert_eq!(state(&t, &approver), "waiting_for_approval");
        // …and after an attempt intent commits but before its provider turn runs.
        fx.faults.arm("drive.before_turn", 1);
        ok(&t, "thread.drive", json!({"thread_id": worker}));
        assert_eq!(state(&t, &parent), "waiting_for_children");
        assert!(get(&t, &parent)["notices"]
            .as_array()
            .unwrap()
            .iter()
            .all(|n| n["consumed_at"].is_null()));
    }
    fx.faults.arm("wake.before_process", 0);

    let t = fx.threads();
    let r = t.recover().unwrap();
    assert_eq!(r["interrupted_attempts"], 1);
    assert_eq!(r["woken_parents"], 1);
    // The approval survived the restart untouched; the parent saw the notice exactly once.
    let a = get(&t, &approver);
    assert_eq!(a["thread"]["work_state"], "waiting_for_approval");
    assert_eq!(a["approvals"][0]["state"], "pending");
    let pctx = get(&t, &parent)["context"].clone();
    assert_eq!(
        pctx.as_array()
            .unwrap()
            .iter()
            .filter(|c| c["payload"]["kind"] == "approval")
            .count(),
        1
    );
    assert_eq!(
        t.recover().unwrap()["woken_parents"],
        0,
        "wakes are not redelivered twice"
    );

    // The interrupted attempt's message was re-queued; driving completes it.
    ok(&t, "thread.drive", json!({"thread_id": worker}));
    assert_eq!(state(&t, &worker), "completed");
    assert_eq!(state(&t, &parent), "waiting_for_children");

    // Tamma itself (an agent, a schedule) can't answer, even in-process.
    for agent in ["agent:worker", "schedule:nightly", "tamma:jev"] {
        assert!(
            t.call(
                "thread.respond",
                agent,
                json!({"thread_id": approver, "decision": "approve"})
            )
            .is_err(),
            "{agent}"
        );
    }
    assert_eq!(get(&t, &approver)["approvals"][0]["state"], "pending");
    t.set_local_device(std::sync::Arc::new(|| Some("dev-here".to_owned())));
    ok(
        &t,
        "thread.respond",
        json!({"thread_id": approver, "decision": "approve"}),
    );
    assert_eq!(state(&t, &approver), "completed");
    // Who answered, and on which computer, is recorded with the decision.
    let resolved = fx.events_of("THREAD.APPROVAL.RESOLVED");
    let last = resolved.last().unwrap();
    assert_eq!(last["answeredBy"], "person");
    assert_eq!(last["answeredOnDeviceId"], "dev-here");
    assert_eq!(
        err_code(
            &t,
            "thread.respond",
            json!({"thread_id": approver, "decision": "reject"})
        ),
        "THREAD.APPROVAL_NOT_PENDING"
    );
    assert_eq!(
        state(&t, &parent),
        "idle",
        "all children settled → the parent resumes"
    );
    assert!(
        fx.rejected().is_empty(),
        "store rejected: {:?}",
        fx.rejected()
    );
}

#[test]
fn review_panel_spans_distinct_families_and_escalates_when_independence_collapses() {
    let fx = Fx::new();
    let t = fx.threads();
    let parent = root(&fx, &t, false);
    let p = ok(
        &t,
        "thread.panel",
        json!({"parent_thread_id": parent, "subject": "PR #12 ledger", "members": 3}),
    );
    let fams: Vec<&str> = p["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["family"].as_str().unwrap())
        .collect();
    assert_eq!(fams, ["anthropic", "openai", "google"]);
    for acct in ["claude-work", "codex-work", "gemini-work"] {
        fx.factory
            .account(acct)
            .next_turn(outcome(r#"{"verdict": "approve", "findings": []}"#));
    }
    for m in p["members"].as_array().unwrap() {
        ok(&t, "thread.drive", json!({"thread_id": m["thread_id"]}));
    }
    let result = get(&t, &parent)["context"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["kind"] == "panel_result")
        .cloned()
        .unwrap();
    assert_eq!(result["payload"]["result"]["outcome"], "approved");
    assert_eq!(result["payload"]["result"]["independent_families"], 3);

    // Two members; the openai member fails over onto anthropic → no consensus claim.
    let p2 = ok(
        &t,
        "thread.panel",
        json!({"parent_thread_id": parent, "subject": "PR #13 auth"}),
    );
    assert_eq!(p2["members"].as_array().unwrap().len(), 2);
    fx.factory
        .account("codex-work")
        .fail_next_turn(ProviderError::quota(
            "weekly",
            WindowKind::Weekly,
            Some(now_ms() + 86_400_000),
        ));
    for m in p2["members"].as_array().unwrap() {
        ok(&t, "thread.drive", json!({"thread_id": m["thread_id"]}));
    }
    assert_eq!(fx.count("PANEL.INDEPENDENCE.LOST"), 1);
    let results: Vec<Value> = get(&t, &parent)["context"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["kind"] == "panel_result")
        .cloned()
        .collect();
    assert_eq!(results.len(), 2);
    assert_eq!(results[1]["payload"]["result"]["outcome"], "undecidable");
    assert_eq!(results[1]["payload"]["result"]["escalation"], "human");

    // Asking for more independent families than exist fails before anything is created.
    let before = get(&t, &parent)["children"].as_array().unwrap().len();
    let mut cfg_err = t.call(
        "thread.panel",
        "test",
        json!({"parent_thread_id": parent, "subject": "x", "members": 4}),
    );
    assert!(cfg_err.is_err());
    cfg_err = t.call(
        "config.set_local",
        "test",
        json!({"scope": "runtime", "path": "governance.panel.max_members", "value": 4}),
    );
    assert!(cfg_err.is_ok());
    assert_eq!(
        err_code(
            &t,
            "thread.panel",
            json!({"parent_thread_id": parent, "subject": "x", "members": 4})
        ),
        "PANEL.INDEPENDENCE_INSUFFICIENT"
    );
    assert_eq!(
        get(&t, &parent)["children"].as_array().unwrap().len(),
        before
    );
    assert!(
        fx.rejected().is_empty(),
        "store rejected: {:?}",
        fx.rejected()
    );
}

#[test]
fn admission_enforces_depth_scope_autonomy_governance_and_local_launch() {
    let fx = Fx::new();
    let t = fx.threads();
    let parent = root(&fx, &t, false);
    let del = |extra: Value| {
        let mut p = json!({"parent_thread_id": parent, "role": "planner", "task": "t"});
        for (k, v) in extra.as_object().unwrap() {
            p[k] = v.clone();
        }
        p
    };
    assert_eq!(
        err_code(&t, "thread.delegate", del(json!({"runner": "ci"}))),
        "DELEGATION.CI_DISPATCH_FORBIDDEN"
    );
    assert_eq!(
        err_code(&t, "thread.delegate", del(json!({"autonomy": 99}))),
        "THREAD.AUTONOMY_FLOOR"
    );
    assert_eq!(
        err_code(&t, "thread.delegate", del(json!({"project_id": "other"}))),
        "THREAD.SCOPE_MISMATCH"
    );
    // An account named by an older caller is ignored (once with a notice): the role's ranking
    // decides.
    let old_pin = ok(
        &t,
        "thread.delegate",
        del(json!({"role": "implementer", "target_instance_id": "gemini-work"})),
    );
    assert_eq!(old_pin["ignored_pin"], true, "{old_pin}");
    assert!(
        old_pin["notice"]
            .as_str()
            .is_some_and(|n| n.contains("Settings → AI accounts → Roles")),
        "{old_pin}"
    );
    assert!(
        old_pin["thread"]["target_instance_id"].is_null(),
        "{old_pin}"
    );
    assert!(
        old_pin["thread"]["provider_instance_id"].is_null(),
        "{old_pin}"
    );
    let again = ok(
        &t,
        "thread.delegate",
        del(json!({"role": "implementer", "target_instance_id": "codex-work"})),
    );
    assert_eq!(again["ignored_pin"], true);
    assert!(
        again.get("notice").is_none(),
        "the notice is shown once: {again}"
    );
    ok(
        &t,
        "thread.cancel",
        json!({"thread_id": old_pin["thread"]["thread_id"]}),
    );
    ok(
        &t,
        "thread.cancel",
        json!({"thread_id": again["thread"]["thread_id"]}),
    );

    // Live governance: floors are re-resolved at every admission. Governance answers before the
    // ranking check, and a confirmed child starts only on ranked work.
    fx.hub
        .set_chain(
            serde_json::from_value(json!({"chain": {"id": "test", "scope": {"role": "tester"}, "entries": [{"instance_id": "claude-work", "model": "claude-opus-5-5"}]}}))
                .unwrap(),
        )
        .unwrap();
    ok(
        &t,
        "config.set_local",
        json!({"scope": "runtime", "path": "governance.always_escalate", "value": ["agent-action:delegate.tester"]}),
    );
    assert_eq!(
        err_code(&t, "thread.delegate", del(json!({"role": "tester"}))),
        "GOVERNANCE.CONFIRMATION_REQUIRED"
    );
    let confirmed = ok(
        &t,
        "thread.delegate",
        del(json!({"role": "tester", "confirmed": true})),
    );
    assert_eq!(confirmed["admission"]["decision"], "human");
    ok(
        &t,
        "config.set_local",
        json!({"scope": "runtime", "path": "governance.denied_actions", "value": ["agent-action:delegate.security"]}),
    );
    assert_eq!(
        err_code(&t, "thread.delegate", del(json!({"role": "security"}))),
        "GOVERNANCE.DENIED"
    );

    // A child names a role, never an account: its turn runs on the role's ranking.
    let routed = ok(&t, "thread.delegate", del(json!({"role": "implementer"})));
    let id = routed["thread"]["thread_id"].as_str().unwrap().to_owned();
    assert!(routed["thread"]["target_instance_id"].is_null());
    ok(&t, "thread.drive", json!({"thread_id": id}));
    let used = ok(&t, "thread.get", json!({"thread_id": id}));
    assert!(used["thread"]["provider_instance_id"].is_string(), "{used}");

    // Depth.
    ok(
        &t,
        "config.set_local",
        json!({"scope": "runtime", "path": "config.max_depth", "value": 1}),
    );
    let child = ok(&t, "thread.delegate", del(json!({})))["thread"]["thread_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        err_code(
            &t,
            "thread.delegate",
            json!({"parent_thread_id": child, "role": "planner", "task": "t"})
        ),
        "THREAD.DEPTH_EXCEEDED"
    );

    // Fork pins a source point inside the same tree.
    let fork = ok(
        &t,
        "thread.delegate",
        del(json!({"role": "implementer", "fork_from": id})),
    );
    assert_eq!(fork["thread"]["fork_of"], id);
    assert_eq!(fork["thread"]["fork_point"], 1);

    let caps = ok(&t, "thread.capabilities", json!({}));
    assert_eq!(caps["launch"], "local");
    assert_eq!(caps["ci_agent_dispatch"], false);
    assert!(caps["families"].as_array().unwrap().len() >= 3);
    let tree = ok(&t, "thread.tree", json!({"thread_id": child}));
    assert_eq!(tree["root"]["thread_id"], parent);
    assert!(
        fx.rejected().is_empty(),
        "store rejected: {:?}",
        fx.rejected()
    );
}

/// The daemon's 60-second check: fresh readings first, then resume what the hub says can run.
fn limits_tick(fx: &Fx, t: &tamma_threads::Threads) -> Vec<String> {
    fx.hub.recheck_stale();
    t.resume_waiting(&|accounts| fx.hub.ready_to_resume(accounts))
        .unwrap()
}

fn quota_fixture() -> (Fx, Arc<ManualClock>) {
    let clock = Arc::new(ManualClock::new(now_ms()));
    (Fx::with_clock(clock.clone()), clock)
}

/// A planner child (its ranking lists one account) that has run once.
fn planner(fx: &Fx, t: &tamma_threads::Threads) -> String {
    let parent = root(fx, t, false);
    let d = ok(
        t,
        "thread.delegate",
        json!({"parent_thread_id": parent, "role": "planner", "task": "Plan the API", "one_shot": false}),
    );
    let child = d["thread"]["thread_id"].as_str().unwrap().to_owned();
    ok(t, "thread.drive", json!({"thread_id": child}));
    assert_eq!(state(t, &child), "idle");
    child
}

/// Queues work that the only account cannot take: it is out until `resets`.
fn out_until(fx: &Fx, t: &tamma_threads::Threads, child: &str, resets: i64) {
    fx.factory
        .account("claude-work")
        .fail_next_turn(ProviderError::quota(
            "session",
            WindowKind::Session,
            Some(resets),
        ));
    ok(
        t,
        "thread.queue",
        json!({"thread_id": child, "text": "Add the error cases"}),
    );
    ok(t, "thread.drive", json!({"thread_id": child}));
    let g = get(t, child);
    let last = g["attempts"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["state"], "suspended", "{g}");
}

#[test]
fn work_waits_for_the_only_account_and_resumes_when_its_limit_resets() {
    let (fx, clock) = quota_fixture();
    let t = fx.threads();
    let child = planner(&fx, &t);
    let resets = clock.now_ms() + 1_500;
    out_until(&fx, &t, &child, resets);
    assert_eq!(fx.count("THREAD.ATTEMPT.SUSPENDED"), 1);

    // Not before the reset, and never silently: the wait is recorded with its time and the
    // account it waits on.
    assert!(limits_tick(&fx, &t).is_empty());
    let suspended = fx.events_of("THREAD.ATTEMPT.SUSPENDED");
    assert_eq!(suspended[0]["nextEligibleAtMs"], resets);

    // After the reset the thread resumes by itself and the queued work runs.
    clock.set(resets);
    assert_eq!(limits_tick(&fx, &t), vec![child.clone()]);
    ok(&t, "thread.drive", json!({"thread_id": child}));
    let g = get(&t, &child);
    let last = g["attempts"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["state"], "completed", "{g}");
    assert!(limits_tick(&fx, &t).is_empty());
}

#[test]
fn only_waits_on_limits_resume_by_themselves() {
    // Signed out: the wait needs a person, so it never resumes on its own.
    let fx = Fx::new();
    let t = fx.threads();
    let child = planner(&fx, &t);
    fx.factory
        .account("claude-work")
        .fail_next_turn(ProviderError::new(ErrorKind::AuthExpired, "sign in again"));
    ok(
        &t,
        "thread.queue",
        json!({"thread_id": child, "text": "Add the error cases"}),
    );
    ok(&t, "thread.drive", json!({"thread_id": child}));
    let g = get(&t, &child);
    assert_eq!(
        g["attempts"].as_array().unwrap().last().unwrap()["state"],
        "suspended"
    );
    for _ in 0..3 {
        assert!(limits_tick(&fx, &t).is_empty());
    }
    let turns = fx.factory.account("claude-work").counters().turns;

    // Cancelled while waiting on limits: never resumed.
    let (fx, clock) = quota_fixture();
    let t = fx.threads();
    let child = planner(&fx, &t);
    out_until(&fx, &t, &child, clock.now_ms() + 300);
    ok(
        &t,
        "thread.cancel",
        json!({"thread_id": child, "reason": "not needed"}),
    );
    clock.advance(400);
    assert!(limits_tick(&fx, &t).is_empty());
    assert_eq!(fx.factory.account("claude-work").counters().turns, turns);
}

#[test]
fn a_rule_tightened_while_waiting_keeps_the_work_parked_and_says_why_once() {
    let (fx, clock) = quota_fixture();
    let t = fx.threads();
    let child = planner(&fx, &t);
    out_until(&fx, &t, &child, clock.now_ms() + 300);
    ok(
        &t,
        "config.set_local",
        json!({"scope": "runtime", "path": "governance.denied_actions", "value": ["agent-action:delegate.planner"]}),
    );
    clock.advance(400);
    assert!(limits_tick(&fx, &t).is_empty());
    assert!(limits_tick(&fx, &t).is_empty());
    let blocked = fx.events_of("THREAD.RESUME.BLOCKED");
    assert_eq!(blocked.len(), 1, "said once");
    assert_eq!(blocked[0]["reason"], "the rules no longer allow this work");
    assert_eq!(
        get(&t, &child)["thread"]["last_error"],
        "waiting: the rules no longer allow this work"
    );
}

#[test]
fn try_again_picks_the_oldest_thread_waiting_on_the_account_and_shows_only_limit_waits() {
    let fx = Fx::new();
    let t = fx.threads();
    let first = planner(&fx, &t);
    out_until(&fx, &t, &first, now_ms() + 3_600_000);
    std::thread::sleep(std::time::Duration::from_millis(20));
    let second = planner(&fx, &t);
    out_until(&fx, &t, &second, now_ms() + 3_600_000);

    // Each thread names the accounts it waits on (its own, not every account).
    let list = ok(&t, "thread.list", json!({}));
    let waiting = |id: &str| {
        list["threads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["thread_id"] == id)
            .unwrap()["waiting_on"]
            .clone()
    };
    assert_eq!(waiting(&first), json!(["claude-work"]));
    let tree = ok(&t, "thread.tree", json!({"thread_id": first}));
    assert!(tree
        .to_string()
        .contains("\"waiting_on\":[\"claude-work\"]"));

    // Oldest first, and only that one resumes.
    let (_, oldest) = t.oldest_waiting_on("claude-work").unwrap().unwrap();
    assert_eq!(oldest, first);
    assert!(t.resume_one(&oldest).unwrap());
    assert_eq!(t.oldest_waiting_on("other-account").unwrap(), None);

    // A wait that needs a person (signed out) names no account.
    let fx = Fx::new();
    let t = fx.threads();
    let child = planner(&fx, &t);
    fx.factory
        .account("claude-work")
        .fail_next_turn(ProviderError::new(ErrorKind::AuthExpired, "sign in again"));
    ok(
        &t,
        "thread.queue",
        json!({"thread_id": child, "text": "More"}),
    );
    ok(&t, "thread.drive", json!({"thread_id": child}));
    let list = ok(&t, "thread.list", json!({}));
    let row = list["threads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["thread_id"] == child)
        .unwrap()
        .clone();
    assert_eq!(row["waiting_on"], json!([]), "{row}");
    assert_eq!(t.oldest_waiting_on("claude-work").unwrap(), None);
}

#[test]
fn try_again_skips_a_thread_its_rules_now_stop_and_never_resumes_a_cancelled_one() {
    let fx = Fx::new();
    let t = fx.threads();
    let first = planner(&fx, &t);
    out_until(&fx, &t, &first, now_ms() + 3_600_000);
    std::thread::sleep(std::time::Duration::from_millis(20));
    let second = planner(&fx, &t);
    out_until(&fx, &t, &second, now_ms() + 3_600_000);

    // Cancelled: never resumed, and no longer listed as waiting.
    ok(
        &t,
        "thread.cancel",
        json!({"thread_id": first, "reason": "not needed"}),
    );
    assert!(!t.resume_one(&first).unwrap());
    let waiting: Vec<String> = t
        .waiting_on("claude-work")
        .unwrap()
        .into_iter()
        .map(|(_, id)| id)
        .collect();
    assert_eq!(waiting, vec![second.clone()]);

    // The rules now stop planners: Try again says why on the thread instead of running it.
    ok(
        &t,
        "config.set_local",
        json!({"scope": "runtime", "path": "governance.denied_actions", "value": ["agent-action:delegate.planner"]}),
    );
    assert!(!t.resume_one(&second).unwrap());
    let blocked = fx.events_of("THREAD.RESUME.BLOCKED");
    assert_eq!(blocked.len(), 1);
    assert_eq!(blocked[0]["threadId"], second);
}

/// Before the automation tutorial is finished.
#[derive(Debug)]
struct TutorialUnfinished;
impl tamma_threads::Governance for TutorialUnfinished {
    fn decide(&self, _key: &str) -> &'static str {
        "automated"
    }
    fn automation_on(&self) -> bool {
        false
    }
}

#[test]
fn a_woken_parent_does_not_run_at_startup_before_the_tutorial() {
    for automation_on in [false, true] {
        let fx = Fx::new();
        let parent;
        {
            let t = fx.threads();
            parent = root(&fx, &t, false);
            let worker = ok(
                &t,
                "thread.delegate",
                json!({"parent_thread_id": parent, "role": "planner", "task": "Plan sprints"}),
            )["thread"]["thread_id"]
                .as_str()
                .unwrap()
                .to_owned();
            // The person asked the parent something before the restart.
            ok(
                &t,
                "thread.queue",
                json!({"thread_id": parent, "text": "Then summarise the plan"}),
            );
            // The child finishes, but the parent's wake is not processed before the restart.
            fx.faults.arm("wake.before_process", 1000);
            ok(&t, "thread.drive", json!({"thread_id": worker}));
            assert_eq!(state(&t, &parent), "waiting_for_children");
        }
        fx.faults.arm("wake.before_process", 0);

        let mut cfg = fx.config();
        cfg.auto_drive = true;
        if !automation_on {
            cfg.governance = std::sync::Arc::new(TutorialUnfinished);
        }
        let t = tamma_threads::Threads::open(cfg, fx.sink()).unwrap();
        let kicked = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let sink = kicked.clone();
        t.set_kicker(std::sync::Arc::new(move |id: String| {
            sink.lock().unwrap().push(id);
        }));
        assert_eq!(t.recover().unwrap()["woken_parents"], 1);
        let kicked_log = kicked.clone();
        let kicked = kicked.lock().unwrap().clone();
        let note = get(&t, &parent)["thread"]["last_error"].clone();
        if automation_on {
            assert_eq!(
                kicked,
                vec![parent.clone()],
                "control: the parent carries on"
            );
        } else {
            assert!(kicked.is_empty(), "nothing runs by itself: {kicked:?}");
            assert!(
                note.as_str()
                    .is_some_and(|n| n.contains("automation tutorial")),
                "{note}"
            );
            assert_eq!(state(&t, &parent), "idle", "held, not shown as working");
            person_message_starts_a_turn(&fx, &t, &parent, &kicked_log);
        }
    }
}

/// The person does what the note says: a message with no mode queues (it is not left as a
/// steer for a turn nobody runs) and starts a turn, before the tutorial is finished.
fn person_message_starts_a_turn(
    fx: &Fx,
    t: &tamma_threads::Threads,
    id: &str,
    kicked: &std::sync::Mutex<Vec<String>>,
) {
    let before = fx.factory.account("claude-work").requests().len();
    let sent = ok(
        t,
        "thread.send",
        json!({"thread_id": id, "text": "Carry on, please"}),
    );
    assert_eq!(sent["mode"], "queue", "{sent}");
    assert!(
        kicked.lock().unwrap().iter().any(|k| k == id),
        "the message started a drive"
    );
    // The kick runs this drive in the background in Tamma; run it here.
    t.drive(id).unwrap();
    assert!(
        fx.factory.account("claude-work").requests().len() > before,
        "a turn ran for the person's message"
    );
}

#[test]
fn an_interrupted_turn_held_at_startup_runs_when_the_person_sends_a_message() {
    let fx = Fx::new();
    let worker;
    {
        let t = fx.threads();
        let parent = root(&fx, &t, false);
        worker = ok(
            &t,
            "thread.delegate",
            json!({"parent_thread_id": parent, "role": "planner", "task": "Plan sprints"}),
        )["thread"]["thread_id"]
            .as_str()
            .unwrap()
            .to_owned();
        // Stopped after the turn was recorded, before it ran.
        fx.faults.arm("drive.before_turn", 1);
        ok(&t, "thread.drive", json!({"thread_id": worker}));
    }
    let mut cfg = fx.config();
    cfg.auto_drive = true;
    cfg.governance = std::sync::Arc::new(TutorialUnfinished);
    let t = tamma_threads::Threads::open(cfg, fx.sink()).unwrap();
    let kicked = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let sink = kicked.clone();
    t.set_kicker(std::sync::Arc::new(move |id: String| {
        sink.lock().unwrap().push(id);
    }));
    assert_eq!(t.recover().unwrap()["interrupted_attempts"], 1);
    assert!(kicked.lock().unwrap().is_empty(), "not resumed by itself");
    assert_eq!(state(&t, &worker), "idle", "held, not shown as working");
    person_message_starts_a_turn(&fx, &t, &worker, &kicked);
}

#[test]
fn a_steer_into_a_thread_nothing_is_driving_starts_its_turn() {
    let fx = Fx::new();
    let mut cfg = fx.config();
    cfg.auto_drive = true;
    let t = tamma_threads::Threads::open(cfg, fx.sink()).unwrap();
    let kicked = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let sink = kicked.clone();
    t.set_kicker(std::sync::Arc::new(move |id: String| {
        sink.lock().unwrap().push(id);
    }));
    let id = root(&fx, &t, false);
    ok(
        &t,
        "thread.queue",
        json!({"thread_id": id, "text": "Plan it"}),
    );
    assert_eq!(state(&t, &id), "working");
    kicked.lock().unwrap().clear();
    let sent = ok(
        &t,
        "thread.send",
        json!({"thread_id": id, "text": "Keep it short"}),
    );
    assert_eq!(sent["mode"], "steer", "{sent}");
    assert_eq!(kicked.lock().unwrap().clone(), vec![id.clone()]);
}

/// A local bare `origin` one commit ahead of local `main`; returns (local, origin) commits.
fn origin_ahead(fx: &Fx) -> (String, String) {
    use common::git;
    let origin = fx.base.join("origin.git");
    git(
        &fx.base,
        &["init", "-q", "--bare", "-b", "main", "origin.git"],
    );
    git(
        &fx.repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    std::fs::write(fx.repo.join("ahead.txt"), "ahead\n").unwrap();
    git(&fx.repo, &["add", "-A"]);
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "ahead"]);
    let ahead = git(&fx.repo, &["rev-parse", "HEAD"]);
    git(&fx.repo, &["push", "-q", "origin", "main"]);
    git(&fx.repo, &["reset", "-q", "--hard", "HEAD~1"]);
    git(&fx.repo, &["update-ref", "-d", "refs/remotes/origin/main"]);
    (git(&fx.repo, &["rev-parse", "HEAD"]), ahead)
}

fn worktree_head(v: &Value) -> String {
    let wt = std::path::PathBuf::from(v["worktree_path"].as_str().unwrap());
    common::git(&wt, &["rev-parse", "HEAD"])
}

#[test]
fn only_a_root_thread_without_a_base_starts_from_origin() {
    let fx = Fx::new();
    let (local, ahead) = origin_ahead(&fx);
    let t = fx.threads();
    let create = |base: Option<&str>| {
        let mut p = json!({"title": "Fresh", "role": "orc", "project_id": "payments",
            "repo_path": fx.repo_str(), "workspace_mode": "worktree"});
        if let Some(b) = base {
            p["base_ref"] = json!(b);
        }
        ok(&t, "thread.create", p)
    };

    // Omitted base: independent root work starts from the fetched origin default.
    let fresh = create(None);
    assert_eq!(fresh["workspace_state"], "ready", "{fresh}");
    assert_eq!(worktree_head(&fresh), ahead);

    // An explicit base, `HEAD` included, is honoured.
    assert_eq!(worktree_head(&create(Some("HEAD"))), local);
    assert_eq!(worktree_head(&create(Some("main"))), local);

    // A delegated child merges back into its parent's local checkout: it keeps the local base
    // and targets the parent's branch.
    let parent = ok(
        &t,
        "thread.create",
        json!({"title": "Local", "role": "orc", "project_id": "payments",
            "repo_path": fx.repo_str(), "workspace_mode": "shared"}),
    )["thread_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let d = ok(
        &t,
        "thread.delegate",
        json!({"parent_thread_id": parent, "role": "developer", "task": "Child", "isolation": "worktree"}),
    );
    assert_eq!(worktree_head(&d["thread"]), local);
    assert_eq!(
        d["thread"]["options"]["target_branch"], "refs/heads/main",
        "{d}"
    );
}

fn same_dir(a: &str, b: &std::path::Path) -> bool {
    tamma_core::paths::canonicalize(a).unwrap() == tamma_core::paths::canonicalize(b).unwrap()
}

#[test]
fn a_root_thread_gets_its_own_worktree_unless_the_project_runs_local() {
    let fx = Fx::new();
    let t = fx.threads();
    let create = || {
        ok(
            &t,
            "thread.create",
            json!({"title": "Work", "role": "orc", "project_id": "payments", "repo_path": fx.repo_str()}),
        )
    };

    // Default `project.thread_mode = "worktree"`: a managed checkout, never the project folder.
    let v = create();
    assert_eq!(v["workspace_mode"], "worktree", "{v}");
    assert_eq!(v["workspace_state"], "ready", "{v}");
    let path = v["worktree_path"].as_str().unwrap();
    assert!(!same_dir(path, &fx.repo), "{v}");
    assert!(v["branch"]
        .as_str()
        .unwrap()
        .starts_with("refs/heads/tamma/"));

    // A repository cannot switch the person's checkout on: a committed setting is ignored.
    std::fs::create_dir_all(fx.repo.join(".tamma")).unwrap();
    std::fs::write(
        fx.repo.join(".tamma/local.toml"),
        "[project]\nthread_mode = \"local\"\n",
    )
    .unwrap();
    std::fs::write(
        fx.repo.join(".tamma/config.toml"),
        "[project]\nthread_mode = \"local\"\n",
    )
    .unwrap();
    assert_eq!(create()["workspace_mode"], "worktree");
    std::fs::remove_dir_all(fx.repo.join(".tamma")).unwrap();

    // The person's own runtime setting keeps today's behaviour: the project folder.
    let set = |value: Value| {
        t.call(
            "config.set_local",
            "test",
            json!({"repo_path": fx.repo_str(), "scope": "runtime", "path": "project.thread_mode", "value": value}),
        )
    };
    set(json!("local")).unwrap();
    let v = create();
    assert_eq!(v["workspace_mode"], "shared", "{v}");
    assert!(same_dir(v["repo_path"].as_str().unwrap(), &fx.repo));
    assert!(v["worktree_path"].is_null());
    assert!(set(json!("elsewhere")).is_err(), "only worktree or local");
    set(json!("worktree")).unwrap();
    assert_eq!(create()["workspace_mode"], "worktree");
}

#[test]
fn delegated_children_and_panels_never_work_in_the_project_folder() {
    let fx = Fx::new();
    let t = fx.threads();
    // A parent working in the project folder (the `local` choice).
    let parent = ok(
        &t,
        "thread.create",
        json!({"title": "Local", "role": "orc", "project_id": "payments",
            "repo_path": fx.repo_str(), "workspace_mode": "shared"}),
    )["thread_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // A writing role, and a role marked read-only whose turns are not tool-restricted: both get
    // their own checkout when no isolation is asked for.
    for role in ["implementer", "planner"] {
        let d = ok(
            &t,
            "thread.delegate",
            json!({"parent_thread_id": parent, "role": role, "task": "Child"}),
        );
        let child = &d["thread"];
        assert_eq!(child["workspace_mode"], "worktree", "{role}: {d}");
        assert!(!same_dir(
            child["worktree_path"].as_str().unwrap(),
            &fx.repo
        ));
    }
    // An explicit choice is still honoured.
    let d = ok(
        &t,
        "thread.delegate",
        json!({"parent_thread_id": parent, "role": "planner", "task": "Look", "isolation": "shared"}),
    );
    assert_eq!(d["thread"]["workspace_mode"], "shared");

    // Review panel members of a parent in the project folder get their own checkouts.
    let p = ok(
        &t,
        "thread.panel",
        json!({"parent_thread_id": parent, "subject": "the ledger change", "members": 2}),
    );
    for m in p["members"].as_array().unwrap() {
        let v = get(&t, m["thread_id"].as_str().unwrap());
        assert_eq!(v["thread"]["workspace_mode"], "worktree", "{v}");
        assert!(!same_dir(
            v["thread"]["worktree_path"].as_str().unwrap(),
            &fx.repo
        ));
    }
}

#[test]
fn a_child_of_a_worktree_thread_keeps_the_project_folder_for_its_settings() {
    let fx = Fx::new();
    // Record which folder each checkout's setup plan is resolved from.
    let setup_roots = std::sync::Arc::new(std::sync::Mutex::new(Vec::<std::path::PathBuf>::new()));
    let seen = setup_roots.clone();
    fx.workspace.set_setup_hooks(
        std::sync::Arc::new(move |root: &std::path::Path| {
            seen.lock().unwrap().push(root.to_owned());
            tamma_git::SetupPlan::NoScript
        }),
        std::sync::Arc::new(|_, _| {}),
    );
    let t = fx.threads();
    let root = ok(
        &t,
        "thread.create",
        json!({"title": "Work", "role": "orc", "project_id": "payments", "repo_path": fx.repo_str()}),
    );
    assert_eq!(root["workspace_mode"], "worktree");
    let root_wt = root["worktree_path"].as_str().unwrap().to_owned();
    for isolation in ["worktree", "shared"] {
        let d = ok(
            &t,
            "thread.delegate",
            json!({"parent_thread_id": root["thread_id"], "role": "planner", "task": "Child", "isolation": isolation}),
        );
        let child = &d["thread"];
        // Config, setup and governance resolve from the project folder, not a checkout.
        assert!(
            same_dir(child["repo_path"].as_str().unwrap(), &fx.repo),
            "{d}"
        );
        let wt = child["worktree_path"].as_str().unwrap();
        if isolation == "shared" {
            // A shared child works in its parent's checkout.
            assert_eq!(wt, root_wt);
        } else {
            // A stacked checkout starts from the parent's checkout.
            assert_ne!(wt, root_wt);
            assert_eq!(
                common::git(std::path::Path::new(wt), &["rev-parse", "HEAD"]),
                common::git(std::path::Path::new(&root_wt), &["rev-parse", "HEAD"])
            );
        }
    }
    // The root's checkout and the stacked child's both took their setup from the project
    // folder, never from the parent's checkout.
    let roots = setup_roots.lock().unwrap().clone();
    assert_eq!(roots.len(), 2, "{roots:?}");
    for root in &roots {
        assert!(same_dir(&root.to_string_lossy(), &fx.repo), "{roots:?}");
    }
}

#[test]
fn a_repository_with_no_commit_gets_no_worktree() {
    let fx = Fx::new();
    let t = fx.threads();
    let empty = fx.base.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    common::git(&empty, &["init", "-q", "-b", "main"]);
    // A thread that would write is refused, never sent to the project folder.
    for mode in [None, Some("worktree"), Some("orch")] {
        let mut params = json!({"title": "New", "role": "orc", "project_id": "fresh", "repo_path": empty.to_string_lossy()});
        if let Some(mode) = mode {
            params["workspace_mode"] = json!(mode);
        }
        assert_eq!(
            err_code(&t, "thread.create", params),
            "THREAD.WORKSPACE_UNAVAILABLE",
            "{mode:?}"
        );
    }
    // A thread that asked for the project folder gets it, but its implementer does not.
    let v = ok(
        &t,
        "thread.create",
        json!({"title": "New", "role": "orc", "project_id": "fresh", "repo_path": empty.to_string_lossy(), "workspace_mode": "shared"}),
    );
    assert_eq!(v["workspace_mode"], "shared", "{v}");
    assert_eq!(
        err_code(
            &t,
            "thread.delegate",
            json!({"parent_thread_id": v["thread_id"], "role": "implementer", "task": "Start"}),
        ),
        "THREAD.WORKSPACE_UNAVAILABLE"
    );
    assert!(fx.workspace.list(None).unwrap().is_empty());
}

/// The project's own thread (`orch`) names its orch worktree as its folder, so it needs no
/// folder of its own: with no worktree attached (a crash, or Git failed) it runs no turn at all,
/// never one without a folder. Once the worktree is attached again it runs there.
#[test]
fn a_project_thread_without_its_worktree_runs_no_turn_until_it_is_attached() {
    let fx = Fx::new();
    let t = fx.threads();
    let project = ok(
        &t,
        "thread.create",
        json!({"title": "Payments", "role": "orc", "project_id": "payments", "repo_path": fx.repo_str(), "workspace_mode": "orch"}),
    );
    assert_eq!(project["workspace_mode"], "orch", "{project}");
    let id = project["thread_id"].as_str().unwrap().to_owned();
    drop(t);
    // As after a crash before its worktree was attached.
    let db = rusqlite::Connection::open(fx.home.join("threads/threads.sqlite")).unwrap();
    db.execute(
        "UPDATE threads SET worktree_path = NULL, workspace_state = 'failed' WHERE thread_id = ?1",
        [&id],
    )
    .unwrap();
    drop(db);

    // Without the workspace service the worktree cannot be attached: no turn runs.
    let mut cfg = fx.config();
    cfg.workspace = None;
    let t = tamma_threads::Threads::open(cfg, fx.sink()).unwrap();
    ok(
        &t,
        "thread.queue",
        json!({"thread_id": id, "text": "Summarize the plan"}),
    );
    ok(&t, "thread.drive", json!({"thread_id": id}));
    let account = fx.factory.account("claude-work");
    assert!(
        account.requests().is_empty(),
        "a project thread never runs without its worktree"
    );
    assert!(get(&t, &id)["thread"]["worktree_path"].is_null());
    drop(t);

    // With it, the worktree is attached on the next drive and the waiting turn runs there.
    let t = fx.threads();
    ok(&t, "thread.drive", json!({"thread_id": id}));
    let got = get(&t, &id);
    let worktree = got["thread"]["worktree_path"]
        .as_str()
        .expect("the worktree is attached again")
        .to_owned();
    let requests = account.requests();
    assert_eq!(requests.len(), 1, "one turn ran");
    assert!(requests[0].input.contains("Summarize the plan"));
    assert_eq!(
        account.cwd_seen(),
        vec![Some(std::path::PathBuf::from(worktree))],
        "it runs in its worktree"
    );
}

#[test]
fn the_project_threads_children_never_share_its_orch_worktree() {
    let fx = Fx::new();
    let t = fx.threads();
    let project = ok(
        &t,
        "thread.create",
        json!({"title": "Payments", "role": "orc", "project_id": "payments", "repo_path": fx.repo_str(), "workspace_mode": "orch"}),
    );
    assert_eq!(project["workspace_mode"], "orch", "{project}");
    assert_eq!(project["workspace_state"], "ready", "{project}");
    let orch = project["worktree_path"].as_str().unwrap().to_owned();
    ok(
        &t,
        "thread.queue",
        json!({"thread_id":project["thread_id"],"text":"Summarize the plan"}),
    );
    ok(
        &t,
        "thread.drive",
        json!({"thread_id":project["thread_id"]}),
    );
    let requests = fx.factory.account("claude-work").requests();
    let request = requests.last().unwrap();
    assert_eq!(request.workflow_id, project["thread_id"].as_str().unwrap());
    assert!(request.input.contains("Summarize the plan"));
    assert_eq!(state(&t, project["thread_id"].as_str().unwrap()), "idle");
    // Even an explicit `shared` child gets its own checkout, stacked on the orch worktree.
    let d = ok(
        &t,
        "thread.delegate",
        json!({"parent_thread_id": project["thread_id"], "role": "planner", "task": "Child", "isolation": "shared"}),
    );
    let child = &d["thread"];
    assert_eq!(child["workspace_mode"], "worktree", "{d}");
    let wt = child["worktree_path"].as_str().unwrap();
    assert_ne!(wt, orch);
    assert_eq!(
        common::git(std::path::Path::new(wt), &["rev-parse", "HEAD"]),
        common::git(std::path::Path::new(&orch), &["rev-parse", "HEAD"])
    );
    // The project thread has no branch to merge into.
    assert_eq!(
        err_code(
            &t,
            "thread.merge_back",
            json!({"thread_id": child["thread_id"]})
        ),
        "THREAD.WORKSPACE_UNAVAILABLE"
    );
}

#[test]
fn a_parent_whose_checkout_is_not_ready_cannot_delegate() {
    let fx = Fx::new();
    let t = fx.threads();
    let root = ok(
        &t,
        "thread.create",
        json!({"title": "Work", "role": "orc", "project_id": "payments", "repo_path": fx.repo_str()}),
    );
    assert_eq!(root["workspace_mode"], "worktree");
    // As while its checkout is still being made.
    let db = rusqlite::Connection::open(fx.home.join("threads/threads.sqlite")).unwrap();
    db.execute(
        "UPDATE threads SET worktree_path = NULL, workspace_state = 'pending' WHERE thread_id = ?1",
        [root["thread_id"].as_str().unwrap()],
    )
    .unwrap();
    for isolation in ["worktree", "shared", "scratch"] {
        assert_eq!(
            err_code(
                &t,
                "thread.delegate",
                json!({"parent_thread_id": root["thread_id"], "role": "planner", "task": "Child", "isolation": isolation}),
            ),
            "THREAD.WORKSPACE_UNAVAILABLE",
            "{isolation}"
        );
    }
}

#[test]
fn a_delegated_worktree_keeps_the_roots_git_settings_baseline() {
    use tamma_git::{hook_setup::HookBaseline, repo_guard};

    let fx = Fx::new();
    let t = fx.threads();
    let git = fx.workspace.git();
    git.cmd(&fx.repo)
        .args(["config", "http.sslVerify", "true"])
        .run()
        .unwrap();
    let root = ok(
        &t,
        "thread.create",
        json!({"title": "Work", "role": "orc", "project_id": "payments", "repo_path": fx.repo_str()}),
    );
    git.cmd(&fx.repo)
        .args([
            "config",
            "remote.example.url",
            "https://example.invalid/repo.git",
        ])
        .run()
        .unwrap();
    let child = ok(
        &t,
        "thread.delegate",
        json!({"parent_thread_id": root["thread_id"], "role": "developer", "task": "Child", "isolation": "worktree"}),
    );
    let child = &child["thread"];
    let checkout = std::path::Path::new(child["worktree_path"].as_str().unwrap());
    let db = rusqlite::Connection::open(fx.home.join("threads/threads.sqlite")).unwrap();
    let read = |thread: &Value| {
        let raw: String = db
            .query_row(
                "SELECT baseline FROM thread_hook_baselines WHERE thread_id = ?1",
                [thread["thread_id"].as_str().unwrap()],
                |row| row.get(0),
            )
            .unwrap();
        serde_json::from_str::<HookBaseline>(&raw)
            .unwrap()
            .repo
            .unwrap()
    };
    let root = read(&root);
    let child = read(child);
    assert_eq!(child.common_dir, root.common_dir);
    assert_ne!(child.git_dir, root.git_dir);
    assert_eq!(child.settings, root.settings);
    assert!(child.settings.contains_key("http.sslverify"));
    assert!(repo_guard::guard(git, checkout, Some(&fx.repo), Some(&child)).is_err());
    git.cmd(&fx.repo)
        .args(["config", "--unset", "remote.example.url"])
        .run()
        .unwrap();
    assert!(repo_guard::guard(git, checkout, Some(&fx.repo), Some(&child)).is_ok());
}

#[test]
fn merge_back_never_commits_a_secret_and_names_no_file() {
    let fx = Fx::new();
    let t = fx.threads();
    let parent = ok(
        &t,
        "thread.create",
        json!({"title": "Ship payments", "role": "orc", "project_id": "payments", "repo_path": fx.repo_str(), "workspace_mode": "shared"}),
    )["thread_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let d = ok(
        &t,
        "thread.delegate",
        json!({"parent_thread_id": parent, "role": "developer", "task": "Implement the ledger", "isolation": "worktree"}),
    );
    let child = d["thread"]["thread_id"].as_str().unwrap().to_owned();
    let wt = std::path::PathBuf::from(d["thread"]["worktree_path"].as_str().unwrap());
    fx.factory
        .account("claude-work")
        .next_turn(outcome("Done."));
    ok(&t, "thread.drive", json!({"thread_id": child}));
    assert_eq!(state(&t, &child), "completed");
    let head = common::git(&wt, &["rev-parse", "HEAD"]);

    std::fs::write(wt.join("ledger.rs"), "pub fn post() {}\n").unwrap();
    std::fs::write(wt.join("canary-name.env"), "TOKEN=canary-value\n").unwrap();
    let e = t
        .call("thread.merge_back", "test", json!({"thread_id": child}))
        .unwrap_err();
    assert_eq!(e.stable_code(), Some("REPO.BLOCKED_SECRET"));
    let data = e.data.clone().unwrap();
    assert_eq!(data["outcome"], "blocked-secret");
    assert_eq!(data["counts"]["secret"], 1);
    assert!(
        !format!("{e} {data}").contains("canary"),
        "blocked-secret leaked canary"
    );
    assert_eq!(
        common::git(&wt, &["rev-parse", "HEAD"]),
        head,
        "nothing committed"
    );
    assert!(get(&t, &parent)["context"]
        .as_array()
        .unwrap()
        .iter()
        .all(|c| c["kind"] != "merge_back"));

    // Without the secret file the same merge back goes through.
    std::fs::remove_file(wt.join("canary-name.env")).unwrap();
    let m = ok(&t, "thread.merge_back", json!({"thread_id": child}));
    assert_eq!(m["replayed"], false);
}

#[test]
fn delegation_messages_and_governed_thread_switch_carry_framed_context() {
    use tamma_workflows::tools::ThreadSwitchSource;
    let fx = Fx::new();
    let t = fx.threads();
    let parent = root(&fx, &t, false);
    let child = ok(&t, "thread.delegate", json!({
        "parent_thread_id": parent, "role": "implementer", "task": "Draft a change",
        "one_shot": false, "context": {"summary": "Keep the interface.", "work_state": "api_key=canary"}
    }))["thread"]["thread_id"].as_str().unwrap().to_owned();
    assert!(ThreadSwitchSource::role(&t, "another-project", &child).is_err());
    let role = ThreadSwitchSource::role(&t, "payments", &child).unwrap();
    ok(&t, "thread.drive", json!({"thread_id": child}));
    let requests = fx.factory.account("claude-work").requests();
    assert!(requests
        .last()
        .unwrap()
        .input
        .contains("<tamma-supplied-context untrusted=\"true\">"));
    assert!(!requests.last().unwrap().input.contains("canary"));

    ThreadSwitchSource::switch(
        &t,
        tamma_providers::hub::SwitchRouteSpec {
            workflow_id: child.clone(),
            project_id: "payments".into(),
            role,
            stage_id: None,
            target_instance_id: Some("codex-work".into()),
            target_model: None,
            next_fallback: false,
            allow_outside_fallback: false,
            authorized_kind: Some(tamma_providers::hub::SwitchKind::InFallback),
            context: Some(tamma_providers::handoff::SuppliedContext {
                findings: vec!["One changed line.".into()],
                ..Default::default()
            }),
        },
    )
    .unwrap();
    ok(
        &t,
        "thread.send",
        json!({
            "thread_id": child, "text": "Review the changes",
            "context": {"summary": "The tests passed."}
        }),
    );
    ok(&t, "thread.drive", json!({"thread_id": child}));
    let requests = fx.factory.account("codex-work").requests();
    let last = requests.last().unwrap();
    assert!(last.input.contains("The tests passed."));
    assert!(last
        .input
        .contains("<tamma-supplied-context untrusted=\"true\">"));
    let handoff = last.handoff.as_ref().unwrap().framed_prompt(&last.input);
    assert!(handoff.contains("One changed line."));
    assert!(handoff.contains("<tamma-context-handoff untrusted=\"true\">"));
}

#[test]
fn delegated_thread_events_agree_on_effective_routing_role_and_keep_persona() {
    let fx = Fx::new();
    let agents = fx.home.join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("auditor.toml"),
        r#"
display_name = "Auditor"
description = "Audits plans."
prompt_template = "roles/reviewer"
routing_role = "reviewer"
default_workspace_mode = "shared"
max_turns = 4
max_concurrent_instances = 3
"#,
    )
    .unwrap();
    let t = fx.threads();
    let parent = ok(
        &t,
        "thread.create",
        json!({"title": "root", "project_id": "payments", "repo_path": fx.repo_str(), "workspace_mode": "shared"}),
    )["thread_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 1. Default persona alias (`planner` -> owner role `architect`).
    let child_default = ok(
        &t,
        "thread.delegate",
        json!({
            "parent_thread_id": parent,
            "role": "planner",
            "task": "Draft design",
            "isolation": "shared",
        }),
    )["thread"]["thread_id"]
        .as_str()
        .unwrap()
        .to_owned();
    ok(&t, "thread.drive", json!({"thread_id": child_default}));

    // 2. Custom persona (`auditor`) with configured `routing_role = "reviewer"`.
    let child_custom = ok(
        &t,
        "thread.delegate",
        json!({
            "parent_thread_id": parent,
            "role": "auditor",
            "task": "Review architecture",
            "isolation": "shared",
        }),
    )["thread"]["thread_id"]
        .as_str()
        .unwrap()
        .to_owned();
    ok(&t, "thread.drive", json!({"thread_id": child_custom}));

    let admitted_all = fx.events_of("THREAD.DELEGATION.ADMITTED");
    let committed_all = fx.events_of("THREAD.CREATE.COMMITTED");
    let spawned_all = fx.events_of("SUBTHREAD.SPAWN.RECORDED");
    let status_all = fx.events_of("SUBTHREAD.STATUS.CHANGED");
    for (tid, expected_role, expected_persona) in [
        (&child_default, "architect", "planner"),
        (&child_custom, "reviewer", "auditor"),
    ] {
        let admitted = admitted_all
            .iter()
            .find(|e| e["threadId"] == *tid)
            .expect("THREAD.DELEGATION.ADMITTED");
        assert_eq!(admitted["role"], expected_role, "{admitted}");
        assert_eq!(admitted["persona"], expected_persona, "{admitted}");

        let committed = committed_all
            .iter()
            .find(|e| e["threadId"] == *tid)
            .expect("THREAD.CREATE.COMMITTED");
        assert_eq!(committed["role"], expected_role, "{committed}");
        assert_eq!(committed["persona"], expected_persona, "{committed}");

        let spawned = spawned_all
            .iter()
            .find(|e| e["subThreadId"] == *tid)
            .expect("SUBTHREAD.SPAWN.RECORDED");
        assert_eq!(spawned["agent"], expected_role, "{spawned}");
        assert_eq!(spawned["persona"], expected_persona, "{spawned}");

        let statuses: Vec<_> = status_all
            .iter()
            .filter(|e| e["subThreadId"] == *tid)
            .collect();
        assert!(!statuses.is_empty(), "expected SUBTHREAD.STATUS.CHANGED");
        for st in statuses {
            assert_eq!(st["agent"], expected_role, "{st}");
            assert_eq!(st["persona"], expected_persona, "{st}");
        }
    }
}

#[test]
fn delegated_child_updates_effective_role_when_routing_changes_before_dispatch() {
    let fx = Fx::new();
    let agents = fx.home.join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    let auditor = agents.join("auditor.toml");
    std::fs::write(
        &auditor,
        r#"
display_name = "Auditor"
description = "Audits plans."
prompt_template = "roles/reviewer"
routing_role = "reviewer"
default_workspace_mode = "shared"
max_turns = 4
max_concurrent_instances = 3
"#,
    )
    .unwrap();
    let t = fx.threads();
    let parent = ok(
        &t,
        "thread.create",
        json!({"title": "root", "project_id": "payments", "repo_path": fx.repo_str(), "workspace_mode": "shared"}),
    )["thread_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Admit while `auditor` routes as `reviewer`.
    let child = ok(
        &t,
        "thread.delegate",
        json!({
            "parent_thread_id": parent,
            "role": "auditor",
            "task": "Review architecture",
            "isolation": "shared",
        }),
    )["thread"]["thread_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Before the queued child executes, change `auditor`'s routing_role to `planner` (`architect`).
    std::fs::write(
        &auditor,
        r#"
display_name = "Auditor"
description = "Audits plans."
prompt_template = "roles/reviewer"
routing_role = "planner"
default_workspace_mode = "shared"
max_turns = 4
max_concurrent_instances = 3
"#,
    )
    .unwrap();
    ok(&t, "thread.drive", json!({"thread_id": child}));
    assert_eq!(state(&t, &child), "completed");

    let updated: Vec<_> = fx
        .events_of("THREAD.ROLE.UPDATED")
        .into_iter()
        .filter(|e| e["threadId"] == child)
        .collect();
    assert_eq!(updated.len(), 1, "{updated:?}");
    assert_eq!(updated[0]["previousRole"], "reviewer");
    assert_eq!(updated[0]["role"], "architect");
    assert_eq!(updated[0]["persona"], "auditor");

    let statuses: Vec<_> = fx
        .events_of("SUBTHREAD.STATUS.CHANGED")
        .into_iter()
        .filter(|e| e["subThreadId"] == child)
        .collect();
    assert!(
        statuses.len() >= 2,
        "expected working + completed status changes: {statuses:?}"
    );
    for st in &statuses {
        assert_eq!(st["agent"], "architect", "must not emit stale role: {st}");
        assert_eq!(st["persona"], "auditor", "{st}");
    }
    let completed = statuses
        .iter()
        .find(|st| st["workState"] == "completed")
        .expect("completed SUBTHREAD.STATUS.CHANGED");
    assert_eq!(completed["agent"], "architect", "{completed}");
}

#[test]
fn thread_turn_records_requested_and_reported_models_separately() {
    let fx = Fx::new();
    let t = fx.threads();
    let tid = root(&fx, &t, true);
    // Routing selects `claude-opus-5-5` (from the default chain on `claude-work`), while the
    // provider actually reports `claude-sonnet-4-6`.
    let mut o = outcome("sonnet answered");
    o.model = Some("claude-sonnet-4-6".into());
    fx.factory.account("claude-work").next_turn(o);
    ok(
        &t,
        "thread.send",
        json!({"thread_id": tid, "text": "Plan it"}),
    );
    ok(&t, "thread.drive", json!({"thread_id": tid}));

    let completed = fx
        .events_of("THREAD.TURN.COMPLETED")
        .into_iter()
        .find(|e| e["threadId"] == tid)
        .expect("THREAD.TURN.COMPLETED");
    assert_eq!(completed["model"], "claude-sonnet-4-6", "{completed}");
    assert_eq!(
        completed["reportedModel"], "claude-sonnet-4-6",
        "{completed}"
    );
    assert!(
        completed["requestedModel"]
            .as_str()
            .is_some_and(|m| !m.is_empty() && m != "claude-sonnet-4-6"),
        "requestedModel must stay distinct from reportedModel: {completed}"
    );
    let requested = completed["requestedModel"].as_str().unwrap().to_owned();

    let view = get(&t, &tid);
    let attempt = view["attempts"].as_array().unwrap().last().unwrap();
    assert_eq!(attempt["model_id"], "claude-sonnet-4-6", "{attempt}");
    assert_eq!(attempt["requested_model"], requested, "{attempt}");

    let hist = t
        .thread_history("payments", None, Some(&tid), false, None, 20)
        .unwrap();
    let hist_attempt = hist["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|it| it["kind"] == "attempt")
        .expect("attempt in thread.history");
    assert_eq!(
        hist_attempt["model_id"], "claude-sonnet-4-6",
        "{hist_attempt}"
    );
    assert_eq!(
        hist_attempt["reported_model"], "claude-sonnet-4-6",
        "{hist_attempt}"
    );
    assert_eq!(hist_attempt["requested_model"], requested, "{hist_attempt}");
}

#[test]
fn v5_migration_moves_selected_model_to_requested_and_failed_attempt_starts_empty() {
    let fx = Fx::new();
    let t = fx.threads();
    let tid = root(&fx, &t, true);
    let mut o1 = outcome("first ok");
    o1.model = Some("only-on-first".into());
    fx.factory.account("claude-work").next_turn(o1);
    ok(&t, "thread.send", json!({"thread_id": tid, "text": "one"}));
    ok(&t, "thread.drive", json!({"thread_id": tid}));

    // Next attempt fails without running a model: must NOT inherit `"only-on-first"`.
    fx.factory
        .account("claude-work")
        .fail_next_turn(ProviderError::new(ErrorKind::InvalidRequest, "bad request"));
    ok(&t, "thread.send", json!({"thread_id": tid, "text": "two"}));
    ok(&t, "thread.drive", json!({"thread_id": tid}));

    let hist = t
        .thread_history("payments", None, Some(&tid), false, None, 20)
        .unwrap();
    let failed = hist["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|it| it["kind"] == "attempt" && it["state"] != "completed")
        .expect("failed attempt in thread.history");
    assert!(
        failed["model_id"].is_null(),
        "failed attempt must not invent reported model: {failed}"
    );
    assert!(
        failed["reported_model"].is_null(),
        "failed attempt must not invent reported model: {failed}"
    );

    // Simulate a legacy v5 DB where `thread_attempts.model_id` stored `"v5-selected-only"`
    // and `requested_model` was not yet populated; reopening must migrate it to `requested_model`
    // and leave `model_id` / `reported_model` NULL across repeated opens.
    drop(t);
    let db_path = fx.home.join("threads").join("threads.sqlite");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "UPDATE meta SET value = '5' WHERE key = 'schema_version'",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE thread_attempts SET model_id = 'v5-selected-only', requested_model = NULL WHERE state = 'completed'",
            [],
        )
        .unwrap();
    }
    for _ in 0..2 {
        let reopened = fx.threads();
        let h = reopened
            .thread_history("payments", None, Some(&tid), false, None, 20)
            .unwrap();
        let migrated = h["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|it| it["kind"] == "attempt" && it["state"] == "completed")
            .expect("migrated attempt");
        assert!(migrated["model_id"].is_null(), "{migrated}");
        assert!(migrated["reported_model"].is_null(), "{migrated}");
        assert_eq!(
            migrated["requested_model"], "v5-selected-only",
            "{migrated}"
        );
    }
}

#[path = "unit/panel_receipts.rs"]
mod panel_receipts;

/// #959: a recorded program whose run ended is its thread's while the thread goes on. The
/// thread runtime answers for its own threads: open, closed once cancelled, none if unknown.
#[test]
fn a_thread_says_whether_it_goes_on_for_the_programs_it_owns() {
    use tamma_workflows::processes::ThreadStates;
    let fx = Fx::new();
    let t = fx.threads();
    let id = root(&fx, &t, true);
    assert_eq!(ThreadStates::is_open(&t, &id), Ok(Some(true)));
    assert_eq!(ThreadStates::is_open(&t, "no-such-thread"), Ok(None));
    ok(
        &t,
        "thread.cancel",
        json!({"thread_id": id, "reason": "done"}),
    );
    assert_eq!(state(&t, &id), "cancelled");
    assert_eq!(ThreadStates::is_open(&t, &id), Ok(Some(false)));
}
