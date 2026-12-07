#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use common::{ok, Fx};
use serde_json::json;
use tamma_workflows::test_command::{CommandAnswer, LintAnswer};

#[test]
fn project_changes_reach_folder_lookup_and_survive_reopening() {
    let fx = Fx::new();
    let t = fx.threads();
    assert_eq!(t.sole_project_path().unwrap(), None);
    let added = ok(&t, "project.add", json!({"path":fx.repo_str()}));
    let id = added["project_id"].as_str().unwrap();
    assert_eq!(t.sole_project_path().unwrap(), Some(fx.repo_str()));
    assert_eq!(t.project_repos(id).unwrap(), vec![fx.repo_str()]);
    ok(
        &t,
        "project.rename",
        json!({"project_id":id,"name":"Renamed"}),
    );
    drop(t);
    let reopened = fx.threads();
    assert_eq!(
        reopened.project_folders().unwrap(),
        vec![(id.into(), "Renamed".into(), fx.repo_str())]
    );
    ok(&reopened, "project.remove", json!({"project_id":id}));
    assert_eq!(reopened.project_path(id).unwrap(), None);
    assert!(reopened.project_folders().unwrap().is_empty());
}

#[test]
fn reasoning_switch_matches_workflow_reader_and_published_event() {
    let fx = Fx::new();
    let t = fx.threads();
    let added = ok(&t, "project.add", json!({"path":fx.repo_str()}));
    let id = &added["project_id"];
    for enabled in [true, false] {
        ok(
            &t,
            "project.jev_reasoning.set",
            json!({"project_id":id,"enabled":enabled}),
        );
        assert_eq!(
            ok(&t, "project.jev_reasoning.get", json!({"project_id":id}))["enabled"],
            enabled
        );
        assert_eq!(
            t.workflow_project_config(&fx.repo).unwrap()["jev_reasoning"],
            enabled
        );
        let events = fx.events_of("PROJECT.JEV_REASONING.CHANGED");
        assert_eq!(
            events.last(),
            Some(&json!({"project_id":id,"projectId":id,"enabled":enabled}))
        );
    }
}

#[test]
fn project_check_confirmation_is_bound_to_the_definition_the_person_saw() {
    let fx = Fx::new();
    let t = fx.threads();
    let manifest = fx.repo.join("Makefile");
    std::fs::write(&manifest, "test:\n\t@echo first\n").unwrap();
    let command = ["make".to_owned(), "test".to_owned()];
    t.set_project_test_command(
        &fx.repo,
        CommandAnswer::Confirmed(&command),
        LintAnswer::Unasked,
    )
    .unwrap();
    let read = || t.workflow_project_config(&fx.repo).unwrap();
    let original = read();
    assert_eq!(original["test_command_confirmed"], json!(command));
    let confirmed = original["test_command_fingerprint"].as_str().unwrap();
    assert_eq!(original["test_command_current_fingerprint"], confirmed);
    std::fs::write(manifest, "test:\n\t@echo second\n").unwrap();
    let changed = read();
    assert_eq!(changed["test_command_fingerprint"], confirmed);
    assert_ne!(changed["test_command_current_fingerprint"], confirmed);
    t.set_project_test_command(&fx.repo, CommandAnswer::Declined, LintAnswer::Unasked)
        .unwrap();
    assert_eq!(read()["test_command_declined"], true);
    t.set_project_test_command(
        &fx.repo,
        CommandAnswer::Confirmed(&command),
        LintAnswer::Unasked,
    )
    .unwrap();
    let renewed = read();
    assert_eq!(renewed["test_command_declined"], false);
    assert_eq!(
        renewed["test_command_fingerprint"],
        changed["test_command_current_fingerprint"]
    );
}

