//! Epic D9 + D1-3 end-to-end daemon test over JSON-RPC — the release demo:
//!
//! 1. verify a signed `tamma-local-export-v1` archive, import it twice (identical receipt)
//!    and reject a tampered archive;
//! 2. inspect a layered role, prompt, document template and workflow with provenance;
//! 3. delegate a worktree child and a multi-family review panel (local launch only);
//! 4. steer and queue the child, force a quota failover and inspect the handoff;
//! 5. restart the daemon while the parent waits and verify the pending approval and the
//!    child wakeup;
//! 6. merge the child's typed outputs back;
//! 7. cancel the remaining branch, preserving dirty edits;
//!
//! and every event the runtime emitted landed in the real store without paths or nulls.
//! Hermetic: scripted provider drivers, a real store, real SQLite thread state, the real D4
//! Action Catalog and real system Git with a clean environment.
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use common::*;
use serde_json::{json, Value};
use tamma_providers::driver::ProviderError;
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::usage::WindowKind;
use tamma_providers::{AmbientEnv, HubConfig};
use tamma_threads::import::builder::{pack, sample};
use tamma_threads::{Faults, TrustedKey};
use tammad::{Client, RunningDaemon};

fn signing_key() -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&[7u8; 32])
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {} failed",
        args.first().copied().unwrap_or("")
    );
}

struct Fx {
    home: Home,
    repo: PathBuf,
    factory: Arc<ScriptedFactory>,
    faults: Arc<Faults>,
}

