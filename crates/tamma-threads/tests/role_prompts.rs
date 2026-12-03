//! The vendored SaaS role+action prompt store: resolution order (project → user → built-in
//! action → built-in `_system` → error), the stage map, and the Settings → Agents → Prompts
//! methods (list with source, edit writes the user layer, reset removes the override).
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{err_code, ok, Fx};
use serde_json::json;
use tamma_threads::config::{self, role_prompts, Inputs, Layer};
use tamma_workflows::role_prompts::{stage_prompt, STAGE_PROMPTS};

fn write(p: &std::path::Path, body: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

fn resolve(fx: &Fx) -> config::Resolved {
    config::resolve(&Inputs {
        global_dir: Some(fx.home.clone()),
        repo_root: Some(fx.repo.clone()),
        ..Inputs::default()
    })
}

const USER: &str = "---\nversion: 9\n---\nUser override for {{role}}.\n";
const PROJECT: &str = "---\nversion: 10\n---\nProject override for {{role}}.\n";

#[test]
fn the_vendored_store_is_built_in_and_valid() {
    let r = config::resolve(&Inputs::default());
    assert!(!r.has_errors(), "{:?}", r.errors());
    assert_eq!(role_prompts::SAAS_PROMPTS.len(), 124);
    assert_eq!(role_prompts::SAAS_PROMPTS_COMMIT.len(), 40);
    for (role, action, body) in role_prompts::SAAS_PROMPTS {
        let key = role_prompts::key(role, action);
        assert_eq!(r.value["prompts"][&key]["body"], *body, "{key}");
        assert!(body.starts_with("---\n"), "{key} keeps its front matter");
    }
    let roles = role_prompts::wire_roles();
    assert_eq!(roles.len(), 11);
    for role in roles {
        assert!(
            r.value["prompts"][role_prompts::key(role, "_system")].is_object(),
            "{role} has a _system prompt"
        );
    }
    let p = role_prompts::resolve(&r, "developer", "implement-fix").unwrap();
    assert_eq!(
        p.front_matter.variables,
        [
            "role",
            "workItemJson",
            "planJson",
            "currentTask",
            "conventions",
            "codeContext"
        ]
    );
    assert_eq!(p.front_matter.enable_tools, Some(true));
    assert_eq!(p.front_matter.max_tokens, Some(16384));
    assert_eq!(p.front_matter.version, Some(1));
    assert!(p
        .template()
        .starts_with("You are a {{role}} implementing a bug fix."));
}

#[test]
fn resolution_order_is_project_then_user_then_builtin() {
    let fx = Fx::new();
    let builtin = role_prompts::resolve(&resolve(&fx), "developer", "implement-feature").unwrap();
    assert_eq!(builtin.source, role_prompts::Source::Builtin);
    assert_eq!(builtin.key, "roles/developer/implement-feature");
    assert!(!builtin.system_fallback);

    write(
        &fx.home
            .join("templates/prompts/roles/developer/implement-feature.md"),
        USER,
    );
    let user = role_prompts::resolve(&resolve(&fx), "developer", "implement-feature").unwrap();
    assert_eq!(user.source, role_prompts::Source::User);
    assert_eq!(user.layer, "global");
    assert_eq!(user.raw, USER);
    assert_eq!(user.front_matter.version, Some(9));

    write(
        &fx.repo
            .join(".tamma/templates/prompts/roles/developer/implement-feature.md"),
        PROJECT,
    );
    let project = role_prompts::resolve(&resolve(&fx), "developer", "implement-feature").unwrap();
    assert_eq!(project.source, role_prompts::Source::Project);
    assert_eq!(project.layer, "repo");
    assert_eq!(project.raw, PROJECT);

    // local.toml is the project layer too, and outranks the committed file.
    write(
        &fx.repo.join(".tamma/local.toml"),
        "[prompts.\"roles/developer/implement-feature\"]\nbody = \"Local {{role}}.\"\n",
    );
    let local = role_prompts::resolve(&resolve(&fx), "developer", "implement-feature").unwrap();
    assert_eq!(local.source, role_prompts::Source::Project);
    assert_eq!(local.layer, "local");

    // A Desktop role name resolves to the same wire role.
    let via_alias =
        role_prompts::resolve(&resolve(&fx), "implementer", "implement-feature").unwrap();
    assert_eq!(via_alias.role, "developer");
    assert_eq!(via_alias.layer, "local");
}

#[test]
fn a_missing_action_falls_back_to_the_role_system_prompt() {
    let fx = Fx::new();
    let r = resolve(&fx);
    let p = role_prompts::resolve(&r, "tester", "no-such-action").unwrap();
    assert!(p.system_fallback);
    assert_eq!(p.key, "roles/tester/_system");
    assert_eq!(p.source, role_prompts::Source::Builtin);
    // The generic Desktop role prompt (`roles/tester`) never answers a role+action request.
    assert_ne!(
        p.raw,
        r.value["prompts"]["roles/tester"]["body"].as_str().unwrap()
    );
    assert!(!role_prompts::render(&r, "tester", "no-such-action")
        .unwrap()
        .contains("You are the Tamma"));
}

#[test]
fn a_missing_prompt_fails_loud() {
    let fx = Fx::new();
    let mut r = resolve(&fx);
    // Unknown roles never borrow another role's prompt.
    let e = role_prompts::resolve(&r, "nobody", "implement-feature").unwrap_err();
    assert!(e.to_string().contains("no prompt for role `nobody`"));
    assert!(role_prompts::resolve(&r, "developer", "../escape").is_err());
    // With the built-in `_system` gone too, nothing answers: an error, not the generic prompt.
    for l in &mut r.layers {
        if l.layer == Layer::Builtin {
            l.doc["prompts"]
                .as_object_mut()
                .unwrap()
                .remove("roles/tester/_system");
        }
    }
    assert!(r.value["prompts"]["roles/tester"].is_object());
    let e = role_prompts::resolve(&r, "tester", "no-such-action").unwrap_err();
    assert_eq!(e.role, "tester");
    assert!(role_prompts::render(&r, "tester", "no-such-action").is_err());

    // Through the daemon: PROMPT.NOT_FOUND.
    let t = fx.threads();
    let err = t.role_prompt(None, "nobody", "plan").unwrap_err();
    assert_eq!(err.stable_code(), Some("PROMPT.NOT_FOUND"));
}

#[test]
fn every_stage_resolves_a_role_action_prompt() {
    let fx = Fx::new();
    let r = resolve(&fx);
    let expected = [
        ("plan", false, "architect", "plan-system-design"),
        ("implement", false, "developer", "implement-feature"),
        ("implement", true, "developer", "implement-fix"),
        ("test_spec", false, "tester", "write-tests"),
        ("diff_review", false, "senior_developer", "code-review"),
        ("docs", false, "tech_writer", "write-user-docs"),
        ("triage", false, "product_owner", "triage-intake"),
        ("accept", false, "product_owner", "review-acceptance"),
    ];
    for (stage, bug, role, action) in expected {
        let entry = stage_prompt(stage, bug).unwrap();
        assert_eq!((entry.role, entry.action), (role, action), "{stage}");
        let p = role_prompts::resolve(&r, entry.role, entry.action).unwrap();
        assert!(
            !p.system_fallback,
            "{stage}: {role}/{action} exists at the pinned commit"
        );
        assert_eq!(p.source, role_prompts::Source::Builtin);
        let text = role_prompts::render(&r, entry.role, entry.action).unwrap();
        assert!(!text.contains("{{"), "{stage}: every placeholder is filled");
        assert!(
            !text.starts_with("---"),
            "{stage}: front matter is stripped"
        );
    }
    for entry in STAGE_PROMPTS {
        assert!(role_prompts::resolve(&r, entry.role, entry.action).is_ok());
    }
    // The rendered text leads with the role's system prompt.
    let text = role_prompts::render(&r, "developer", "implement-fix").unwrap();
    assert!(text.starts_with("You are an expert software developer"));
    assert!(text.contains("You are a developer implementing a bug fix."));
}

#[test]
fn desktop_roles_map_onto_wire_roles() {
    for (desktop, wire) in [
        ("developer", "developer"),
        ("implementer", "developer"),
        ("tester", "tester"),
        ("architect", "architect"),
        ("reviewer", "senior_developer"),
        ("writer", "tech_writer"),
        ("ux_designer", "ux_designer"),
        ("ux-designer", "ux_designer"),
        ("lead", "senior_developer"),
        ("orchestrator", "project_manager"),
    ] {
        assert_eq!(role_prompts::wire_role(desktop), Some(wire), "{desktop}");
    }
    // Every alias the SaaS persona table names is a wire role with prompts.
    for (from, _) in config::builtin::ALIASES {
        if ["orc", "coder", "writer", "triager"].contains(from) {
            continue;
        }
        assert_eq!(role_prompts::wire_role(from), Some(*from), "{from}");
    }
    assert_eq!(role_prompts::wire_role("nobody"), None);
}

#[test]
fn settings_lists_edits_and_resets_prompts() {
    let fx = Fx::new();
    let t = fx.threads();
    let repo = fx.repo_str();
    let list = ok(&t, "config.prompts", json!({"repo_path": repo}));
    assert_eq!(list["commit"], role_prompts::SAAS_PROMPTS_COMMIT);
    assert_eq!(list["prompts"].as_array().unwrap().len(), 124);
    let find = |list: &serde_json::Value, role: &str, action: &str| {
        list["prompts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["role"] == role && p["action"] == action)
            .cloned()
            .unwrap()
    };
    let entry = find(&list, "senior_developer", "code-review");
    assert_eq!(entry["source"], "builtin");
    assert_eq!(entry["stages"], json!(["review"]));
    assert_eq!(entry["user_override"], false);
    assert_eq!(entry["front_matter"]["maxTokens"], 8192);
    assert_eq!(
        list["stages"].as_array().unwrap().len(),
        STAGE_PROMPTS.len()
    );

    // Edit writes the user layer.
    let edited = ok(
        &t,
        "config.prompt_set",
        json!({"role": "senior_developer", "action": "code-review", "body": USER, "repo_path": repo}),
    );
    assert_eq!(edited["source"], "user");
    assert_eq!(edited["user_override"], true);
    assert_eq!(edited["body"], USER);
    let file = fx
        .home
        .join("templates/prompts/roles/senior_developer/code-review.md");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), USER);
    assert!(t
        .role_prompt(Some(&fx.repo), "reviewer", "code-review")
        .unwrap()
        .contains("User override for senior developer."));

    // A repository file outranks it, and Settings says so.
    write(
        &fx.repo
            .join(".tamma/templates/prompts/roles/senior_developer/code-review.md"),
        PROJECT,
    );
    let list = ok(&t, "config.prompts", json!({"repo_path": repo}));
    let entry = find(&list, "senior_developer", "code-review");
    assert_eq!(entry["source"], "project");
    assert_eq!(entry["user_override"], true);
    std::fs::remove_dir_all(fx.repo.join(".tamma/templates")).unwrap();

    // Reset removes the override.
    let reset = ok(
        &t,
        "config.prompt_reset",
        json!({"role": "senior_developer", "action": "code-review", "repo_path": repo}),
    );
    assert_eq!(reset["source"], "builtin");
    assert_eq!(reset["user_override"], false);
    assert!(!file.exists());
    // Resetting again is harmless.
    ok(
        &t,
        "config.prompt_reset",
        json!({"role": "senior_developer", "action": "code-review"}),
    );

    // Only entries the store knows, with sane bodies.
    for bad in [
        json!({"role": "nobody", "action": "code-review", "body": "x"}),
        json!({"role": "../x", "action": "code-review", "body": "x"}),
        json!({"role": "senior_developer", "action": "made-up", "body": "x"}),
    ] {
        assert_eq!(
            err_code(&t, "config.prompt_set", bad),
            "PROMPT.UNKNOWN_ROLE_ACTION"
        );
    }
    assert_eq!(
        err_code(
            &t,
            "config.prompt_set",
            json!({"role": "tester", "action": "write-tests", "body": "Broken {{ placeholder"}),
        ),
        "CONFIG.TEMPLATE_SYNTAX"
    );
    assert!(t
        .call(
            "config.prompt_set",
            "test",
            json!({"role": "tester", "action": "write-tests", "body": "  "}),
        )
        .is_err());
}

#[cfg(unix)]
#[test]
fn edits_never_write_through_a_symlink() {
    let fx = Fx::new();
    let t = fx.threads();
    let outside = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(fx.home.join("templates/prompts")).unwrap();
    std::os::unix::fs::symlink(outside.path(), fx.home.join("templates/prompts/roles")).unwrap();
    assert!(t
        .call(
            "config.prompt_set",
            "test",
            json!({"role": "tester", "action": "write-tests", "body": "x"}),
        )
        .is_err());
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
}