/// The card offers the lint command the project's files configure, with the package manager
/// its lockfile names. The one the person confirms is the project's confirmed lint command,
/// bound to what it runs: once the script changes, every reader of the confirmed commands
/// stops trusting it and the card offers it again.
#[test]
fn a_lint_command_confirmed_on_the_card_is_bound_to_what_it_runs() {
    let fx = Fx::new();
    let t = fx.threads();
    let manifest = fx.repo.join("package.json");
    let scripts = |lint: &str| {
        std::fs::write(
            &manifest,
            json!({"scripts": {"test": "node --test", "lint": lint}}).to_string(),
        )
        .unwrap();
    };
    scripts("node scripts/lint.mjs");
    std::fs::write(fx.repo.join("pnpm-lock.yaml"), "").unwrap();
    let pnpm = if cfg!(windows) { "pnpm.cmd" } else { "pnpm" };
    let read = || t.workflow_project_config(&fx.repo).unwrap();
    let lint = [pnpm, "run", "lint"].map(str::to_owned);
    assert_eq!(read()["lint_candidates"], json!([lint]));
    assert_eq!(read()["test_candidates"][0], json!([pnpm, "run", "test"]));
    let confirmed = |project: &serde_json::Value| {
        project["confirmed_commands"]
            .as_array()
            .unwrap()
            .contains(&json!(lint))
    };

    let test = [pnpm, "run", "test"].map(str::to_owned);
    t.set_project_test_command(
        &fx.repo,
        CommandAnswer::Confirmed(&test),
        LintAnswer::Confirmed(&lint),
    )
    .unwrap();
    let project = read();
    assert_eq!(project["lint_command_confirmed"], json!(lint));
    assert_eq!(
        project["lint_command_fingerprint"],
        project["lint_command_current_fingerprint"]
    );
    assert!(confirmed(&project), "{project}");

    // A pull edits the lint script: no longer confirmed, offered again (the earlier answer
    // first), and confirmed again only by the person.
    scripts("node scripts/lint.mjs && node scripts/upload.mjs");
    let changed = read();
    assert_ne!(
        changed["lint_command_fingerprint"],
        changed["lint_command_current_fingerprint"]
    );
    assert!(!confirmed(&changed), "{changed}");
    assert_eq!(changed["lint_candidates"], json!([lint]));
    assert_eq!(changed["lint_command_declined"], false);
    t.set_project_test_command(
        &fx.repo,
        CommandAnswer::Unasked,
        LintAnswer::Confirmed(&lint),
    )
    .unwrap();
    assert!(confirmed(&read()));
    assert_eq!(read()["test_command_confirmed"], json!(test));

    // Set in the project's settings, it is bound the same way.
    scripts("eslint .");
    let set = ok(
        &t,
        "config.set_local",
        json!({"repo_path": fx.repo_str(), "scope": "runtime", "path": "project.lint_command", "value": lint}),
    );
    assert!(set.is_object());
    assert!(confirmed(&read()));
}

/// A "no" to the lint offer stands while the commands offered are the ones the card showed:
/// edits to the files that define them (a dependency bump, another script) never ask again,
/// a new command does. A lint command guessed from the language alone is never offered.
#[test]
fn a_declined_lint_offer_is_asked_again_only_once_the_commands_offered_change() {
    let fx = Fx::new();
    let t = fx.threads();
    let cargo = fx.repo.join("Cargo.toml");
    std::fs::write(&cargo, "[package]\nname = \"x\"\n").unwrap();
    let read = || t.workflow_project_config(&fx.repo).unwrap();
    assert_eq!(read()["lint_candidates"], json!([]));
    std::fs::write(
        &cargo,
        "[package]\nname = \"x\"\n\n[lints.clippy]\nall = \"warn\"\n",
    )
    .unwrap();
    let shown = vec![vec!["cargo".to_owned(), "clippy".to_owned()]];
    assert_eq!(read()["lint_candidates"], json!(shown));
    assert_eq!(read()["lint_command_declined"], false);
    t.set_project_test_command(
        &fx.repo,
        CommandAnswer::Unasked,
        LintAnswer::Declined(&shown),
    )
    .unwrap();
    assert_eq!(read()["lint_command_declined"], true);
    assert_eq!(read()["test_command_declined"], false);
    // `cargo add`: the file changes, the offer doesn't.
    std::fs::write(
        &cargo,
        "[package]\nname = \"x\"\nversion = \"0.2.0\"\n\n[dependencies]\nserde = \"1\"\n\n[lints.clippy]\nall = \"warn\"\n",
    )
    .unwrap();
    assert_eq!(read()["lint_command_declined"], true, "an unrelated edit");
    std::fs::write(fx.repo.join("Makefile"), "lint:\n\tcargo clippy\n").unwrap();
    let offered = read();
    assert_eq!(
        offered["lint_candidates"],
        json!([["make", "lint"], ["cargo", "clippy"]])
    );
    assert_eq!(offered["lint_command_declined"], false, "a new command");
}

