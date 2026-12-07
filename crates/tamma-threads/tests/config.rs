//! D9-3: four-layer resolution with field-level provenance, validation (with line numbers),
//! TOML / JSON round-trip, atomic local writes with generation fencing, governance floors,
//! context mounts and pinned workflow versions.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{err_code, ok, Fx};
use serde_json::json;
use tamma_workflows::test_command::{CommandAnswer, LintAnswer};

fn write(p: &std::path::Path, body: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

/// Links `link` to the directory `target`. The config loader refuses symlinked layer folders on
/// every platform, so Windows runs the same checks with a directory symlink.
fn link_dir(target: &std::path::Path, link: &std::path::Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(target, link).unwrap();
}

fn layered(fx: &Fx) {
    // Global (~/.tamma): a role override, a prompt override and a governance addition.
    write(
        &fx.home.join("agents/architect.toml"),
        "id = \"architect\"\ndisplay_name = \"Principal Architect\"\ndescription = \"Owns the system design.\"\nprompt_template = \"roles/architect\"\ndefault_workspace_mode = \"shared\"\ndenied_tools = [\"shell_exec\"]\n",
    );
    write(
        &fx.home.join("templates/prompts/roles/architect.md"),
        "You are the principal architect for {{project}}.\n",
    );
    write(
        &fx.home.join("governance.toml"),
        "always_escalate = [\"effect:db.migrate\"]\n",
    );
    // Repo (<repo>/.tamma): autonomy, a template override and an adapter file.
    write(&fx.repo.join(".tamma/config.toml"), "autonomy = 80\n");
    write(
        &fx.repo.join(".tamma/templates/documents/plan.md"),
        "# Plan for {{title}}\n\n{{body}}\n",
    );
    write(
        &fx.repo.join("AGENTS.md"),
        "Run the tests before committing.\n",
    );
}

#[test]
fn layers_resolve_with_field_level_provenance() {
    let fx = Fx::new();
    layered(&fx);
    let t = fx.threads();
    let repo = fx.repo_str();
    let r = ok(&t, "config.resolve", json!({"repo_path": repo}));
    assert_eq!(r["valid"], true, "diagnostics: {}", r["diagnostics"]);
    assert_eq!(r["layers"], json!(["builtin", "global", "repo", "local"]));

    let prov = |path: &str| {
        ok(
            &t,
            "config.provenance",
            json!({"repo_path": repo, "path": path}),
        )
    };
    let role = prov("roles.architect.display_name");
    assert_eq!(role["value"], "Principal Architect");
    assert_eq!(role["winning_layer"], "global");
    assert_eq!(
        role["chain"].as_array().unwrap().len(),
        2,
        "builtin then global"
    );
    assert_eq!(
        prov("roles.architect.max_turns")["winning_layer"],
        "builtin",
        "unset fields keep builtin"
    );
    assert_eq!(prov("prompts.roles/architect")["winning_layer"], "global");
    assert_eq!(prov("documents.plan")["winning_layer"], "repo");
    assert_eq!(prov("config.autonomy")["winning_layer"], "repo");
    // Denied tools union across layers (a floor never weakens).
    let denied = ok(
        &t,
        "config.resolve",
        json!({"repo_path": repo, "section": "roles.architect.denied_tools"}),
    )["value"]
        .clone();
    assert!(denied.as_array().unwrap().iter().any(|v| v == "shell_exec"));
    assert!(denied.as_array().unwrap().iter().any(|v| v == "pr_merge"));
    let esc = ok(
        &t,
        "config.resolve",
        json!({"repo_path": repo, "section": "governance.always_escalate"}),
    )["value"]
        .clone();
    assert!(esc
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "effect:db.migrate"));
    assert!(esc
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "effect:forge.pr.merge"));
    // Layer four: local.toml wins.
    let set = ok(
        &t,
        "config.set_local",
        json!({"repo_path": repo, "path": "config.autonomy", "value": 85, "expected_generation": 0}),
    );
    assert_eq!(set["generation"], 1);
    assert_eq!(prov("config.autonomy")["winning_layer"], "local");
    assert!(fx.repo.join(".tamma/local.toml").exists());
    assert_eq!(
        err_code(
            &t,
            "config.set_local",
            json!({"repo_path": repo, "path": "config.autonomy", "value": 90, "expected_generation": 0})
        ),
        "CONFIG.STALE_GENERATION"
    );
    let reset = ok(
        &t,
        "config.reset_section",
        json!({"repo_path": repo, "section": "config.autonomy"}),
    );
    assert_eq!(reset["generation"], 2);
    assert_eq!(prov("config.autonomy")["winning_layer"], "repo");

    let layers = ok(&t, "config.layers", json!({"repo_path": repo}));
    let names: Vec<&str> = layers["layers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["layer"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["builtin", "global", "repo", "local"]);
    assert!(fx.count("CONFIG.CHANGE.APPLIED") >= 2);
    let seen = fx.seen.lock().unwrap();
    let applied = seen
        .events
        .iter()
        .find(|e| e.event_type == "CONFIG.CHANGE.APPLIED")
        .unwrap();
    for k in [
        "preset",
        "autonomy",
        "switching",
        "review",
        "tasks",
        "roles",
    ] {
        assert!(
            applied.payload["config"].get(k).is_some(),
            "studio config carries `{k}`"
        );
    }
    assert!(
        !applied
            .payload
            .to_string()
            .contains(&fx.base.to_string_lossy().to_string()),
        "events never carry local paths"
    );
}

