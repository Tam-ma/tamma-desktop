#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use serde_json::json;
use std::sync::Arc;
use tamma_core::ErrorCode;
use tamma_providers::driver::McpServerSpec;
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::{AmbientEnv, HubConfig, ProviderHub};

fn setup() -> (tempfile::TempDir, Arc<ProviderHub>) {
    let dir = tempfile::tempdir().unwrap();
    let hub = setup_for_home(dir.path(), dir.path(), Arc::new(|_| {}));
    (dir, hub)
}

fn setup_for_home(
    state: &std::path::Path,
    home: &std::path::Path,
    events: tamma_providers::EventSink,
) -> Arc<ProviderHub> {
    let root = tamma_core::StateRoot::open(state).unwrap();
    let mut config =
        HubConfig::for_state_root(&root).with_default_mcp_servers(vec![McpServerSpec::new(
            "test-server",
            "fake-command",
        )
        .arg("--test")
        .env("MODE", "test")]);
    config.ambient = AmbientEnv::Fixed(vec![
        ("HOME".into(), home.display().to_string()),
        ("USERPROFILE".into(), home.display().to_string()),
    ]);
    config.factory = ScriptedFactory::new();
    let hub = ProviderHub::open(
        config,
        events,
        tamma_core::agent_pids::AgentPidRegistry::new(),
    )
    .unwrap();
    Arc::new(hub)
}

#[test]
fn acp_directory_only_accounts_cannot_be_registered_from_a_cached_listing() {
    let (dir, hub) = setup();
    let raw = json!({"agents":[{"id":"test-directory-agent","name":"Directory Only"}]});
    std::fs::write(
        dir.path().join("providers/acp-registry-v1.json"),
        raw.to_string(),
    )
    .unwrap();
    let items = hub.acp_agents().unwrap();
    let agent = items
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "test-directory-agent")
        .unwrap();
    assert_eq!(agent["name"], "Directory Only");
    assert!(agent["binary"].is_null());
    let result = hub.register(
        serde_json::from_value(
            json!({"instance_id":"test","driver":"acpRegistry:test-directory-agent"}),
        )
        .unwrap(),
    );
    assert_eq!(result.unwrap_err().code, ErrorCode::InvalidParams);
    assert!(hub.list(false)["accounts"].as_array().unwrap().is_empty());
}

#[test]
fn setup_commands_distinguish_a_missing_account_from_the_wrong_driver() {
    let (_dir, hub) = setup();
    hub.register(
        serde_json::from_value(
            json!({"instance_id":"work","driver":"codex","models":["test-model"]}),
        )
        .unwrap(),
    )
    .unwrap();
    for (id, code) in [
        ("work", ErrorCode::InvalidParams),
        ("absent", ErrorCode::NotFound),
    ] {
        for result in [
            hub.agy_version(id),
            hub.agy_hint(id),
            hub.agy_update(id),
            hub.verify_acp_session(id),
        ] {
            assert_eq!(result.unwrap_err().code, code);
        }
    }
    assert_eq!(
        hub.login_status(None, None).unwrap_err().code,
        ErrorCode::InvalidParams
    );
    for result in [
        hub.login_status(None, Some("work")),
        hub.login_status(Some("absent"), None),
        hub.login_submit_code("absent", "fake"),
        hub.login_cancel("absent"),
    ] {
        assert_eq!(result.unwrap_err().code, ErrorCode::NotFound);
    }
    assert!(hub.sandbox().is_none());
    assert!(hub.reviewer_identity("absent").is_none());
    assert_eq!(hub.reviewer_identity("WORK").unwrap().0, "codex");
    let configured = &hub.default_mcp_servers()[0];
    assert_eq!(configured.command, "fake-command");
    assert_eq!(configured.args, ["--test"]);
    assert_eq!(configured.env["MODE"], "test");
}

#[test]
fn every_role_ranking_controls_all_of_its_start_checks() {
    use tamma_providers::roles::{routing_role, CanonicalRole};
    // Older names a stage or run may still route by; each is checked with its canonical role.
    const OLDER: &[&str] = &[
        "implementer",
        "debugger",
        "repairer",
        "coder",
        "planner",
        "security",
        "analyst",
        "triager",
        "lead",
        "chat",
        "orc",
        "writer",
        "tech-writer",
        "ux-designer",
        "qa",
    ];
    let (_dir, hub) = setup();
    let project = Some("project");
    assert!(hub.require_ready(project, None).is_err());
    hub.register(
        serde_json::from_value(
            json!({"instance_id":"work","driver":"codex","models":["test-model"]}),
        )
        .unwrap(),
    )
    .unwrap();
    for role in CanonicalRole::ALL {
        let id = role.as_str();
        let names: Vec<&str> = std::iter::once(id)
            .chain(
                OLDER
                    .iter()
                    .copied()
                    .filter(|n| routing_role(n) == Some(role)),
            )
            .collect();
        let only = Some(std::slice::from_ref(&id));
        assert_eq!(hub.missing_rankings(project, only), [id]);
        for ranked in [false, true] {
            if ranked {
                hub.set_roles(serde_json::from_value(json!({"roles":[{"role":id, "entries":[{"instance_id":"work","model":"test-model"}]}]})).unwrap()).unwrap();
            }
            assert_eq!(hub.require_ready(project, only).is_ok(), ranked);
            assert_eq!(hub.require_ready_for(project, &names).is_ok(), ranked);
            for name in &names {
                let turn=serde_json::from_value(json!({"workflow_id":"workflow","project_id":"project","role":name,"input":"fixture"})).unwrap();
                assert_eq!(
                    hub.require_role_ranked("project", name).is_ok(),
                    ranked,
                    "{name}"
                );
                assert_eq!(hub.require_turn_ranked(&turn).is_ok(), ranked, "{name}");
            }
        }
    }
    assert!(hub.missing_rankings(project, None).is_empty());
}

