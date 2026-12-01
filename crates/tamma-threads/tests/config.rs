//! D9-3: four-layer resolution with field-level provenance, validation (with line numbers),
//! TOML / JSON round-trip, atomic local writes with generation fencing, governance floors,
//! context mounts and pinned workflow versions.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{err_code, ok, Fx};
use serde_json::json;

fn write(p: &std::path::Path, body: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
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
    // Repo (<repo>/.tamma): autonomy, a template override, a workflow and an adapter file.
    write(&fx.repo.join(".tamma/config.toml"), "autonomy = 80\n");
    write(
        &fx.repo.join(".tamma/templates/documents/plan.md"),
        "# Plan for {{title}}\n\n{{body}}\n",
    );
    write(
        &fx.repo.join(".tamma/workflows/ship.yaml"),
        "id: ship\nversion: 1\nstages:\n  - id: design\n    kind: produce\n    role: architect\n    document: design\n  - id: build\n    kind: implement\n    role: developer\n    isolation: worktree\n    depends_on: [design]\n  - id: review\n    kind: panel\n    role: reviewer\n    document: review\n    members: 2\n    depends_on: [build]\n",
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
    assert_eq!(prov("workflows.ship")["found"], true);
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
    let ci = ok(
        &t,
        "config.validate",
        json!({"repo_path": repo, "format": "json", "content": json!({"workflows": {"x": {"id": "x", "version": 1, "stages": [{"id": "a", "kind": "produce", "role": "planner", "document": "plan", "runner": "ci"}]}}}).to_string()}),
    );
    assert!(ci["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["code"] == "DELEGATION.CI_DISPATCH_FORBIDDEN"));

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
fn workflow_runs_stay_pinned_and_mounts_respect_repo_trust() {
    let fx = Fx::new();
    layered(&fx);
    let t = fx.threads();
    let repo = fx.repo_str();
    let th = ok(
        &t,
        "thread.create",
        json!({"title": "Ship it", "repo_path": repo, "workflow": "ship"}),
    );
    let run = th["root_workflow_id"].as_str().unwrap().to_owned();
    let pinned =
        ok(&t, "thread.get", json!({"thread_id": th["thread_id"]}))["pinned_workflow"].clone();
    assert_eq!(pinned["definition_id"], "ship");
    assert_eq!(pinned["version"], 1);
    let digest = pinned["digest"].clone();
    // Editing the catalog does not change the running workflow's definition.
    write(&fx.repo.join(".tamma/workflows/ship.yaml"), "id: ship\nversion: 2\nstages:\n  - id: design\n    kind: produce\n    role: architect\n    document: design\n");
    let after =
        ok(&t, "thread.get", json!({"thread_id": th["thread_id"]}))["pinned_workflow"].clone();
    assert_eq!(after["version"], 1);
    assert_eq!(after["digest"], digest);
    let next = ok(
        &t,
        "thread.create",
        json!({"title": "Ship again", "repo_path": repo, "workflow": "ship"}),
    );
    let next_pin =
        ok(&t, "thread.get", json!({"thread_id": next["thread_id"]}))["pinned_workflow"].clone();
    assert_eq!(next_pin["version"], 2, "new runs pick up the edit");
    assert_ne!(next["root_workflow_id"], run);
    assert_eq!(fx.count("WORKFLOW.DEFINITION.PINNED"), 2);

    // CI-runner stages never compile.
    write(&fx.repo.join(".tamma/workflows/ci.yaml"), "id: ci\nversion: 1\nstages:\n  - id: a\n    kind: produce\n    role: planner\n    document: plan\n    runner: ci\n");
    assert_eq!(
        err_code(
            &t,
            "thread.create",
            json!({"title": "x", "repo_path": repo, "workflow": "ci"})
        ),
        "DELEGATION.CI_DISPATCH_FORBIDDEN"
    );
    std::fs::remove_file(fx.repo.join(".tamma/workflows/ci.yaml")).unwrap();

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
    write(
        &fx.home.join("config.toml"),
        &format!("trusted_repos = [\"{}\"]\n", fx.repo.display()),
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
        &format!(
            "autonomy = 80\ntrusted_repos = [\"{}\"]\n",
            fx.repo.display()
        ),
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
    std::os::unix::fs::symlink(outside.join("agents"), fx.repo.join(".tamma/agents")).unwrap();
    std::fs::create_dir_all(fx.repo.join(".tamma/skills")).unwrap();
    std::os::unix::fs::symlink(
        outside.join("skills/evil"),
        fx.repo.join(".tamma/skills/evil"),
    )
    .unwrap();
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
    std::os::unix::fs::symlink(fx2.base.join("elsewhere"), fx2.repo.join(".tamma")).unwrap();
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