impl Fx {
    fn new() -> Fx {
        let home = Home::new();
        let repo = tamma_core::paths::canonicalize(home.dir.path())
            .unwrap()
            .join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "user.email", "test@example.invalid"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        std::fs::write(repo.join(".gitignore"), ".tamma/local.toml\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "--no-verify", "-m", "init"]);
        Fx {
            home,
            repo,
            factory: ScriptedFactory::new(),
            faults: Faults::new(),
        }
    }

    async fn start(&self) -> RunningDaemon {
        let mut config = self.home.config();
        config.providers = HubConfig {
            providers_dir: self.home.root.path().join("providers"),
            factory: self.factory.clone(),
            clock: Arc::new(tamma_providers::clock::SystemClock),
            ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
            default_mcp_servers: Vec::new(),
            secrets: None,
            env_secrets: std::sync::Arc::new(tamma_providers::env_secrets::NoKeychain),
            sign_in_keychain: std::sync::Arc::new(tamma_providers::sign_ins::NoKeychainItems),
        };
        config.schedule_tick = None;
        config.threads.auto_drive = false;
        config.threads.faults = self.faults.clone();
        config.threads.trusted_import_keys = vec![TrustedKey {
            key_id: "legacy-exporter-test".into(),
            public_key: signing_key().verifying_key().to_bytes(),
        }];
        tammad::start(config).await.unwrap()
    }

    fn repo_str(&self) -> String {
        self.repo.to_string_lossy().into_owned()
    }
}

async fn call(c: &mut Client, method: &str, params: Value) -> Value {
    c.call(method, params).await.unwrap_or_else(|e| {
        panic!(
            "{method} failed: rpc code {:?}",
            e.rpc()
                .and_then(|r| r.data.as_ref())
                .and_then(|d| d["code"].as_str().map(str::to_owned))
        )
    })
}

async fn stable_err(c: &mut Client, method: &str, params: Value) -> String {
    let e = c.call(method, params).await.unwrap_err();
    let rpc = e
        .rpc()
        .cloned()
        .unwrap_or_else(|| panic!("{method}: not an RPC error"));
    rpc.data
        .as_ref()
        .and_then(|d| d["code"].as_str())
        .unwrap_or("none")
        .to_owned()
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

fn outcome(text: &str) -> tamma_providers::driver::TurnOutcome {
    serde_json::from_value(
        json!({"output": text, "usage": {"input_tokens": 9, "output_tokens": 21}}),
    )
    .unwrap()
}

fn write(p: &Path, body: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

async fn all_events(c: &mut Client) -> Vec<Value> {
    let mut out = Vec::new();
    let mut after = json!("0");
    loop {
        let page = call(
            c,
            "events.replay",
            json!({"after_seq": after, "limit": 128}),
        )
        .await;
        out.extend(page["events"].as_array().unwrap().iter().cloned());
        if page["has_more"] != json!(true) {
            return out;
        }
        after = page["next_after_seq"].clone();
    }
}

async fn thread(c: &mut Client, id: &str) -> Value {
    call(c, "thread.get", json!({"thread_id": id})).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d9_and_legacy_import_release_demo() {
    let fx = Fx::new();
    let repo = fx.repo_str();
    let home_path = fx.home.root.path().to_path_buf();
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    let features = c.ack.clone().unwrap().capabilities.features;
    for f in ["threads", "config"] {
        assert!(features.iter().any(|x| x == f), "{features:?}");
    }

    // Provider accounts across three model families and role chains.
    for p in [
        json!({"instance_id": "claude-work", "driver": "claude", "account": "work", "models": ["claude-opus-5-5"]}),
        json!({"instance_id": "claude-personal", "driver": "claude", "account_home": "isolated", "account": "personal", "models": ["claude-sonnet-5-5"]}),
        json!({"instance_id": "codex-work", "driver": "codex", "account": "work", "models": ["gpt-6.2-astra"]}),
        json!({"instance_id": "gemini-work", "driver": "gemini", "account": "work", "models": ["gemini-3-pro"]}),
    ] {
        call(&mut c, "provider.account.register", p).await;
    }
    let both = json!([{"instance_id": "claude-work", "model": "claude-opus-5-5"}, {"instance_id": "claude-personal", "model": "claude-sonnet-5-5"}, {"instance_id": "codex-work", "model": "gpt-6.2-astra"}]);
    for (id, role, entries) in [
        ("orc", "orchestrator", both.clone()),
        ("impl", "implementer", both.clone()),
        ("arch", "architect", both.clone()),
        (
            "review",
            "reviewer",
            json!([{"instance_id": "claude-work", "model": "claude-opus-5-5"}, {"instance_id": "codex-work", "model": "gpt-6.2-astra"}, {"instance_id": "gemini-work", "model": "gemini-3-pro"}]),
        ),
    ] {
        call(
            &mut c,
            "provider.routing.chain.set",
            json!({"chain": {"id": id, "scope": {"role": role}, "entries": entries}}),
        )
        .await;
    }

    // 1. Signed legacy import: verify, import twice, reject tampering.
    let archive = home_path.join("tamma-local-export-v1.tar.gz");
    std::fs::write(
        &archive,
        sample("exp-demo-1").build(&signing_key(), "legacy-exporter-test"),
    )
    .unwrap();
    let archive = archive.to_string_lossy().into_owned();
    let dry = call(
        &mut c,
        "import.legacy_v1",
        json!({"archive_path": archive, "dry_run": true}),
    )
    .await;
    assert_eq!(dry["verified"], true);
    let first = call(&mut c, "import.legacy_v1", json!({"archive_path": archive})).await;
    let second = call(&mut c, "import.legacy_v1", json!({"archive_path": archive})).await;
    assert_eq!(first["replayed"], false);
    assert_eq!(second["replayed"], true);
    assert_eq!(first["counts"], second["counts"]);
    assert_eq!(first["source_map_digest"], second["source_map_digest"]);
    assert_eq!(
        first["reauth"].as_array().unwrap().len(),
        2,
        "secrets become re-auth items"
    );
    let mut entries = sample("exp-demo-2").entries(&signing_key(), "legacy-exporter-test");
    let docs = entries
        .iter_mut()
        .find(|(p, _)| p == "components/documents.json")
        .unwrap();
    docs.1 = String::from_utf8(docs.1.clone())
        .unwrap()
        .replace("Unify", "Fork")
        .into_bytes();
    let bad = home_path.join("tampered.tar.gz");
    std::fs::write(&bad, pack(&entries)).unwrap();
    assert_eq!(
        stable_err(
            &mut c,
            "import.legacy_v1",
            json!({"archive_path": bad.to_string_lossy()})
        )
        .await,
        "IMPORT.CHECKSUM_MISMATCH"
    );
    let status = call(&mut c, "import.status", json!({})).await;
    assert_eq!(
        status["imports"].as_array().unwrap().len(),
        1,
        "the tampered archive committed nothing"
    );

    // 2. Layered catalog with provenance (builtin → global → repo → local).
    write(
        &fx.repo.join(".tamma/templates/documents/plan.md"),
        "# Plan: {{title}}\n\n{{body}}\n",
    );
    call(
        &mut c,
        "config.set_local",
        json!({"repo_path": repo, "path": "config.autonomy", "value": 80}),
    )
    .await;
    let prov = |path: &'static str| json!({"repo_path": repo, "path": path});
    let role = call(
        &mut c,
        "config.provenance",
        prov("roles.release-captain.display_name"),
    )
    .await;
    assert_eq!(
        role["winning_layer"], "global",
        "imported role materialized into the global layer"
    );
    let prompt = call(
        &mut c,
        "config.provenance",
        prov("prompts.roles/release-captain"),
    )
    .await;
    assert_eq!(prompt["winning_layer"], "global");
    assert_eq!(
        call(&mut c, "config.provenance", prov("documents.plan")).await["winning_layer"],
        "repo"
    );
    assert_eq!(
        call(&mut c, "config.provenance", prov("config.autonomy")).await["winning_layer"],
        "local"
    );
    assert_eq!(
        call(
            &mut c,
            "config.provenance",
            prov("roles.reviewer.max_turns")
        )
        .await["winning_layer"],
        "builtin"
    );
    let layers = call(&mut c, "config.layers", json!({"repo_path": repo})).await;
    assert_eq!(layers["layers"].as_array().unwrap().len(), 4);
    assert_eq!(
        call(
            &mut c,
            "config.validate",
            json!({"repo_path": repo, "content": "[governance]\nmin_autonomy = -1\n"})
        )
        .await["valid"],
        false
    );

    // 3. A root thread, a worktree child and a multi-family panel.
    let root = call(
        &mut c,
        "thread.create",
        json!({"title": "Payments", "role": "orc", "repo_path": repo, "project_id": "payments"}),
    )
    .await;
    let parent = root["thread_id"].as_str().unwrap().to_owned();
    assert_eq!(thread(&mut c, &parent).await["thread"]["thread_id"], parent);
    let d = call(&mut c, "thread.delegate", json!({"parent_thread_id": parent, "role": "developer", "task": "Implement the ledger", "isolation": "worktree"})).await;
    assert_eq!(d["launch"], "local");
    let child = d["thread"]["thread_id"].as_str().unwrap().to_owned();
    let wt = PathBuf::from(d["thread"]["worktree_path"].as_str().unwrap());
    assert!(wt.join("README.md").exists());
    // A stored root association survives removal of the original workflow row.
    let thread_catalog =
        rusqlite::Connection::open(fx.home.root.path().join("threads/threads.sqlite")).unwrap();
    let archived = "archived-payment-run";
    assert_eq!(
        thread_catalog
            .execute(
                "UPDATE threads SET root_workflow_id=?1 WHERE thread_id=?2",
                rusqlite::params![archived, child],
            )
            .unwrap(),
        1
    );
    let linked = call(&mut c, "worktree.list", json!({"repo_path":repo})).await;
    let row = linked["worktrees"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["thread_id"] == child)
        .unwrap();
    assert_eq!(row["project_id"], "payments");
    assert_eq!(row["worktree_id"], d["thread"]["worktree_id"]);
    assert_eq!(row["run_id"], archived);
    assert_eq!(
        stable_err(
            &mut c,
            "thread.delegate",
            json!({"parent_thread_id": parent, "role": "tester", "task": "x", "runner": "ci"})
        )
        .await,
        "DELEGATION.CI_DISPATCH_FORBIDDEN"
    );

    let panel = call(
        &mut c,
        "thread.panel",
        json!({"parent_thread_id": parent, "subject": "PR #42 ledger"}),
    )
    .await;
    let fams: Vec<String> = panel["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["family"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(fams, ["anthropic", "openai"]);
    for m in panel["members"].as_array().unwrap() {
        fx.factory
            .account(m["provider_instance_id"].as_str().unwrap())
            .next_turn(outcome(r#"{"verdict": "approve", "findings": []}"#));
        call(&mut c, "thread.drive", json!({"thread_id": m["thread_id"]})).await;
    }

    // 4. Steer + queue, then a quota failover mid-thread with an inspectable handoff.
    let s = call(
        &mut c,
        "thread.steer",
        json!({"thread_id": child, "text": "Use integer cents"}),
    )
    .await;
    assert_eq!(s["parent_tokens"], 0);
    call(
        &mut c,
        "thread.queue",
        json!({"thread_id": child, "text": "Add the reconciliation job"}),
    )
    .await;
    fx.factory
        .account("claude-work")
        .next_turn(outcome(r#"{"documents": [{"type": "plan", "title": "Ledger plan", "body": {"steps": ["schema", "posting"]}}]}"#));
    fx.factory
        .account("claude-work")
        .fail_next_turn(ProviderError::quota(
            "weekly",
            WindowKind::Weekly,
            Some(now_ms() + 86_400_000),
        ));
    call(&mut c, "thread.drive", json!({"thread_id": child})).await;
    let g = thread(&mut c, &child).await;
    assert_eq!(g["thread"]["work_state"], "completed");
    assert_ne!(g["thread"]["provider_instance_id"], "claude-work");
    let last = g["attempts"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["switched_from"], "claude-work");
    assert!(last["handoff"]["strategy"].is_string());
    let brief = fx
        .factory
        .account("claude-work")
        .requests()
        .into_iter()
        .find(|r| r.input.contains("Implement the ledger"))
        .unwrap();
    assert!(
        brief.input.contains("[steer] Use integer cents"),
        "the steer landed on the running turn"
    );
    let pctx = thread(&mut c, &parent).await;
    assert_eq!(
        pctx["thread"]["turns"], 0,
        "the parent orc spent no turns on the steer"
    );
    assert!(pctx["context"]
        .as_array()
        .unwrap()
        .iter()
        .any(|x| x["kind"] == "steer_mirror"));

    // 5. Restart while the parent waits on an approval gate.
    let approver = call(&mut c, "thread.delegate", json!({"parent_thread_id": parent, "role": "architect", "task": "Approve the ledger ADR", "requires_approval": true})).await["thread"]["thread_id"]
        .as_str()
        .unwrap()
        .to_owned();
    fx.faults.arm("wake.before_process", 1000);
    call(&mut c, "thread.drive", json!({"thread_id": approver})).await;
    assert_eq!(
        thread(&mut c, &approver).await["thread"]["work_state"],
        "waiting_for_approval"
    );
    drop(c);
    daemon.shutdown().await;
    fx.faults.arm("wake.before_process", 0);

    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    let a = thread(&mut c, &approver).await;
    assert_eq!(
        a["approvals"][0]["state"], "pending",
        "the approval survived the restart"
    );
    let p = thread(&mut c, &parent).await;
    assert_eq!(p["thread"]["work_state"], "waiting_for_children");
    assert!(
        p["context"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"] == "child_notice" && x["payload"]["kind"] == "approval"),
        "the child wakeup was redelivered"
    );
    call(
        &mut c,
        "thread.respond",
        json!({"approval_id": a["approvals"][0]["approval_id"], "decision": "approve"}),
    )
    .await;
    assert_eq!(
        thread(&mut c, &parent).await["thread"]["work_state"],
        "idle"
    );

    // 6. Merge the child's typed outputs back.
    std::fs::write(wt.join("ledger.rs"), "pub fn post() {}\n").unwrap();
    let m = call(&mut c, "thread.merge_back", json!({"thread_id": child})).await;
    assert_eq!(m["documents"][0]["type"], "plan");
    assert!(m["diff"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f == "ledger.rs"));

    // 7. Cancel the remaining branch; dirty edits are preserved.
    let spike = call(&mut c, "thread.delegate", json!({"parent_thread_id": parent, "role": "implementer", "task": "Spike an alternative", "isolation": "worktree"})).await;
    let spike_wt = PathBuf::from(spike["thread"]["worktree_path"].as_str().unwrap());
    std::fs::write(spike_wt.join("spike.txt"), "unsaved\n").unwrap();
    let cancelled = call(
        &mut c,
        "thread.cancel",
        json!({"thread_id": parent, "reason": "demo complete"}),
    )
    .await;
    let outcomes = cancelled["outcomes"].as_array().unwrap();
    assert!(outcomes.iter().any(
        |o| o["thread_id"] == spike["thread"]["thread_id"] && o["outcome"] == "preserved_dirty"
    ));
    assert!(spike_wt.join("spike.txt").exists());
    let tree = call(&mut c, "thread.tree", json!({"thread_id": parent})).await;
    assert!(tree["threads"].as_i64().unwrap() >= 6);

    // Every runtime event landed in the real store, path- and null-free.
    let events = all_events(&mut c).await;
    let base = home_path.to_string_lossy().to_string();
    let mut types = std::collections::BTreeSet::new();
    for e in &events {
        let ty = e["type"].as_str().unwrap_or_default().to_owned();
        if ty.starts_with("THREAD.")
            || ty.starts_with("SUBTHREAD.")
            || ty.starts_with("PANEL.")
            || ty.starts_with("MIGRATION.")
            || ty.starts_with("CONFIG.")
        {
            let s = e["payload"].to_string();
            assert!(
                !s.contains(&base) && !s.contains(concat!("/", "Users", "/")),
                "{ty} carries a local path"
            );
            assert!(!s.contains(":null"), "{ty} carries a null");
            types.insert(ty);
        }
    }
    for expected in [
        "MIGRATION.IMPORT.COMPLETED",
        "MIGRATION.IMPORT.FAILED",
        "CONFIG.CHANGE.APPLIED",
        "THREAD.DELEGATION.ADMITTED",
        "THREAD.PROVIDER.SWITCHED",
        "THREAD.INTERVENTION.MIRRORED",
        "THREAD.PARENT.WOKEN",
        "THREAD.TRANSFER.COMMITTED",
        "THREAD.CANCEL.SETTLED",
        "PANEL.REVIEW.SETTLED",
        "SUBTHREAD.SPAWN.RECORDED",
        "SUBTHREAD.STEER.SUBMITTED",
    ] {
        assert!(types.contains(expected), "store is missing {expected}");
    }
    drop(c);
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_drive_runs_children_on_the_blocking_pool_and_wakes_the_parent() {
    let fx = Fx::new();
    let mut config = fx.home.config();
    config.providers = HubConfig {
        providers_dir: fx.home.root.path().join("providers"),
        factory: fx.factory.clone(),
        clock: Arc::new(tamma_providers::clock::SystemClock),
        ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
        default_mcp_servers: Vec::new(),
        secrets: None,
        env_secrets: std::sync::Arc::new(tamma_providers::env_secrets::NoKeychain),
        sign_in_keychain: std::sync::Arc::new(tamma_providers::sign_ins::NoKeychainItems),
    };
    config.schedule_tick = None;
    let daemon = tammad::start(config).await.unwrap();
    let mut c = client(&daemon).await;
    call(&mut c, "provider.account.register", json!({"instance_id": "claude-work", "driver": "claude", "account": "work", "models": ["claude-opus-5-5"]})).await;
    call(&mut c, "provider.routing.chain.set", json!({"chain": {"id": "plan", "scope": {"role": "planner"}, "entries": [{"instance_id": "claude-work", "model": "claude-opus-5-5"}]}})).await;
    let parent = call(&mut c, "thread.create", json!({"title": "Background"})).await["thread_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let child = call(
        &mut c,
        "thread.delegate",
        json!({"parent_thread_id": parent, "role": "planner", "task": "Plan"}),
    )
    .await["thread"]["thread_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut settled = false;
    for _ in 0..200 {
        if thread(&mut c, &parent).await["thread"]["work_state"] == "idle" {
            settled = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(
        settled,
        "the background drive completed the child and woke the parent"
    );
    assert_eq!(
        thread(&mut c, &child).await["thread"]["work_state"],
        "completed"
    );
    drop(c);
    daemon.shutdown().await;
}

#[tokio::test]
async fn messaging_daemon_routes_preserve_user_provenance() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    let id = call(
        &mut c,
        "thread.create",
        json!({"title":"Local thread","project_id":"test"}),
    )
    .await["thread_id"]
        .clone();
    let idle = call(
        &mut c,
        "thread.wait",
        json!({"thread_id":id,"timeout_ms":1000}),
    )
    .await;
    assert_eq!(idle["timed_out"], false);
    call(
        &mut c,
        "thread.send",
        json!({"thread_id":id,"text":"local message"}),
    )
    .await;
    let transcript = call(&mut c, "thread.messages", json!({"thread_id":id})).await;
    assert_eq!(transcript["messages"][0]["sender_kind"], "user");
    assert_eq!(
        stable_err(
            &mut c,
            "thread.send",
            json!({"thread_id":id,"text":"invalid","agent_token":"bad"})
        )
        .await,
        "AGENT_TOKEN_INVALID"
    );
    daemon.shutdown().await;
}

#[path = "common/fake_provider.rs"]
mod fake_provider;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn project_conversation_fork_review_and_merge() {
    let fx = Fx::new();
    let mut cfg = fx.home.config();
    cfg.threads.auto_drive = false;
    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;
    let other = fx.home.dir.path().join("other");
    std::fs::create_dir(&other).unwrap();
    git(&other, &["init", "-q"]);
    call(&mut c, "project.add", json!({"path":other})).await;
    let project = call(&mut c, "project.add", json!({"path":fx.repo})).await;
    let id = project["project_id"].as_str().unwrap();
    assert_eq!(project["name"], "repo");
    assert!(c
        .call("project.add", json!({"path":fx.home.dir.path()}))
        .await
        .is_err());
    assert_eq!(
        call(&mut c, "project.add", json!({"path":fx.repo})).await["project_id"],
        id
    );
    // This project works in its own folder (`local`), so children merge back into it.
    call(
        &mut c,
        "config.set_local",
        json!({"repo_path":fx.repo,"scope":"runtime","path":"project.thread_mode","value":"local"}),
    )
    .await;
    fake_provider::register(
        &mut c,
        fx.home.dir.path(),
        json!([
            {"match":"Implement fixture edit","files":{"child.txt":"from child"}},
            {"match":"","files":{}}
        ]),
    )
    .await;
    fake_provider::rank_project(
        &mut c,
        id,
        json!([{"instance_id":"fixture","model":"fixture-model"}]),
    )
    .await;
    call(
        &mut c,
        "orc.chat",
        json!({"project_id":id,"text":"Start conversation"}),
    )
    .await;
    let chat_calls = fake_provider::calls(fx.home.dir.path());
    assert!(chat_calls.iter().any(|c| c["cwd"] != json!(fx.repo)
        && c["cwd"].as_str().is_some_and(|cwd| Path::new(cwd)
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("orc-")))
        && c["prompt"]
            .as_str()
            .is_some_and(|prompt| prompt.contains(id))));
    let roots = call(&mut c, "thread.list", json!({"project_id":id})).await;
    assert_eq!(roots["threads"].as_array().unwrap().len(), 1);
    let parent = &roots["threads"][0]["thread_id"];
    let child=call(&mut c,"thread.delegate",json!({"parent_thread_id":parent,"fork_from":parent,"role":"coder","task":"Implement fixture edit","isolation":"worktree","confirmed":true})).await;
    let child = &child["thread"];
    let wt = PathBuf::from(child["worktree_path"].as_str().unwrap());
    let thread = &child["thread_id"];
    call(&mut c, "thread.drive", json!({"thread_id":thread})).await;
    assert!(fake_provider::calls(fx.home.dir.path())
        .iter()
        .any(|c| c["cwd"] == json!(wt)));
    assert_eq!(
        std::fs::read_to_string(wt.join("child.txt")).unwrap(),
        "from child"
    );
    assert!(!fx.repo.join("child.txt").exists());
    let events = all_events(&mut c).await;
    assert!(events
        .iter()
        .any(|e| e["type"] == "PROJECT.REGISTRATION.RECORDED" && e["payload"]["project_id"] == id));
    let cp = events
        .iter()
        .find(|e| {
            e["type"] == "CHECKPOINT.CAPTURE.SUCCEEDED"
                && e["payload"]["state"] == "sealed"
                && e["payload"]["thread_id"] == *thread
        })
        .unwrap();
    let diff = call(
        &mut c,
        "worktree.diff",
        json!({"checkpoint_id":cp["payload"]["checkpoint_id"]}),
    )
    .await;
    assert!(diff.to_string().contains("from child"), "{diff}");
    // The parent is the person's own checkout: merging back never writes there, even when it
    // has uncommitted edits. The work waits on the child's branch.
    std::fs::write(fx.repo.join("README.md"), "an unsaved edit\n").unwrap();
    let receipt = call(&mut c, "thread.merge_back", json!({"thread_id":thread})).await;
    assert_eq!(receipt["diff"]["files"][0], "child.txt");
    assert_eq!(receipt["diff"]["landing"], "ready_to_merge", "{receipt}");
    assert!(!fx.repo.join("child.txt").exists());
    assert_eq!(
        std::fs::read_to_string(fx.repo.join("README.md")).unwrap(),
        "an unsaved edit\n"
    );
    let branch = receipt["diff"]["branch"].as_str().unwrap();
    git(
        &fx.repo,
        &["cat-file", "-e", &format!("{branch}:child.txt")],
    );
    assert_eq!(
        call(&mut c, "thread.merge_back", json!({"thread_id":thread})).await["replayed"],
        true
    );
    call(
        &mut c,
        "project.rename",
        json!({"project_id":id,"name":"Changed"}),
    )
    .await;
    assert_eq!(
        call(&mut c, "project.add", json!({"path":fx.repo})).await["name"],
        "Changed"
    );
    call(&mut c, "project.remove", json!({"project_id":id})).await;
    assert!(fx.repo.join(".git").exists());
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_project_thread_works_in_the_orch_worktree() {
    let fx = Fx::new();
    let mut cfg = fx.home.config();
    cfg.threads.auto_drive = false;
    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;
    let project = call(&mut c, "project.add", json!({"path":fx.repo})).await;
    let id = project["project_id"].as_str().unwrap();
    fake_provider::register(&mut c, fx.home.dir.path(), json!([{"match":"","files":{}}])).await;
    fake_provider::rank_project(
        &mut c,
        id,
        json!([{"instance_id":"fixture","model":"fixture-model"}]),
    )
    .await;
    call(&mut c, "orc.chat", json!({"project_id":id,"text":"Hello"})).await;

    // One Tamma worktree for the project: the orch's. The project thread has none of its own.
    let roots = call(&mut c, "thread.list", json!({"project_id":id})).await;
    let root = roots["threads"][0].clone();
    assert_eq!(root["workspace_mode"], "orch", "{root}");
    let orch = PathBuf::from(root["worktree_path"].as_str().unwrap());
    assert_ne!(orch, fx.repo);
    assert!(
        orch.file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("orc-")),
        "{}",
        orch.display()
    );
    let trees = call(&mut c, "worktree.list", json!({})).await;
    let trees = trees["worktrees"].as_array().unwrap();
    assert_eq!(trees.len(), 1, "{trees:?}");
    assert_eq!(trees[0]["worktree_path"], json!(orch));

    // Its own turn runs there.
    let thread = &root["thread_id"];
    call(
        &mut c,
        "thread.send",
        json!({"thread_id":thread,"text":"Look around"}),
    )
    .await;
    call(&mut c, "thread.drive", json!({"thread_id":thread})).await;
    let calls = fake_provider::calls(fx.home.dir.path());
    let turn = calls
        .iter()
        .rev()
        .find(|t| {
            t["prompt"]
                .as_str()
                .is_some_and(|p| p.contains("Look around"))
        })
        .expect("the project thread's turn ran");
    assert_eq!(turn["cwd"], json!(orch), "{turn}");

    // A child it delegates is stacked on the orch worktree's commit.
    let child = call(
        &mut c,
        "thread.delegate",
        json!({"parent_thread_id":thread,"role":"coder","task":"Edit","confirmed":true}),
    )
    .await;
    let wt = PathBuf::from(child["thread"]["worktree_path"].as_str().unwrap());
    let head = |p: &Path| {
        String::from_utf8(
            std::process::Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(p)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
    };
    assert_eq!(head(&wt), head(&orch));
    daemon.shutdown().await;
}

#[path = "threads/review_feedback.rs"]
mod review_feedback;

/// The event store is never deleted (`docs/architecture/EVENT-SOURCING-AND-WORKFLOWS.md`):
/// removing a project leaves every event, including every event tagged with that project.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn removing_a_project_keeps_every_event_of_it() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    let project = call(&mut c, "project.add", json!({"path":fx.repo})).await;
    let id = project["project_id"].as_str().unwrap().to_owned();
    call(
        &mut c,
        "project.rename",
        json!({"project_id":id,"name":"Kept"}),
    )
    .await;
    let db = fx.home.root.db_path();
    let read = |db: &Path| -> (Vec<(i64, String)>, i64) {
        let conn =
            rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap();
        let mut stmt = conn
            .prepare("SELECT seq, event_id FROM dcb_events ORDER BY seq")
            .unwrap();
        let events = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let tagged = conn
            .query_row(
                "SELECT count(*) FROM dcb_event_tags WHERE tag_key = 'projectId' AND tag_value = ?1",
                [&id],
                |r| r.get(0),
            )
            .unwrap();
        (events, tagged)
    };
    let (before, tagged_before) = read(&db);
    assert!(tagged_before > 0, "the project has events of its own");
    call(&mut c, "project.remove", json!({"project_id":id})).await;
    daemon.shutdown().await;
    let (after, tagged_after) = read(&db);
    let missing: Vec<_> = before.iter().filter(|e| !after.contains(e)).collect();
    assert!(
        missing.is_empty(),
        "removing a project deleted events: {missing:?}"
    );
    assert!(
        tagged_after >= tagged_before,
        "{tagged_after} < {tagged_before}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn thread_tree_and_wait_resolve_workflow_run_ids_with_linked_threads_and_scope_checks() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;

    let started = call(
        &mut c,
        "workflow.start",
        json!({
            "definition_id": "adl.plan",
            "project_id": "proj-alpha",
            "title": "Alpha Plan",
            "brief": "Plan alpha",
            "dry_run": true,
        }),
    )
    .await;
    let wf_id = started["workflow_id"].as_str().unwrap().to_owned();

    // Create a durable thread linked to `wf_id` via `root_workflow_id`.
    let linked = call(
        &mut c,
        "thread.create",
        json!({"title": "Linked alpha worker", "project_id": "proj-alpha", "role": "researcher"}),
    )
    .await;
    let linked_id = linked["thread_id"]
        .as_str()
        .or_else(|| linked["thread"]["thread_id"].as_str())
        .unwrap_or_else(|| panic!("unexpected thread.create response: {linked}"))
        .to_owned();
    let threads_db = fx.home.root.path().join("threads/threads.sqlite");
    {
        let conn = rusqlite::Connection::open(&threads_db).unwrap();
        conn.execute(
            "UPDATE threads SET root_workflow_id = ?1 WHERE thread_id = ?2",
            rusqlite::params![wf_id, linked_id],
        )
        .unwrap();
    }

    // `thread.tree` on the workflow id returns stages + linked durable thread.
    let tree = call(&mut c, "thread.tree", json!({"thread_id": wf_id})).await;
    assert_eq!(tree["kind"], "workflow");
    assert_eq!(tree["workflow_id"], wf_id);
    assert_eq!(tree["root"]["thread_id"], wf_id);
    assert_eq!(tree["root"]["title"], "Alpha Plan");
    let children = tree["root"]["children"].as_array().unwrap();
    assert!(
        children.iter().any(|ch| ch["stage_id"] == "plan"),
        "missing stage child: {tree}"
    );
    assert!(
        children.iter().any(|ch| ch["thread_id"] == linked_id),
        "missing linked durable thread: {tree}"
    );
    assert_eq!(
        tree["threads"].as_u64().unwrap() as usize,
        1 + children.len()
    );

    // `thread.wait` on the workflow id settles immediately for the completed dry-run.
    let wait = call(
        &mut c,
        "thread.wait",
        json!({"thread_id": wf_id, "timeout_ms": 1000}),
    )
    .await;
    assert_eq!(wait["timed_out"], false);
    assert_eq!(wait["kind"], "workflow");
    assert_eq!(wait["workflow_id"], wf_id);
    assert_eq!(wait["work_state"], "completed");

    // Cross-project agent token gets the EXACT same NotFound error for an existing workflow in
    // another project as for a nonexistent id (no workflow existence oracle).
    let other_thread = call(
        &mut c,
        "thread.create",
        json!({"title": "Beta thread", "project_id": "proj-beta", "role": "developer"}),
    )
    .await;
    let other_id = other_thread["thread_id"]
        .as_str()
        .or_else(|| other_thread["thread"]["thread_id"].as_str())
        .unwrap_or_else(|| panic!("unexpected thread.create response: {other_thread}"))
        .to_owned();
    let hash_token = |raw: &str| {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(raw.as_bytes()))
    };
    let beta_token = "beta-agent-token-for-scope-check";
    let alpha_token = "alpha-agent-token-for-scope-check";
    {
        let conn = rusqlite::Connection::open(&threads_db).unwrap();
        conn.execute(
            "INSERT INTO agent_tokens (token_hash, thread_id, attempt_id, project_id, hop, expires_at)
             VALUES (?1, ?2, 'att-beta', 'proj-beta', 0, unixepoch() + 3600)",
            rusqlite::params![hash_token(beta_token), other_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO agent_tokens (token_hash, thread_id, attempt_id, project_id, hop, expires_at)
             VALUES (?1, ?2, 'att-alpha', 'proj-alpha', 0, unixepoch() + 3600)",
            rusqlite::params![hash_token(alpha_token), linked_id],
        )
        .unwrap();
    }
    for method in ["thread.tree", "thread.wait"] {
        let existing_params = if method == "thread.wait" {
            json!({"thread_id": wf_id, "timeout_ms": 1000, "agent_token": beta_token})
        } else {
            json!({"thread_id": wf_id, "agent_token": beta_token})
        };
        let missing_params = if method == "thread.wait" {
            json!({"thread_id": "wf-does-not-exist", "timeout_ms": 1000, "agent_token": beta_token})
        } else {
            json!({"thread_id": "wf-does-not-exist", "agent_token": beta_token})
        };
        let cross_err = c.call(method, existing_params).await.unwrap_err();
        let missing_err = c.call(method, missing_params).await.unwrap_err();
        let cross_rpc = cross_err.rpc().unwrap();
        let missing_rpc = missing_err.rpc().unwrap();
        assert_eq!(
            cross_rpc.kind(),
            Some(tamma_core::ErrorCode::NotFound),
            "{method}: {cross_rpc:?}"
        );
        assert_eq!(cross_rpc.kind(), missing_rpc.kind(), "{method}");
        assert_eq!(cross_rpc.data, missing_rpc.data, "{method}");
    }

    // Invalid or empty `agent_token` on a workflow id must propagate auth failure (never
    // fall back to unscoped user or mask AGENT_TOKEN_INVALID as NotFound).
    for (method, params, expected_code) in [
        (
            "thread.wait",
            json!({"thread_id": wf_id, "timeout_ms": 1000, "agent_token": "bogus-token"}),
            "AGENT_TOKEN_INVALID",
        ),
        (
            "thread.tree",
            json!({"thread_id": wf_id, "agent_token": "bogus-token"}),
            "AGENT_TOKEN_INVALID",
        ),
        (
            "thread.wait",
            json!({"thread_id": wf_id, "timeout_ms": 1000, "agent_token": ""}),
            tammad::CODE_AGENT_FORBIDDEN,
        ),
    ] {
        let err = c.call(method, params).await.unwrap_err();
        let rpc = err.rpc().unwrap();
        assert_eq!(
            rpc.data
                .as_ref()
                .and_then(|d| d.get("code"))
                .and_then(Value::as_str),
            Some(expected_code),
            "{method}: {rpc:?}"
        );
    }

    // Cross-project linked root or child threads under `wf_id` must NEVER leak to a
    // `proj-alpha` scoped caller in `workflow_linked_trees` / `thread.tree`.
    let rogue_root = call(
        &mut c,
        "thread.create",
        json!({"title": "Secret beta root", "project_id": "proj-beta", "role": "developer"}),
    )
    .await;
    let rogue_root_id = rogue_root["thread_id"].as_str().unwrap().to_owned();
    let rogue_child = call(
        &mut c,
        "thread.create",
        json!({"title": "Secret beta child", "project_id": "proj-beta", "role": "reviewer"}),
    )
    .await;
    let rogue_child_id = rogue_child["thread_id"].as_str().unwrap().to_owned();
    {
        let conn = rusqlite::Connection::open(&threads_db).unwrap();
        conn.execute(
            "UPDATE threads SET root_workflow_id = ?1 WHERE thread_id = ?2",
            rusqlite::params![wf_id, rogue_root_id],
        )
        .unwrap();
        conn.execute(
            "UPDATE threads SET parent_thread_id = ?1, root_thread_id = ?1, root_workflow_id = ?2 WHERE thread_id = ?3",
            rusqlite::params![linked_id, wf_id, rogue_child_id],
        )
        .unwrap();
    }
    let alpha_tree = call(
        &mut c,
        "thread.tree",
        json!({"thread_id": wf_id, "agent_token": alpha_token}),
    )
    .await;
    let serialized = alpha_tree.to_string();
    assert!(serialized.contains(&linked_id), "{serialized}");
    assert!(
        !serialized.contains(&rogue_root_id)
            && !serialized.contains(&rogue_child_id)
            && !serialized.contains("Secret beta"),
        "cross-project thread leaked in workflow tree: {serialized}"
    );

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_pid_cannot_bypass_thread_wait_gate_for_workflows() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut setup = client(&daemon).await;

    let started = call(
        &mut setup,
        "workflow.start",
        json!({
            "definition_id": "adl.plan",
            "project_id": "proj-alpha",
            "title": "Alpha Plan",
            "brief": "Plan alpha",
            "dry_run": true,
        }),
    )
    .await;
    let wf_id = started["workflow_id"].as_str().unwrap().to_owned();

    // Also seed a projected-only workflow in the event store.
    call(
        &mut setup,
        "command.submit",
        json!({
            "command_id": tamma_core::CommandId::generate().to_string(),
            "events": [{
                "type": "WORKFLOW.START.COMPLETED",
                "payload": {"workflow_id": "wf-projected-secret", "status": "waiting", "title": "Secret"},
                "tags": [{"key": "workflowId", "value": "wf-projected-secret"}],
            }],
        }),
    )
    .await;

    // Register this test process as an agent PID so peer_is_agent() returns true for local peers.
    let _agent_guard = daemon.agent_pids().register(std::process::id());
    let mut agent = Client::connect_and_hello(daemon.endpoint(), "agent-peer")
        .await
        .unwrap();

    for target in [wf_id.as_str(), "wf-projected-secret"] {
        for (params, expected_code) in [
            (
                json!({"thread_id": target, "timeout_ms": 1000}),
                tammad::CODE_AGENT_FORBIDDEN,
            ),
            (
                json!({"thread_id": target, "timeout_ms": 1000, "agent_token": ""}),
                tammad::CODE_AGENT_FORBIDDEN,
            ),
            (
                json!({"thread_id": target, "timeout_ms": 1000, "agent_token": "expired-or-bogus"}),
                "AGENT_TOKEN_INVALID",
            ),
        ] {
            let err = agent.call("thread.wait", params.clone()).await.unwrap_err();
            let rpc = err.rpc().unwrap();
            assert_eq!(
                rpc.data
                    .as_ref()
                    .and_then(|d| d.get("code"))
                    .and_then(Value::as_str),
                Some(expected_code),
                "target={target} params={params}: {rpc:?}"
            );
        }
    }

    drop(_agent_guard);
    drop(agent);
    drop(setup);
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn thread_wait_on_running_workflows_exits_promptly_on_daemon_shutdown() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut setup = client(&daemon).await;

    // 1. A workflow row stuck in `running` inside workflows.sqlite.
    let started = call(
        &mut setup,
        "workflow.start",
        json!({
            "definition_id": "adl.plan",
            "project_id": "proj-alpha",
            "title": "Running workflow",
            "brief": "Plan",
            "dry_run": true,
        }),
    )
    .await;
    let wf_id = started["workflow_id"].as_str().unwrap().to_owned();
    let workflows_db = fx.home.root.path().join("workflows/workflows.sqlite");
    {
        let conn = rusqlite::Connection::open(&workflows_db).unwrap();
        conn.execute(
            "UPDATE workflows SET status = 'running' WHERE workflow_id = ?1",
            [&wf_id],
        )
        .unwrap();
    }

    // 2. A projected-only workflow row in `running` inside the event store.
    call(
        &mut setup,
        "command.submit",
        json!({
            "command_id": tamma_core::CommandId::generate().to_string(),
            "events": [{
                "type": "WORKFLOW.START.COMPLETED",
                "payload": {"workflow_id": "wf-proj-running", "status": "running", "title": "Projected"},
                "tags": [{"key": "workflowId", "value": "wf-proj-running"}],
            }],
        }),
    )
    .await;

    let mut c1 = client(&daemon).await;
    let mut c2 = client(&daemon).await;
    let wf_id_clone = wf_id.clone();
    let wait_live = tokio::spawn(async move {
        c1.call(
            "thread.wait",
            json!({"thread_id": wf_id_clone, "timeout_ms": 600_000}),
        )
        .await
    });
    let wait_proj = tokio::spawn(async move {
        c2.call(
            "thread.wait",
            json!({"thread_id": "wf-proj-running", "timeout_ms": 600_000}),
        )
        .await
    });

    // Give both long-polls a moment to enter their wait loops, then trigger daemon shutdown.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let started_shutdown = std::time::Instant::now();
    daemon.shutdown().await;
    let elapsed = started_shutdown.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "daemon shutdown stalled on thread.wait: {elapsed:?}"
    );
    let r1 = tokio::time::timeout(std::time::Duration::from_secs(3), wait_live)
        .await
        .expect("live workflow wait did not exit on shutdown")
        .unwrap();
    let r2 = tokio::time::timeout(std::time::Duration::from_secs(3), wait_proj)
        .await
        .expect("projected workflow wait did not exit on shutdown")
        .unwrap();
    assert!(
        r1.is_err(),
        "expected shutdown error/close for live wait: {r1:?}"
    );
    assert!(
        r2.is_err(),
        "expected shutdown error/close for projected wait: {r2:?}"
    );
}