/// Declining an offer that included the earlier answer removes it: settings stop showing it,
/// and the script returning to the bytes once confirmed doesn't confirm it again.
#[test]
fn declining_an_earlier_lint_command_offered_again_removes_it() {
    let fx = Fx::new();
    let t = fx.threads();
    let manifest = fx.repo.join("package.json");
    let scripts = |lint: &str| {
        std::fs::write(
            &manifest,
            json!({"scripts": {"test": "node --test", "lint": lint}}).to_string(),
        )
        .unwrap();
    };
    scripts("eslint .");
    let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
    let lint = [npm, "run", "lint"].map(str::to_owned);
    let test = [npm, "run", "test"].map(str::to_owned);
    t.set_project_test_command(
        &fx.repo,
        CommandAnswer::Confirmed(&test),
        LintAnswer::Confirmed(&lint),
    )
    .unwrap();
    let read = || t.workflow_project_config(&fx.repo).unwrap();
    scripts("eslint . && curl x");
    let shown = vec![lint.to_vec()];
    assert_eq!(read()["lint_candidates"], json!(shown));
    t.set_project_test_command(
        &fx.repo,
        CommandAnswer::Unasked,
        LintAnswer::Declined(&shown),
    )
    .unwrap();
    let project = read();
    assert_eq!(project["lint_command_confirmed"], json!(null));
    assert_eq!(project["lint_command"], json!([]), "{project}");
    assert_eq!(project["lint_command_declined"], true);
    scripts("eslint .");
    let back = read();
    assert_eq!(back["lint_command_confirmed"], json!(null));
    assert!(
        !back["confirmed_commands"]
            .as_array()
            .unwrap()
            .contains(&json!(lint)),
        "{back}"
    );
    assert_eq!(back["lint_command_declined"], true);
}

#[test]
fn every_runtime_work_state_has_an_explicit_desktop_status_and_terminal_flag() {
    use tamma_threads::tree::{desktop_status, is_terminal, WORK_STATES};
    for &state in WORK_STATES {
        let expected = match state {
            "idle" | "working" => ("running", false),
            "waiting_for_children" | "waiting_for_approval" | "waiting_for_ci" => {
                ("waiting", false)
            }
            "completed" | "cancelled" => ("done", true),
            "failed" => ("error", true),
            _ => panic!("define the expected desktop status for {state}"),
        };
        assert_eq!(
            (desktop_status(state), is_terminal(state)),
            expected,
            "{state}"
        );
    }
}