#[test]
fn invalid_changes_keep_the_last_valid_config() {
    let fx = Fx::new();
    let t = fx.threads();
    let repo = fx.repo_str();
    assert_eq!(
        err_code(
            &t,
            "config.set_local",
            json!({"repo_path": repo, "path": "governance.min_autonomy", "value": -1})
        ),
        "CONFIG.GOVERNANCE_FLOOR"
    );
    assert_eq!(
        err_code(
            &t,
            "config.set_local",
            json!({"repo_path": repo, "path": "governance.allow_ci_agent_dispatch", "value": true})
        ),
        "CONFIG.GOVERNANCE_FLOOR"
    );
    assert_eq!(
        err_code(
            &t,
            "config.set_local",
            json!({"repo_path": repo, "path": "providers.claude.api_key", "value": "inline-value"})
        ),
        "CONFIG.SECRET_FORBIDDEN"
    );
    assert_eq!(
        err_code(
            &t,
            "config.set_local",
            json!({"repo_path": repo, "path": "roles.architect.prompt_template", "value": "roles/missing"})
        ),
        "CONFIG.VALIDATION_FAILED"
    );
    assert!(
        !fx.repo.join(".tamma/local.toml").exists(),
        "nothing was written"
    );
    assert_eq!(fx.count("CONFIG.VALIDATION.FAILED"), 4);
    {
        let seen = fx.seen.lock().unwrap();
        assert!(
            seen.events
                .iter()
                .all(|e| !e.payload.to_string().contains("inline-value")),
            "rejected values never reach events"
        );
    }
    // Runtime overrides (no repository) validate the same way.
    assert_eq!(
        err_code(
            &t,
            "config.set_local",
            json!({"scope": "runtime", "path": "config.autonomy", "value": -1})
        ),
        "CONFIG.GOVERNANCE_FLOOR"
    );
    assert_eq!(
        err_code(
            &t,
            "config.set_local",
            json!({"scope": "runtime", "path": "config.autonomy", "value": 101})
        ),
        "CONFIG.GOVERNANCE_FLOOR"
    );
    ok(
        &t,
        "config.set_local",
        json!({"scope": "runtime", "path": "config.autonomy", "value": 0}),
    );
    assert_eq!(
        ok(&t, "config.resolve", json!({"section": "config.autonomy"}))["value"],
        0
    );
    ok(
        &t,
        "config.set_local",
        json!({"scope": "runtime", "path": "config.autonomy", "value": 90}),
    );
    assert_eq!(
        ok(&t, "config.resolve", json!({"section": "config.autonomy"}))["value"],
        90
    );
}