#[test]
fn saved_turn_lineage_is_visible_only_in_its_project() {
    let (_dir, hub) = setup();
    hub.register(
        serde_json::from_value(json!({"instance_id":"work","driver":"codex","models":["m"]}))
            .unwrap(),
    )
    .unwrap();
    hub.set_chain(serde_json::from_value(json!({"chain":{"id":"rank","scope":{"role":"implementer"},"entries":[{"instance_id":"work","model":"m"}]}})).unwrap()).unwrap();
    assert_eq!(hub.plan_handoff("flow", "work").unwrap().through_ordinal, 0);
    let first = hub
        .run_turn(
            serde_json::from_value(
                json!({"workflow_id":"flow","project_id":"p","role":"implementer","input":"first"}),
            )
            .unwrap(),
        )
        .unwrap();
    assert_eq!(first["status"], "completed");
    assert!(hub.active_attempt("flow").is_none());
    assert_eq!(hub.lineage_for_project("p", "flow").unwrap().head(), 1);
    for p in ["", "other"] {
        assert!(hub.lineage_for_project(p, "flow").is_none());
    }
    assert_eq!(hub.plan_handoff("flow", "work").unwrap().through_ordinal, 1);
}

#[test]
fn removal_checks_share_the_same_generation_as_the_account_folder() {
    let dir = tempfile::tempdir().unwrap();
    let (refreshed, ready) = std::sync::mpsc::channel();
    let hub = setup_for_home(
        dir.path(),
        dir.path(),
        Arc::new(move |event| {
            if event.event_type == tamma_providers::events::ACCOUNT_MODELS_REFRESHED {
                let _ = refreshed.send(());
            }
        }),
    );
    assert_eq!(hub.detect_sign_ins(&[]).unwrap()["sign_ins"], json!([]));
    assert!(hub.account_dir("../outside").is_none());
    hub.register(
        serde_json::from_value(json!({"instance_id":"work","driver":"codex","models":["m"]}))
            .unwrap(),
    )
    .unwrap();
    // Adding the account starts its model refresh, which can move the generation on; the
    // removal waits for it, so the generation to check is the one it leaves.
    ready
        .recv_timeout(std::time::Duration::from_secs(30))
        .unwrap();
    let generation = hub.list(false)["accounts"][0]["config_generation"]
        .as_u64()
        .unwrap();
    let folder = hub.account_dir("work").unwrap();
    assert!(folder.is_dir());
    assert_eq!(
        hub.check_removable("work", Some(generation + 1))
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    hub.check_removable("WORK", Some(generation)).unwrap();
    hub.remove("WORK", Some(generation)).unwrap();
    assert!(!folder.exists());
    assert!(hub.check_removable("work", None).is_err());
}

#[test]
fn rejected_budget_edits_leave_the_active_price_book_intact() {
    let (_dir, hub) = setup();
    let before = hub.budget_status(None).unwrap();
    let result=hub.budget_set(serde_json::from_value(json!({"prices":{"version":"rejected","models":{}},"scope":"project:test","currency":"EUR"})).unwrap());
    assert!(result.is_err());
    assert_eq!(hub.budget_status(None).unwrap(), before);
}

#[test]
fn absent_keychain_leaves_no_sign_in_or_variable_to_read() {
    use tamma_providers::env_secrets::{EnvSecretKey, EnvSecretStore, NoKeychain};
    use tamma_providers::sign_ins::{shown_folder, KeychainItems, Lookup, NoKeychainItems};
    let store: &dyn EnvSecretStore = &NoKeychain;
    let key = EnvSecretKey {
        account: "fixture".into(),
        nonce: "test".into(),
        var: "DEMO".into(),
        generation: 1,
    };
    assert_eq!(store.backend(), "none");
    assert!(store.set(&key, "fixture-value").is_err());
    assert!(store.get(&key).is_err());
    store.delete(&key).unwrap();
    store.delete(&key).unwrap();
    assert!(matches!(
        NoKeychainItems.exists("fixture", std::time::Instant::now()),
        Lookup::Missing
    ));
    #[cfg(not(target_os = "macos"))]
    assert!(matches!(
        tamma_providers::sign_ins::SystemKeychainItems.exists("fixture", std::time::Instant::now()),
        Lookup::Missing
    ));
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    assert_eq!(shown_folder(&home, &home), "~");
    assert_eq!(shown_folder(&home.join("account"), &home), "~/account");
    assert_eq!(
        shown_folder(dir.path(), &home),
        dir.path().to_string_lossy()
    );
}

#[test]
fn invalid_plan_endpoints_return_a_local_diagnostic() {
    use tamma_providers::driver::ErrorKind;
    use tamma_providers::plan_sources::https_get;
    for (input, expected) in [
        ("", ErrorKind::Unknown),
        ("http://example.invalid", ErrorKind::Unsupported),
        ("file:///fixture", ErrorKind::Unsupported),
    ] {
        assert_eq!(https_get(input, "fixture").unwrap_err().kind, expected);
    }
}

#[test]
fn credential_changes_reactivate_the_account_and_fence_older_settings_edits() {
    use tamma_providers::hub::CredentialSpec;
    let dir = tempfile::tempdir().unwrap();
    let (refreshed, ready) = std::sync::mpsc::channel();
    let hub = setup_for_home(
        dir.path(),
        dir.path(),
        Arc::new(move |event| {
            if event.event_type == tamma_providers::events::ACCOUNT_MODELS_REFRESHED {
                let _ = refreshed.send(());
            }
        }),
    );
    hub.register(
        serde_json::from_value(
            json!({"instance_id":"test","driver":"openaiApi","models":["fixture"]}),
        )
        .unwrap(),
    )
    .unwrap();
    ready
        .recv_timeout(std::time::Duration::from_secs(30))
        .unwrap();
    hub.sign_out("test").unwrap();
    let current = || hub.list(false)["accounts"][0].clone();
    let signed_out = current();
    let generation = signed_out["config_generation"].as_u64().unwrap();
    let credential_generation = signed_out["credential_generation"].as_u64().unwrap();
    for invalid in [
        CredentialSpec::Inline {
            value: String::new(),
        },
        CredentialSpec::Env { var: "".into() },
        CredentialSpec::Env {
            var: "A".repeat(129),
        },
        CredentialSpec::Env {
            var: "NOT A NAME".into(),
        },
    ] {
        assert_eq!(
            hub.set_credential("test", Some(generation), invalid)
                .unwrap_err()
                .code,
            ErrorCode::InvalidParams
        );
        assert_eq!(current(), signed_out);
    }
    hub.set_credential(
        "test",
        Some(generation),
        CredentialSpec::Inline {
            value: "fixture-value".into(),
        },
    )
    .unwrap();
    let rebound = current();
    assert_eq!(rebound["state"], "active");
    assert_eq!(rebound["credential"]["source"], "vault");
    assert_eq!(rebound["credential_generation"], credential_generation + 1);
    let rotated = || CredentialSpec::Env {
        var: "TEST_ACCOUNT_KEY".into(),
    };
    assert!(hub
        .set_credential("test", Some(generation), rotated())
        .is_err());
    assert_eq!(current(), rebound);
    hub.set_credential("test", rebound["config_generation"].as_u64(), rotated())
        .unwrap();
    let final_view = current();
    assert_eq!(
        final_view["credential"],
        json!({"source":"env","var":"TEST_ACCOUNT_KEY"})
    );
    assert_eq!(
        final_view["credential_generation"],
        credential_generation + 2
    );
}

#[test]
fn discovered_fixture_sign_ins_name_the_account_already_using_each_folder() {
    use std::fs;
    let state = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let home = tamma_core::paths::canonicalize(dir.path()).unwrap();
    let hub = setup_for_home(state.path(), &home, Arc::new(|_| {}));
    for (id, mode) in [
        ("normal", json!("system")),
        ("separate", json!({"custom":"~/.codex-second"})),
    ] {
        hub.register(
            serde_json::from_value(
                json!({"driver":"codex","instance_id":id,"display_name":id,"account_home":mode}),
            )
            .unwrap(),
        )
        .unwrap();
    }
    for name in [".codex", ".codex-second", ".codex-spare"] {
        let folder = home.join(name);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("auth.json"), b"fixture marker").unwrap();
    }
    let view = hub.detect_sign_ins(&[]).unwrap();
    let rows = view["sign_ins"].as_array().unwrap();
    for (folder, user) in [
        ("~/.codex", Some("normal")),
        ("~/.codex-second", Some("separate")),
        ("~/.codex-spare", None),
    ] {
        let row = rows.iter().find(|row| row["folder"] == folder).unwrap();
        assert_eq!(row["variable"], "CODEX_HOME");
        assert_eq!(row["used_by"]["instance_id"].as_str(), user);
        assert_eq!(row["used_by"]["display_name"].as_str(), user);
    }
}
