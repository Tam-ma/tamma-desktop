//! Every event the thread runtime emits must be accepted by the real `tamma-store` (type
//! grammar, tag rules, projection contracts), carry no nulls (merge-patch safety), no local
//! paths and no secrets, and the desktop-projected `SUBTHREAD.*` / `CONFIG.*` events must
//! carry the fields `projection.ts` reads.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{ok, signing_key, Fx};
use serde_json::{json, Value};
use tamma_providers::driver::ProviderError;
use tamma_providers::usage::WindowKind;

fn has_null(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Array(a) => a.iter().any(has_null),
        Value::Object(o) => o.values().any(has_null),
        _ => false,
    }
}

#[test]
fn every_emitted_event_is_accepted_by_the_store() {
    let fx = Fx::new();
    let t = fx.threads();
    let repo = fx.repo_str();
    let outcome = |text: &str| -> tamma_providers::driver::TurnOutcome {
        serde_json::from_value(
            json!({"output": text, "usage": {"input_tokens": 5, "output_tokens": 7}}),
        )
        .unwrap()
    };

    // Import (success + failure).
    let archive = fx.base.join("export.tar.gz");
    std::fs::write(
        &archive,
        tamma_threads::import::builder::sample("exp-contract")
            .build(&signing_key(), "legacy-exporter-test"),
    )
    .unwrap();
    let imp = ok(
        &t,
        "import.legacy_v1",
        json!({"archive_path": archive.to_string_lossy()}),
    );
    let req = imp["reauth"][0]["requirement_id"].clone();
    ok(&t, "import.reauth.complete", json!({"requirement_id": req}));
    std::fs::write(fx.base.join("bad.tar.gz"), b"junk").unwrap();
    assert!(t
        .call(
            "import.legacy_v1",
            "test",
            json!({"archive_path": fx.base.join("bad.tar.gz").to_string_lossy()})
        )
        .is_err());

    // Config (success + failure) and a pinned workflow.
    ok(
        &t,
        "config.set_local",
        json!({"repo_path": repo, "path": "config.autonomy", "value": 80}),
    );
    assert!(t
        .call(
            "config.set_local",
            "test",
            json!({"repo_path": repo, "path": "governance.min_autonomy", "value": -1})
        )
        .is_err());
    // A project's repository list, changed by the person (PROJECT.REPOS.RECORDED).
    let visible = tempfile::Builder::new()
        .prefix("tamma-test")
        .tempdir()
        .unwrap();
    let shop = tamma_core::paths::canonicalize(visible.path())
        .unwrap()
        .join("shop");
    std::fs::create_dir_all(shop.join("web")).unwrap();
    common::git(&shop.join("web"), &["init", "-q"]);
    let project = ok(&t, "project.add", json!({"path": shop}))["project_id"].clone();
    ok(
        &t,
        "project.repos.add",
        json!({"project_id": project, "path": shop.join("web")}),
    );

    let root = ok(
        &t,
        "thread.create",
        json!({"title": "Contract", "repo_path": repo, "project_id": "contract"}),
    );
    let parent = root["thread_id"].as_str().unwrap().to_owned();

    // Worktree child with approval, steer, queue, failover, merge-back.
    let child = ok(
        &t,
        "thread.delegate",
        json!({"parent_thread_id": parent, "role": "implementer", "task": "Build", "isolation": "worktree", "requires_approval": true}),
    )["thread"]["thread_id"]
        .as_str()
        .unwrap()
        .to_owned();
    ok(
        &t,
        "thread.steer",
        json!({"thread_id": child, "text": "Use the new ledger"}),
    );
    ok(
        &t,
        "thread.queue",
        json!({"thread_id": child, "text": "Then add tests"}),
    );
    fx.factory.account("claude-work").next_turn(outcome(
        r#"{"documents": [{"type": "plan", "title": "Build plan", "body": {"steps": 2}}]}"#,
    ));
    fx.factory
        .account("claude-work")
        .fail_next_turn(ProviderError::quota(
            "weekly",
            WindowKind::Weekly,
            Some(4_102_444_800_000),
        ));
    ok(&t, "thread.drive", json!({"thread_id": child}));
    ok(
        &t,
        "thread.respond",
        json!({"thread_id": child, "decision": "approve"}),
    );
    ok(&t, "thread.merge_back", json!({"thread_id": child}));

    // Panel, interrupt, manual switch, restart recovery and a cancel with a dirty checkout.
    let panel = ok(
        &t,
        "thread.panel",
        json!({"parent_thread_id": parent, "subject": "PR #1"}),
    );
    for m in panel["members"].as_array().unwrap() {
        ok(&t, "thread.drive", json!({"thread_id": m["thread_id"]}));
    }
    let other = ok(
        &t,
        "thread.delegate",
        json!({"parent_thread_id": parent, "role": "implementer", "task": "Spike", "isolation": "worktree", "one_shot": false}),
    );
    let other_id = other["thread"]["thread_id"].as_str().unwrap().to_owned();
    ok(
        &t,
        "thread.interrupt",
        json!({"thread_id": other_id, "text": "Different approach"}),
    );
    ok(
        &t,
        "thread.switch_provider",
        json!({"thread_id": other_id, "instance_id": "codex-work"}),
    );
    fx.faults.arm("drive.before_turn", 1);
    ok(&t, "thread.drive", json!({"thread_id": other_id}));
    t.recover().unwrap();
    std::fs::write(
        std::path::Path::new(other["thread"]["worktree_path"].as_str().unwrap()).join("wip.txt"),
        "x",
    )
    .unwrap();
    ok(&t, "thread.cancel", json!({"thread_id": other_id}));
    ok(&t, "thread.cancel", json!({"thread_id": parent}));
    assert_eq!(t.outbox_pending().unwrap(), 0, "the outbox drained");

    let rejected = fx.rejected();
    assert!(rejected.is_empty(), "store rejected: {rejected:?}");
    let seen = fx.seen.lock().unwrap();
    let base = fx.base.to_string_lossy().to_string();
    for e in &seen.events {
        let s = e.payload.to_string();
        assert!(!has_null(&e.payload), "{} carries a null", e.event_type);
        assert!(
            !s.contains(&base)
                && !s.contains(concat!("/", "Users", "/"))
                && !s.contains(concat!("/", "home", "/")),
            "{} carries a local path",
            e.event_type
        );
        for (_, v) in &e.tags {
            assert!(
                !v.contains(&base),
                "{} tag carries a local path",
                e.event_type
            );
        }
        match e.event_type.as_str() {
            "SUBTHREAD.SPAWN.RECORDED" | "SUBTHREAD.STATUS.CHANGED" => {
                for k in ["subThreadId", "projectId", "agent", "title", "status"] {
                    assert!(e.payload[k].is_string(), "{} needs `{k}`", e.event_type);
                }
                assert!(matches!(
                    e.payload["status"].as_str(),
                    Some("running" | "waiting" | "error" | "done")
                ));
            }
            "SUBTHREAD.OUTPUT.APPENDED"
            | "SUBTHREAD.STEER.SUBMITTED"
            | "SUBTHREAD.STEER.REPLIED" => {
                assert!(
                    e.payload["subThreadId"].is_string() && e.payload["text"].is_string(),
                    "{}",
                    e.event_type
                );
            }
            "CONFIG.CHANGE.APPLIED" => assert!(e.payload["config"]["roles"].is_object()),
            _ => {}
        }
    }
    let types: std::collections::BTreeSet<&str> =
        seen.events.iter().map(|e| e.event_type.as_str()).collect();
    for expected in [
        "MIGRATION.IMPORT.VERIFIED",
        "MIGRATION.IMPORT.COMPLETED",
        "MIGRATION.IMPORT.FAILED",
        "MIGRATION.EVENT.IMPORTED",
        "MIGRATION.REAUTH.REQUIRED",
        "MIGRATION.REAUTH.COMPLETED",
        "WORKFLOW.IMPORT.PAUSED",
        "CONFIG.IMPORT.COMMITTED",
        "CONFIG.CHANGE.APPLIED",
        "CONFIG.SNAPSHOT.ACTIVATED",
        "CONFIG.VALIDATION.FAILED",
        "THREAD.CREATE.COMMITTED",
        "THREAD.DELEGATION.ADMITTED",
        "THREAD.WORKSPACE.READY",
        "THREAD.STATE.CHANGED",
        "THREAD.ATTEMPT.STARTED",
        "THREAD.TURN.COMPLETED",
        "THREAD.PROVIDER.SWITCHED",
        "THREAD.STEER.APPLIED",
        "THREAD.INTERVENTION.MIRRORED",
        "THREAD.MESSAGE.QUEUED",
        "THREAD.ATTEMPT.SUPERSEDED",
        "THREAD.ATTEMPT.INTERRUPTED",
        "THREAD.CHILD.SIGNALLED",
        "THREAD.PARENT.WOKEN",
        "THREAD.APPROVAL.RESOLVED",
        "THREAD.TRANSFER.COMMITTED",
        "THREAD.CANCEL.REQUESTED",
        "THREAD.CANCEL.SETTLED",
        "PANEL.REVIEW.CREATED",
        "PANEL.REVIEW.SETTLED",
        "SUBTHREAD.SPAWN.RECORDED",
        "SUBTHREAD.STATUS.CHANGED",
        "SUBTHREAD.OUTPUT.APPENDED",
        "SUBTHREAD.STEER.SUBMITTED",
        "SUBTHREAD.STEER.REPLIED",
        "PROJECT.REPOS.RECORDED",
    ] {
        assert!(
            types.contains(expected),
            "scenario never emitted {expected}"
        );
    }
}