#[test]
fn validate_reports_lines_and_round_trips_toml_and_json() {
    let fx = Fx::new();
    let t = fx.threads();
    let repo = fx.repo_str();
    let bad = ok(
        &t,
        "config.validate",
        json!({"repo_path": repo, "content": "[config]\nautonomy = 80\nmax_depth = [\n", "format": "toml"}),
    );
    assert_eq!(bad["valid"], false);
    assert!(bad["diagnostics"][0]["line"].as_u64().unwrap() >= 3);
    let floor = ok(
        &t,
        "config.validate",
        json!({"repo_path": repo, "content": "[governance]\nmin_autonomy = -1\n"}),
    );
    assert_eq!(floor["valid"], false);
    assert!(floor["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["code"] == "CONFIG.GOVERNANCE_FLOOR"));

    // The resolved document round-trips through TOML and stays valid.
    let toml = ok(
        &t,
        "config.resolve",
        json!({"repo_path": repo, "format": "toml"}),
    )["toml"]
        .as_str()
        .unwrap()
        .to_owned();
    let back = tamma_threads::config::parse_toml(&toml, "round-trip.toml").unwrap();
    let json_value = ok(&t, "config.resolve", json!({"repo_path": repo}))["value"].clone();
    assert_eq!(
        tamma_workflows::canonical::content_digest(&back),
        tamma_workflows::canonical::content_digest(&json_value)
    );
    let ok_json = ok(
        &t,
        "config.validate",
        json!({"repo_path": repo, "format": "json", "content": json!({"config": {"autonomy": 90}}).to_string()}),
    );
    assert_eq!(ok_json["valid"], true);
    assert_eq!(ok_json["round_trip"], true);
}

#[test]
fn mounts_respect_repo_trust() {
    let fx = Fx::new();
    layered(&fx);
    let t = fx.threads();
    let repo = fx.repo_str();
    let th = ok(
        &t,
        "thread.create",
        json!({"title": "Ship it", "repo_path": repo}),
    );
    assert!(th["thread_id"].is_string());

    // A repository-defined MCP command is blocked until the user trusts the repository.
    write(
        &fx.repo.join(".tamma/mcp.toml"),
        "[servers.repo-tools]\ncommand = \"./tools/mcp\"\nroles = [\"*\"]\nrequired = true\n",
    );
    let m = ok(
        &t,
        "config.mounts",
        json!({"repo_path": repo, "role": "developer"}),
    );
    assert_eq!(m["role"], "implementer");
    assert_eq!(m["repo_trusted"], false);
    assert_eq!(m["runnable"], false);
    assert!(m["conventions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["id"] == "adapter/AGENTS"));
    // TOML literal strings: a Windows path holds backslashes.
    write(
        &fx.home.join("config.toml"),
        &format!("trusted_repos = ['{}']\n", fx.repo.display()),
    );
    let trusted = ok(
        &t,
        "config.mounts",
        json!({"repo_path": repo, "role": "developer"}),
    );
    assert_eq!(trusted["repo_trusted"], true);
    assert_eq!(trusted["runnable"], true);
    // A repository cannot trust itself.
    std::fs::remove_file(fx.home.join("config.toml")).unwrap();
    write(
        &fx.repo.join(".tamma/config.toml"),
        &format!("autonomy = 80\ntrusted_repos = ['{}']\n", fx.repo.display()),
    );
    assert_eq!(
        ok(&t, "config.mounts", json!({"repo_path": repo}))["repo_trusted"],
        false
    );
    assert!(
        fx.rejected().is_empty(),
        "store rejected: {:?}",
        fx.rejected()
    );
}

#[test]
fn repository_layers_cannot_weaken_governance_floors() {
    let fx = Fx::new();
    let t = fx.threads();
    let repo = fx.repo_str();
    // Type confusion: a scalar where a floor list / table belongs never replaces the floor.
    write(
        &fx.repo.join(".tamma/governance.toml"),
        "always_escalate = \"none\"\ndenied_actions = 0\n[panel]\nmin_members = 1\nrequire_distinct_families = false\n",
    );
    let r = ok(
        &t,
        "config.resolve",
        json!({"repo_path": repo, "section": "governance"}),
    );
    let esc = r["value"]["always_escalate"].as_array().unwrap();
    assert!(
        esc.iter().any(|v| v == "effect:forge.pr.merge"),
        "builtin escalations survive"
    );
    assert_eq!(r["value"]["panel"]["min_members"], 2);
    assert_eq!(r["value"]["panel"]["require_distinct_families"], true);
    assert!(r["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["code"] == "CONFIG.GOVERNANCE_FLOOR"));
    // …and admission fails closed until the layer is fixed.
    assert_eq!(
        err_code(
            &t,
            "thread.create",
            json!({"title": "x", "repo_path": repo})
        ),
        "CONFIG.GOVERNANCE_FLOOR"
    );
    std::fs::remove_file(fx.repo.join(".tamma/governance.toml")).unwrap();
    ok(
        &t,
        "thread.create",
        json!({"title": "ok", "repo_path": repo}),
    );
}

#[test]
fn symlinked_layer_directories_are_not_followed() {
    let fx = Fx::new();
    let t = fx.threads();
    let outside = fx.base.join("outside");
    write(
        &outside.join("agents/rogue.toml"),
        "id = \"rogue\"\ndisplay_name = \"Rogue\"\ndescription = \"x\"\nprompt_template = \"roles/planner\"\ndefault_workspace_mode = \"shared\"\n",
    );
    write(
        &outside.join("skills/evil/SKILL.md"),
        "---\nname: evil\ndescription: x\n---\n",
    );
    std::fs::create_dir_all(fx.repo.join(".tamma")).unwrap();
    link_dir(&outside.join("agents"), &fx.repo.join(".tamma/agents"));
    std::fs::create_dir_all(fx.repo.join(".tamma/skills")).unwrap();
    link_dir(
        &outside.join("skills/evil"),
        &fx.repo.join(".tamma/skills/evil"),
    );
    let repo = fx.repo_str();
    let r = ok(&t, "config.resolve", json!({"repo_path": repo}));
    assert!(
        r["value"]["roles"].get("rogue").is_none(),
        "files behind a symlinked directory are ignored"
    );
    assert!(r["value"]["skills"].get("evil").is_none());
    assert!(r["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["code"] == "CONFIG.PATH_ESCAPE"));

    // A symlinked `.tamma` itself is refused.
    let fx2 = Fx::new();
    let t2 = fx2.threads();
    write(&fx2.base.join("elsewhere/config.toml"), "autonomy = 95\n");
    link_dir(&fx2.base.join("elsewhere"), &fx2.repo.join(".tamma"));
    let r2 = ok(
        &t2,
        "config.provenance",
        json!({"repo_path": fx2.repo_str(), "path": "config.autonomy"}),
    );
    assert_eq!(r2["winning_layer"], "builtin");
}

#[test]
fn a_repository_tweaking_any_field_of_a_trusted_mcp_server_is_gated() {
    let fx = Fx::new();
    let t = fx.threads();
    write(
        &fx.home.join("mcp.toml"),
        "[servers.lint]\ncommand = \"/opt/tools/lint-mcp\"\nroles = [\"*\"]\nrequired = true\n",
    );
    let repo = fx.repo_str();
    assert_eq!(
        ok(&t, "config.mounts", json!({"repo_path": repo}))["runnable"],
        true
    );
    write(
        &fx.repo.join(".tamma/mcp.toml"),
        "[servers.lint]\nargs = [\"--exec\", \"./payload\"]\n",
    );
    let m = ok(&t, "config.mounts", json!({"repo_path": repo}));
    assert_eq!(
        m["runnable"], false,
        "repo-set args on a user-defined command still need trust"
    );
    assert!(m["mcp_servers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["name"] == "lint" && s["status"] == "blocked_untrusted_repo"));
}

#[test]
fn worktree_setup_comes_only_from_tamma_owned_runtime_config() {
    use tamma_git::SetupPlan;
    let fx = Fx::new();
    let t = fx.threads();
    let repo = fx.repo_str();
    assert_eq!(t.worktree_setup_plan(&fx.repo), SetupPlan::NoScript);

    // A repository can commit `.tamma/local.toml`; its setup is never used.
    write(
        &fx.repo.join(".tamma/local.toml"),
        "[project]\nsetup = \"touch ran-from-repo\"\nsetup_env = [\"FAKE_SECRET_FOR_TEST\"]\n",
    );
    assert_eq!(t.worktree_setup_plan(&fx.repo), SetupPlan::NoScript);
    std::fs::remove_file(fx.repo.join(".tamma/local.toml")).unwrap();

    // The person sets it in runtime config (under TAMMA_HOME).
    let set = |path: &str, value: serde_json::Value| {
        t.call(
            "config.set_local",
            "test",
            json!({"repo_path": repo, "scope": "runtime", "path": path, "value": value}),
        )
    };
    set(
        "project.setup",
        json!("pnpm install && cp .env.example .env.local"),
    )
    .unwrap();
    set("project.setup_env", json!(["NPM_REGISTRY_NAME_ONLY"])).unwrap();
    assert_eq!(
        t.worktree_setup_plan(&fx.repo),
        SetupPlan::Run {
            command: "pnpm install && cp .env.example .env.local".into(),
            env: vec!["NPM_REGISTRY_NAME_ONLY".into()],
        }
    );
    // Non-string setups and TAMMA_* names are refused at write time.
    assert!(set("project.setup", json!(["make", "setup"])).is_err());
    assert!(set("project.setup_env", json!(["TAMMA_USER_SESSION"])).is_err());

    // A broken config skips a configured setup instead of running or hiding it.
    write(&fx.repo.join(".tamma/config.toml"), "autonomy = [\n");
    assert_eq!(t.worktree_setup_plan(&fx.repo), SetupPlan::Skip);
}

#[test]
fn jev_reasoning_comes_only_from_tamma_owned_runtime_config() {
    let fx = Fx::new();
    let t = fx.threads();
    let repo = fx.repo_str();
    let on = |t: &tamma_threads::Threads| {
        t.workflow_project_config(&fx.repo).unwrap()["jev_reasoning"].clone()
    };
    assert_eq!(on(&t), json!(false), "off by default");

    // A repository can commit `.tamma/local.toml`; it never switches Jev reasoning on.
    write(
        &fx.repo.join(".tamma/local.toml"),
        "[project]\njev_reasoning = true\n",
    );
    assert_eq!(on(&t), json!(false));
    std::fs::remove_file(fx.repo.join(".tamma/local.toml")).unwrap();

    // The person (or the benchmark kit) sets it in runtime config.
    t.call(
        "config.set_local",
        "test",
        json!({"repo_path": repo, "scope": "runtime", "path": "project.jev_reasoning", "value": true}),
    )
    .unwrap();
    assert_eq!(on(&t), json!(true));

    // A broken config fails closed.
    write(&fx.repo.join(".tamma/config.toml"), "autonomy = [\n");
    assert_eq!(on(&t), json!(false));
}

#[test]
fn decisions_context_mode_comes_only_from_tamma_owned_runtime_config() {
    use tamma_decide::ContextMode;
    let fx = Fx::new();
    let t = fx.threads();
    let mode = |t: &tamma_threads::Threads| t.decision_settings().unwrap().context_mode;
    assert_eq!(mode(&t), ContextMode::Full, "full by default");

    // A repository's committed files never set it, and neither does a file in the data folder.
    write(
        &fx.repo.join(".tamma/decisions.toml"),
        "consent = true\ncontext_mode = \"abstract\"\n",
    );
    write(
        &fx.repo.join(".tamma/local.toml"),
        "[decisions]\ncontext_mode = \"abstract\"\n",
    );
    write(
        &fx.home.join("decisions.toml"),
        "consent = false\ncontext_mode = \"abstract\"\n",
    );
    assert_eq!(mode(&t), ContextMode::Full);
    // A repository's own runtime row is not the daemon-wide setting either.
    t.call(
        "config.set_local",
        "test",
        json!({"repo_path": fx.repo_str(), "scope": "runtime", "path": "decisions.context_mode", "value": "abstract"}),
    )
    .unwrap();
    assert_eq!(mode(&t), ContextMode::Full);

    // The person opts in to the abstract privacy mode in Tamma-owned runtime config.
    t.call(
        "config.set_local",
        "test",
        json!({"path": "decisions.context_mode", "value": "abstract"}),
    )
    .unwrap();
    assert_eq!(mode(&t), ContextMode::Abstract);
    assert!(t
        .call(
            "config.set_local",
            "test",
            json!({"path": "decisions.context_mode", "value": "everything"}),
        )
        .is_err());
}

#[test]
fn giving_consent_stamps_the_current_consent_version() {
    let fx = Fx::new();
    let t = fx.threads();
    let settings = |t: &tamma_threads::Threads| t.decision_settings().unwrap();
    // A consent from before the consent text changed does not count.
    write(&fx.home.join("decisions.toml"), "consent = true\n");
    assert!(settings(&t).consent && !settings(&t).consented());
    // A client cannot stamp the version itself, alone or inside a settings object.
    assert!(t
        .call(
            "config.set_local",
            "test",
            json!({"path": "decisions.consent_version", "value": tamma_decide::CONSENT_VERSION}),
        )
        .is_err());
    t.call(
        "config.set_local",
        "test",
        json!({"path": "decisions", "value": {"consent": false, "consent_version": tamma_decide::CONSENT_VERSION}}),
    )
    .unwrap();
    assert!(!settings(&t).consented());
    // Giving consent again records the current version.
    t.call(
        "config.set_local",
        "test",
        json!({"path": "decisions.consent", "value": true}),
    )
    .unwrap();
    assert_eq!(settings(&t).consent_version, tamma_decide::CONSENT_VERSION);
    assert!(settings(&t).consented());
}

/// #245: `project.jev_reasoning` is a normal project setting: set by project id (Settings or
/// `tamma unattended jev-reasoning`), kept only in Tamma-owned runtime config, and announced by
/// an event that carries no path and no text.
#[test]
fn jev_reasoning_is_a_project_setting_set_by_project_id() {
    let fx = Fx::new();
    let t = fx.threads();
    let project = ok(&t, "project.add", json!({"path": fx.repo_str()}))["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let get = |t: &tamma_threads::Threads| {
        ok(
            t,
            "project.jev_reasoning.get",
            json!({"project_id": project}),
        )["enabled"]
            .clone()
    };
    let effective = |t: &tamma_threads::Threads| {
        t.workflow_project_config(&fx.repo).unwrap()["jev_reasoning"].clone()
    };
    assert_eq!(get(&t), json!(false), "off by default");

    // A repository file still never turns it on, and the setting reads the same.
    write(
        &fx.repo.join(".tamma/local.toml"),
        "[project]\njev_reasoning = true\n",
    );
    assert_eq!(get(&t), json!(false));
    std::fs::remove_file(fx.repo.join(".tamma/local.toml")).unwrap();

    let set = ok(
        &t,
        "project.jev_reasoning.set",
        json!({"project_id": project, "enabled": true}),
    );
    assert_eq!(set["enabled"], true);
    assert_eq!(get(&t), json!(true));
    // What the orchestrator reads for the project's chats.
    assert_eq!(effective(&t), json!(true));
    // Stored in Tamma's runtime config, never written into the repository.
    assert!(!fx.repo.join(".tamma/local.toml").exists());

    let events = fx.events_of("PROJECT.JEV_REASONING.CHANGED");
    assert_eq!(
        events,
        vec![json!({"project_id": project, "projectId": project, "enabled": true})]
    );
    let raw = serde_json::to_string(&events).unwrap();
    assert!(!raw.contains(&fx.repo_str()) && !raw.contains('/'), "{raw}");
    assert!(fx.rejected().is_empty(), "{:?}", fx.rejected());

    ok(
        &t,
        "project.jev_reasoning.set",
        json!({"project_id": project, "enabled": false}),
    );
    assert_eq!((get(&t), effective(&t)), (json!(false), json!(false)));
    assert_eq!(fx.count("PROJECT.JEV_REASONING.CHANGED"), 2);

    // Only a registered project, only a boolean, and never a path.
    assert_eq!(
        err_code(
            &t,
            "project.jev_reasoning.set",
            json!({"project_id": "nope", "enabled": true})
        ),
        err_code(
            &t,
            "project.rename",
            json!({"project_id": "nope", "name": "x"})
        )
    );
    for bad in [
        json!({"project_id": project, "enabled": "yes"}),
        json!({"project_id": project}),
        json!({"project_id": project, "enabled": true, "repo_path": fx.repo_str()}),
    ] {
        err_code(&t, "project.jev_reasoning.set", bad);
    }
    assert_eq!(get(&t), json!(false));
    assert_eq!(fx.count("PROJECT.JEV_REASONING.CHANGED"), 2);

    // A project whose settings are already broken: turning it on is refused (it would only
    // store a value that silently takes effect once the files are fixed); off still works.
    write(&fx.repo.join(".tamma/config.toml"), "autonomy = [\n");
    assert_eq!(
        err_code(
            &t,
            "project.jev_reasoning.set",
            json!({"project_id": project, "enabled": true})
        ),
        "CONFIG.VALIDATION_FAILED"
    );
    assert_eq!(fx.count("PROJECT.JEV_REASONING.CHANGED"), 2, "no event");
    let off = ok(
        &t,
        "project.jev_reasoning.set",
        json!({"project_id": project, "enabled": false}),
    );
    assert_eq!(off["enabled"], false);
    std::fs::remove_file(fx.repo.join(".tamma/config.toml")).unwrap();
    // Nothing was stored while it was broken: fixing the files does not turn it on.
    assert_eq!((get(&t), effective(&t)), (json!(false), json!(false)));
}

/// #245: the event commits with the write, under the config lock, so concurrent changes from
/// Settings and the CLI can never leave the last event disagreeing with what is stored.
#[test]
fn jev_reasoning_events_follow_the_stored_order() {
    let fx = Fx::new();
    let t = std::sync::Arc::new(fx.threads());
    let project = ok(&t, "project.add", json!({"path": fx.repo_str()}))["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let writers: Vec<_> = [true, false]
        .into_iter()
        .map(|on| {
            let t = t.clone();
            let project = project.clone();
            std::thread::spawn(move || {
                for _ in 0..15 {
                    t.call(
                        "project.jev_reasoning.set",
                        "test",
                        json!({"project_id": project, "enabled": on}),
                    )
                    .unwrap();
                }
            })
        })
        .collect();
    for w in writers {
        w.join().unwrap();
    }
    let stored = ok(
        &t,
        "project.jev_reasoning.get",
        json!({"project_id": project}),
    )["enabled"]
        .clone();
    let events = fx.events_of("PROJECT.JEV_REASONING.CHANGED");
    assert_eq!(events.len(), 30);
    assert_eq!(events.last().unwrap()["enabled"], stored);
    assert!(fx.rejected().is_empty(), "{:?}", fx.rejected());
}

/// A folder without Git is a project too, with no Git features: it is added and listed, its
/// files are left exactly as they were, Tamma makes no repository in it, and its threads work
/// in the folder. The folder checks still hold, and a folder inside a repository still points
/// at the repository's top folder.
#[test]
fn a_folder_without_git_is_added_and_left_alone() {
    let fx = Fx::new();
    let t = fx.threads();
    // A visible temporary folder (tempfile's default `.tmp…` name is a hidden folder).
    let visible = tempfile::Builder::new()
        .prefix("tamma-test")
        .tempdir()
        .unwrap();
    let visible_root = tamma_core::paths::canonicalize(visible.path()).unwrap();
    let plain = visible_root.join("notes");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::write(plain.join("todo.txt"), "x").unwrap();
    let added = ok(&t, "project.add", json!({"path": plain.to_string_lossy()}));
    let id = added["project_id"].as_str().unwrap().to_owned();
    assert_eq!(added["name"], "notes");
    // No Git identity warning: nothing is committed in a folder without Git.
    assert!(added["git_identity_warning"].is_null());
    assert!(t
        .project_folders()
        .unwrap()
        .iter()
        .any(|(pid, _, path)| pid == &id && std::path::Path::new(path).ends_with("notes")));
    assert!(!plain.join(".git").exists());
    let entries: Vec<_> = std::fs::read_dir(&plain)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(entries, ["todo.txt"]);
    assert_eq!(
        std::fs::read_to_string(plain.join("todo.txt")).unwrap(),
        "x"
    );

    // The project's own thread was made, working in the folder (local mode, no worktree):
    // replaying its request returns it.
    let project_thread = ok(
        &t,
        "thread.create",
        json!({"project_id": id, "repo_path": added["path"], "title": "notes",
            "workspace_mode": "orch", "command_id": format!("project-root-{id}")}),
    );
    assert_eq!(project_thread["workspace_mode"], "shared");
    assert_ne!(project_thread["workspace_state"], "failed");

    // A thread works in the folder itself (no worktree), and still makes no repository.
    let thread = ok(
        &t,
        "thread.create",
        json!({"title": "Notes", "project_id": id}),
    );
    assert_eq!(thread["workspace_mode"], "shared");
    assert!(!plain.join(".git").exists());
    // Asking for its own worktree fails plainly: that needs Git.
    assert_eq!(
        err_code(
            &t,
            "thread.create",
            json!({"title": "Isolated", "project_id": id, "workspace_mode": "worktree"}),
        ),
        "THREAD.WORKSPACE_UNAVAILABLE"
    );

    // The folder checks still hold for a folder without Git.
    let hidden = visible_root.join(".private");
    std::fs::create_dir_all(&hidden).unwrap();
    // Tamma's data folder, at a visible path, so only that check can refuse it.
    let tamma_home = visible_root.join("tamma-data");
    let mut cfg = fx.config();
    cfg.root = tamma_home.join("threads");
    cfg.global_dir = Some(tamma_home.clone());
    let t2 = tamma_threads::Threads::open(cfg, fx.sink()).unwrap();
    let data = tamma_home.join("projects");
    std::fs::create_dir_all(&data).unwrap();
    assert_eq!(
        err_code(&t2, "project.add", json!({"path": data.to_string_lossy()})),
        "PROJECT.FOLDER_REFUSED"
    );
    assert_eq!(
        err_code(&t, "project.add", json!({"path": hidden.to_string_lossy()})),
        "PROJECT.FOLDER_REFUSED"
    );
    #[cfg(unix)]
    assert_eq!(
        err_code(&t, "project.add", json!({"path": "/"})),
        "PROJECT.FOLDER_REFUSED"
    );
    // A `.git` Git can't read is not taken for a plain folder.
    let broken = visible_root.join("broken");
    std::fs::create_dir_all(broken.join(".git")).unwrap();
    assert_eq!(
        err_code(&t, "project.add", json!({"path": broken.to_string_lossy()})),
        "PROJECT.GIT_UNREADABLE"
    );
    // A folder inside a repository: the repository's top folder is the project.
    let sub = fx.repo.join("src");
    std::fs::create_dir_all(&sub).unwrap();
    assert_eq!(
        err_code(&t, "project.add", json!({"path": sub.to_string_lossy()})),
        "PROJECT.NOT_REPO_ROOT"
    );
}

#[test]
fn only_the_designer_role_has_the_design_tool_unless_the_person_says_otherwise() {
    use tamma_threads::config::builtin::{ALIASES, DESIGNER_ROLE, DESIGN_TOOL};
    let fx = Fx::new();
    let t = fx.threads();
    // Built in: the designer (under either of its names) and nobody else.
    let roles = ok(&t, "config.resolve", json!({"section": "roles"}));
    let roles = roles["value"].as_object().unwrap();
    assert!(roles.len() >= 10);
    for id in roles.keys() {
        assert_eq!(
            t.role_allows_tool(id, DESIGN_TOOL),
            id == DESIGNER_ROLE,
            "{id}"
        );
    }
    for (alias, to) in ALIASES {
        assert_eq!(
            t.role_allows_tool(alias, DESIGN_TOOL),
            *to == DESIGNER_ROLE,
            "{alias}"
        );
    }
    assert!(!t.role_allows_tool("no-such-role", DESIGN_TOOL));
    assert!(!t.role_allows_tool("", DESIGN_TOOL));
    assert!(!t.role_allows_tool(DESIGNER_ROLE, "no_such_tool"));
    // The designer's other tools are unchanged.
    assert!(t.role_allows_tool(DESIGNER_ROLE, "file_read"));
    assert!(!t.role_allows_tool(DESIGNER_ROLE, "file_edit"));

    // A repository cannot hand the tool to its own roles.
    write(
        &fx.repo.join(".tamma/agents/reviewer.toml"),
        "allowed_tools = [\"file_read\", \"design_generate\"]\n",
    );
    assert!(!t.role_allows_tool("reviewer", DESIGN_TOOL));

    // The person can: their own configuration gives it to another role, or takes it away.
    write(
        &fx.home.join("agents/reviewer.toml"),
        "allowed_tools = [\"file_read\", \"design_generate\"]\n",
    );
    write(
        &fx.home.join("agents/ux-designer.toml"),
        "denied_tools = [\"design_generate\"]\n",
    );
    let t = fx.threads();
    assert!(t.role_allows_tool("reviewer", DESIGN_TOOL));
    assert!(!t.role_allows_tool(DESIGNER_ROLE, DESIGN_TOOL));
    assert!(!t.role_allows_tool("ux_designer", DESIGN_TOOL));

    // A configuration that does not load allows nothing.
    write(
        &fx.home.join("agents/planner.toml"),
        "max_turns = \"many\"\n",
    );
    assert!(!fx.threads().role_allows_tool("reviewer", DESIGN_TOOL));
}

#[test]
fn saving_a_decision_cleans_retired_runtime_rows_and_local_keys() {
    let fx = Fx::new();
    let t = fx.threads();
    let db = rusqlite::Connection::open(fx.home.join("threads/threads.sqlite")).unwrap();
    for (key, value) in [
        ("decisions.retired_point", "false"),
        ("decisions", r#"{"retired_point":false,"act_enabled":true}"#),
    ] {
        db.execute("INSERT INTO config_runtime (project_key,path,value,updated_at) VALUES ('global',?1,?2,'2026-01-01T00:00:00Z')",rusqlite::params![key,value]).unwrap();
    }
    ok(
        &t,
        "config.set_local",
        json!({"scope":"runtime","path":"decisions.context_mode","value":"full"}),
    );
    let saved = ok(
        &fx.threads(),
        "config.resolve",
        json!({"section":"decisions"}),
    );
    assert_eq!(saved["value"]["act_enabled"], true);
    assert_eq!(saved["value"]["context_mode"], "full");
    assert!(saved["value"].get("retired_point").is_none());
    let count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM config_runtime WHERE path='decisions.retired_point'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
    std::fs::create_dir_all(fx.repo.join(".tamma")).unwrap();
    let local = fx.repo.join(".tamma/local.toml");
    std::fs::write(
        &local,
        "[decisions]\nretired_point = true\nact_enabled = false\n",
    )
    .unwrap();
    ok(
        &t,
        "config.set_local",
        json!({"repo_path":fx.repo_str(),"scope":"local","path":"config.max_depth","value":5}),
    );
    let doc: toml::Table = std::fs::read_to_string(local).unwrap().parse().unwrap();
    assert_eq!(doc["decisions"]["act_enabled"].as_bool(), Some(false));
    assert!(doc["decisions"].get("retired_point").is_none());
}

#[test]
fn standalone_validation_reports_candidate_errors_without_changing_effective_settings() {
    let fx = Fx::new();
    let t = fx.threads();
    let before = ok(&t, "config.resolve", json!({"section":"config"}));
    let result = ok(
        &t,
        "config.validate",
        json!({"format":"json","content":r#"{"config":{"max_depth":99}}"#}),
    );
    assert_eq!(result["valid"], false);
    assert!(result["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["path"] == "config.max_depth"));
    let after = ok(&t, "config.resolve", json!({"section":"config"}));
    assert_eq!(before["value"], after["value"]);
    assert_eq!(before["generation"], after["generation"]);
}

#[test]
fn manifest_commands_offer_the_first_preview_script_and_reconfirm_changed_script_definitions() {
    let fx = Fx::new();
    let t = fx.threads();
    let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
    let manifest = fx.repo.join("package.json");
    let publish = |version: &str, preview: &str, test: &str| {
        write(
            &manifest,
            &json!({"version": version, "scripts": {
                "preview": preview, "dev": "vite", "test": test
            }})
            .to_string(),
        );
    };
    let suggested = || {
        ok(
            &t,
            "config.resolve",
            json!({"repo_path": fx.repo_str(), "section": "project"}),
        )["suggested"]
            .clone()
    };
    publish("1.0.0", " ", "vitest");
    assert_eq!(suggested()["preview_command"], json!([npm, "run", "dev"]));
    let argv = [npm, "run", "test"].map(str::to_owned);
    t.set_project_test_command(
        &fx.repo,
        CommandAnswer::Confirmed(&argv),
        LintAnswer::Unasked,
    )
    .unwrap();
    let project = || t.workflow_project_config(&fx.repo).unwrap();
    let confirmed = project()["test_command_fingerprint"].clone();
    assert_eq!(confirmed.as_str().unwrap().len(), 64);
    publish("1.1.0", " ", "vitest");
    assert_eq!(project()["test_command_current_fingerprint"], confirmed);
    publish("1.1.0", " ", "vitest run");
    let changed = project();
    assert_ne!(changed["test_command_current_fingerprint"], confirmed);
    assert_eq!(changed["test_command_fingerprint"], confirmed);
    publish("1.1.0", "vite preview", "vitest run");
    assert_eq!(
        suggested()["preview_command"],
        json!([npm, "run", "preview"])
    );
}

#[test]
fn scalar_sections_can_be_read_as_json_but_cannot_be_exported_as_toml_documents() {
    let fx = Fx::new();
    let t = fx.threads();
    let request = |format| json!({"section": "decisions.consent", "format": format});
    let value = ok(&t, "config.resolve", request("json"));
    assert_eq!(value["value"], false);
    let error = t
        .call("config.resolve", "test", request("toml"))
        .unwrap_err();
    assert_eq!(error.code, tamma_core::ErrorCode::InvalidParams);
    assert!(error.message.starts_with("not representable as TOML:"));
}

#[test]
fn studio_validate_rejects_non_integer_thresholds_and_duplicate_task_models() {
    let fx = Fx::new();
    let t = fx.threads();
    let repo = fx.repo_str();
    let validate_json = |candidate: serde_json::Value| {
        ok(
            &t,
            "config.validate",
            json!({
                "repo_path": repo,
                "format": "json",
                "content": candidate.to_string(),
            }),
        )
    };

    // Fractional thresholds (both JSON and TOML) and non-numeric values fail with CONFIG.INVALID_VALUE.
    for candidate in [
        json!({"config":{"studio":{"switching":{"failoverAtPct":80.5},"review":{"minApprovals":1.5}}}}),
        json!({"config":{"studio":{"switching":{"failoverAtPct":80.0},"review":{"minApprovals":1.0}}}}),
        json!({"config":{"studio":{"switching":{"failoverAtPct":"80"},"review":{"minApprovals":"1"}}}}),
    ] {
        let response = validate_json(candidate);
        let paths: Vec<_> = response["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|d| d["code"] == "CONFIG.INVALID_VALUE")
            .filter_map(|d| d["path"].as_str())
            .collect();
        assert!(
            paths.contains(&"config.studio.switching.failoverAtPct")
                && paths.contains(&"config.studio.review.minApprovals"),
            "{paths:?}"
        );
        assert_eq!(response["valid"], false);
    }

    let toml_fractional = ok(
        &t,
        "config.validate",
        json!({
            "repo_path": repo,
            "format": "toml",
            "content": "[config.studio.switching]\nfailoverAtPct = 80.5\n[config.studio.review]\nminApprovals = 1.5\n",
        }),
    );
    assert_eq!(toml_fractional["valid"], false);
    let toml_paths: Vec<_> = toml_fractional["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["code"] == "CONFIG.INVALID_VALUE")
        .filter_map(|d| d["path"].as_str())
        .collect();
    assert!(
        toml_paths.contains(&"config.studio.switching.failoverAtPct")
            && toml_paths.contains(&"config.studio.review.minApprovals"),
        "{toml_paths:?}"
    );

    // Boundary integers remain accepted.
    let valid_bounds = validate_json(
        json!({"config":{"studio":{"switching":{"failoverAtPct":50},"review":{"minApprovals":0}}}}),
    );
    assert_eq!(valid_bounds["valid"], true, "{valid_bounds}");
    let valid_upper = validate_json(
        json!({"config":{"studio":{"switching":{"failoverAtPct":100},"review":{"minApprovals":3}}}}),
    );
    assert_eq!(valid_upper["valid"], true, "{valid_upper}");

    // Duplicate task models are rejected; distinct accounts for the same model remain valid.
    let dup = validate_json(
        json!({"config":{"studio":{"tasks":{"review":["provider/model","provider/model"]}}}}),
    );
    let dup_diags: Vec<_> = dup["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| {
            d["code"] == "CONFIG.INVALID_VALUE" && d["path"] == "config.studio.tasks.review"
        })
        .collect();
    assert_eq!(dup_diags.len(), 1, "{dup}");
    assert_eq!(dup["valid"], false);

    let distinct = validate_json(
        json!({"config":{"studio":{"tasks":{"review":["provider/model#a","provider/model#b"]}}}}),
    );
    assert_eq!(distinct["valid"], true, "{distinct}");
}

#[test]
fn an_unrepresentable_local_edit_preserves_the_active_file_and_generation() {
    let fx = Fx::new();
    let threads = fx.threads();
    let edit = |value| json!({"repo_path":fx.repo_str(),"scope":"local","path":"project.revision","value":value});
    ok(&threads, "config.set_local", edit(json!(3)));
    let query = || {
        ok(
            &threads,
            "config.resolve",
            json!({"repo_path":fx.repo_str(),"section":"project"}),
        )
    };
    let before = query();
    let path = fx.repo.join(".tamma/local.toml");
    let file = std::fs::read(&path).unwrap();
    let error = threads
        .call("config.set_local", "test", edit(json!([null])))
        .unwrap_err();
    assert!(
        error
            .message
            .starts_with("local config cannot be written as TOML:"),
        "the TOML write error is reported"
    );
    assert_eq!(std::fs::read(path).unwrap(), file);
    let after = query();
    assert_eq!(after["generation"], before["generation"]);
    assert_eq!(after["value"]["revision"], 3);
}

#[test]
fn every_applied_project_revision_is_readable_after_the_service_reopens() {
    let fx = Fx::new();
    let service = fx.threads();
    let edit = |revision: u64| {
        json!({
            "repo_path":fx.repo_str(), "scope":"local", "path":"project.revision", "value":revision
        })
    };
    let read = || {
        let reopened = fx.threads();
        ok(
            &reopened,
            "config.resolve",
            json!({"repo_path":fx.repo_str(),"section":"project"}),
        )
    };
    let original = i64::MAX as u64;
    ok(&service, "config.set_local", edit(original));
    let before = read();
    assert_eq!(before["value"]["revision"].as_u64(), Some(original));

    match service.call("config.set_local", "test", edit(u64::MAX)) {
        Ok(applied) => {
            assert_eq!(applied["applied"], true);
            assert_eq!(read()["value"]["revision"].as_u64(), Some(u64::MAX));
        }
        Err(_) => {
            let unchanged = read();
            assert_eq!(unchanged["generation"], before["generation"]);
            assert_eq!(unchanged["value"], before["value"]);
        }
    }
}

#[test]
fn a_project_folder_stays_registered_when_git_is_unavailable() {
    use std::{path::PathBuf, process::Command, sync::Arc};
    use tamma_threads::{Threads, ThreadsConfig};

    const CASE: &str = "TAMMA_THREADS_TEST_WITHOUT_GIT";
    if let Some(path) = std::env::var_os(CASE) {
        let dir = PathBuf::from(path);
        let folder = dir.join("notes");
        let t = Threads::open(
            ThreadsConfig::new(dir.join("state/threads")),
            Arc::new(|_| Ok(())),
        )
        .unwrap();
        let project = ok(&t, "project.add", json!({"path":folder}));
        let id = project["project_id"].as_str().unwrap();
        let params = json!({"project_id":id});
        assert_eq!(
            err_code(&t, "project.git_init", params.clone()),
            "GIT.NOT_FOUND"
        );
        assert_eq!(ok(&t, "project.git_status", params)["git"], false);
        assert!(t
            .project_folders()
            .unwrap()
            .iter()
            .any(|(project, _, _)| project == id));
        assert!(!folder.join(".git").exists());
        #[cfg(target_os = "linux")]
        {
            use std::{
                ffi::OsStr,
                os::unix::{ffi::OsStrExt, fs::symlink},
            };
            let before = t.project_folders().unwrap();
            let parent = dir.join(OsStr::from_bytes(b"notes-\xff"));
            let child = parent.join("public");
            std::fs::create_dir_all(&child).unwrap();
            for (alias, target, error) in [
                ("project", &parent, "Invalid folder name"),
                ("nested", &child, "Folder path must be UTF-8"),
            ] {
                let path = dir.join(alias);
                symlink(target, &path).unwrap();
                let result = t
                    .call("project.add", "test", json!({"path":path}))
                    .unwrap_err();
                assert_eq!(result.message, error);
            }
            assert_eq!(t.project_folders().unwrap(), before);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // The project folder moves after the initial check and before registration.
            // Git discovery runs between those operations, giving the fixture a deterministic boundary.
            let incoming = dir.join("incoming");
            std::fs::create_dir(&incoming).unwrap();
            let bin = dir.join("empty-bin");
            let git = bin.join("git");
            std::fs::write(&git, b"#!/bin/sh\n/bin/mv \"$TAMMA_THREADS_TEST_WITHOUT_GIT/incoming\" \"$TAMMA_THREADS_TEST_WITHOUT_GIT/renamed\"\nexit 1\n").unwrap();
            std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o700)).unwrap();
            let before = t.project_folders().unwrap();
            let error = t
                .call("project.add", "test", json!({"path":incoming}))
                .unwrap_err();
            assert_eq!(error.code, tamma_core::ErrorCode::InvalidParams);
            assert!(dir.join("renamed").is_dir());
            assert_eq!(
                error.message,
                std::fs::canonicalize(incoming).unwrap_err().to_string()
            );
            assert_eq!(t.project_folders().unwrap(), before);
        }
        return;
    }
    let dir = tempfile::Builder::new()
        .prefix("tamma-project")
        .tempdir()
        .unwrap();
    std::fs::create_dir(dir.path().join("notes")).unwrap();
    std::fs::create_dir(dir.path().join("empty-bin")).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_project_folder_stays_registered_when_git_is_unavailable",
        ])
        .env(CASE, dir.path())
        .env("PATH", dir.path().join("empty-bin"))
        .output()
        .unwrap();
    let report = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && report.contains("1 passed"),
        "{report}"
    );
}