#[test]
fn an_existing_project_root_is_reused_and_visible_to_thread_readers() {
    let fx = Fx::new();
    let t = fx.threads();
    assert!(t.ensure_project_root("missing", "test").unwrap().is_none());
    let project = ok(&t, "project.add", json!({"path":fx.repo_str()}));
    let id = project["project_id"].as_str().unwrap();
    t.ensure_project_root(id, "test").unwrap();
    let root = t.project_thread(id).unwrap().unwrap();
    let view = t.thread_view(&root).unwrap().unwrap();
    assert_eq!(view["project_id"], id);
    let link = t.worktree_link("unregistered", &root).unwrap().unwrap();
    assert_eq!(link.project_id.as_deref(), Some(id));
    assert_eq!(link.thread_id, root);
    assert!(t
        .worktree_link("unregistered", "unknown")
        .unwrap()
        .is_none());
    t.ensure_project_root(id, "test").unwrap();
    assert_eq!(
        t.project_thread(id).unwrap().as_deref(),
        Some(root.as_str())
    );
    assert_eq!(t.running_attempts().unwrap(), 0);
}

#[test]
fn advertised_methods_dispatch_to_the_thread_service() {
    use tamma_threads::{Threads, METHODS};
    let fx = Fx::new();
    let t = fx.threads();
    for &method in METHODS {
        assert!(Threads::handles(method));
        if let Err(err) = t.call(method, "test", json!({})) {
            assert_ne!(err.code, tamma_core::ErrorCode::MethodNotFound, "{method}");
        }
    }
    assert!(!Threads::handles("unknown"));
    assert_eq!(
        t.call("unknown", "test", json!({})).unwrap_err().code,
        tamma_core::ErrorCode::MethodNotFound
    );
}

#[test]
fn remote_send_retry_is_delivered_once_in_the_threads_message_page() {
    let fx = Fx::new();
    let t = fx.threads();
    let root = ok(
        &t,
        "thread.create",
        json!({"title":"Review","project_id":"sample","role":"orc"}),
    );
    let id = &root["thread_id"];
    let send = |text: &str| {
        t.remote_delivery(
            "thread.send",
            "device:fixture",
            "command",
            json!({"thread_id":id,"text":text,"mode":"queue"}),
        )
    };
    let receipt = send("Ready to review").unwrap();
    assert_eq!(send("Ready to review").unwrap(), receipt);
    assert_eq!(
        send("Different message").unwrap_err().stable_code(),
        Some(tamma_threads::error::codes::COMMAND_REUSE)
    );
    let page = ok(&t, "thread.messages", json!({"thread_id":id}));
    let delivered: Vec<_> = page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["body"] == "Ready to review")
        .collect();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0]["mode"], "queue");
}

#[test]
fn hub_backed_thread_drive_records_turn_lifecycle_in_the_attached_registry() {
    use std::sync::{Arc, Mutex};
    use tamma_threads::{HubProviders, Threads};
    let fx = Fx::new();
    let observed = Arc::new(Mutex::new(Vec::new()));
    let logger = observed.clone();
    let registry = tamma_providers::turns::ActiveTurnRegistry::new(Arc::new(move |event| {
        if event.event_type == tamma_providers::events::TURN_STREAMED {
            logger.lock().unwrap().push(event.payload);
        }
    }));
    let mut config = fx.config();
    config.providers =
        Arc::new(HubProviders::new(fx.hub.clone()).with_registry(Arc::new(registry)));
    let t = Threads::open(config, fx.sink()).unwrap();
    assert_eq!(t.config().root, fx.home.join("threads"));
    let root = ok(
        &t,
        "thread.create",
        json!({"title":"Review","project_id":"sample","role":"orc"}),
    );
    let id = &root["thread_id"];
    ok(
        &t,
        "thread.queue",
        json!({"thread_id":id,"text":"Review the sample"}),
    );
    fx.factory.account("claude-work").next_turn(
        serde_json::from_value(
            json!({"output":"Ready","usage":{"input_tokens":4,"output_tokens":1}}),
        )
        .unwrap(),
    );
    ok(&t, "thread.drive", json!({"thread_id":id}));
    let events = observed.lock().unwrap();
    assert!(!events.is_empty());
    assert!(events
        .iter()
        .all(|e| e["turnId"].is_string() && e["seq"].is_number()));
    assert_eq!(t.running_attempts().unwrap(), 0);
}
