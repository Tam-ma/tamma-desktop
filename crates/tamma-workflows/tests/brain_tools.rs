//! Contract and freshness tests for generic Brain `allowed_tools` resolution and its published
//! machine-readable catalog (`crates/tamma-workflows/flows/brain-allowed-tools.v1.json`).

use std::collections::BTreeSet;
use std::path::PathBuf;

use tamma_decide::matrix::shipped_matrix;
use tamma_workflows::brain_tools::{
    all_matrix_action_tools, allowed_tools_catalog, allowed_tools_catalog_text,
    lookup_matrix_action, resolve_step_tools, ActionToolSupport, ToolAllowlistError,
    BRAIN_ALLOWED_TOOLS_FILE, BRAIN_ALLOWED_TOOLS_FORMAT, BRAIN_ALLOWED_TOOLS_SCHEMA,
    HARNESS_TOOLS,
};

fn checked_in_catalog_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("flows")
        .join(BRAIN_ALLOWED_TOOLS_FILE)
}

#[test]
fn every_shipped_matrix_action_resolves_or_is_listed_as_no_tool_yet() {
    let matrix = shipped_matrix();
    let entries = all_matrix_action_tools();
    assert_eq!(
        entries.len(),
        matrix.actions.len(),
        "every shipped matrix action must appear in brain_tools"
    );

    let mut supported_count = 0usize;
    let mut no_tool_yet_count = 0usize;
    let mut seen_keys = BTreeSet::new();

    for entry in entries {
        // Canonical dot-form and underscore-form must both resolve back to this exact action.
        assert_eq!(
            lookup_matrix_action(&entry.action_id).map(|e| e.action_id.as_str()),
            Some(entry.action_id.as_str()),
            "canonical id '{}' must resolve",
            entry.action_id
        );
        assert_eq!(
            lookup_matrix_action(&entry.underscore_name).map(|e| e.action_id.as_str()),
            Some(entry.action_id.as_str()),
            "underscore name '{}' must resolve to '{}'",
            entry.underscore_name,
            entry.action_id
        );
        assert!(
            seen_keys.insert(entry.action_id.clone()),
            "duplicate action_id {}",
            entry.action_id
        );
        assert!(
            seen_keys.insert(entry.underscore_name.clone()),
            "duplicate underscore_name {}",
            entry.underscore_name
        );
        for alias in &entry.aliases {
            assert_eq!(
                lookup_matrix_action(alias).map(|e| e.action_id.as_str()),
                Some(entry.action_id.as_str()),
                "alias '{alias}' must resolve to '{}'",
                entry.action_id
            );
        }

        let res = resolve_step_tools(std::slice::from_ref(&entry.underscore_name));
        match entry.support {
            ActionToolSupport::Supported => {
                supported_count += 1;
                assert!(
                    !entry.tools.is_empty(),
                    "supported action '{}' must derive at least one tool",
                    entry.action_id
                );
                let resolved = res.unwrap_or_else(|e| {
                    panic!(
                        "supported action '{}' ({}) failed to resolve: {e}",
                        entry.action_id, entry.underscore_name
                    )
                });
                assert!(
                    resolved.allowed_matrix_actions.contains(&entry.action_id),
                    "resolved set must record canonical id '{}'",
                    entry.action_id
                );
                assert!(
                    !resolved.harness_shell && !resolved.harness_read && !resolved.harness_write,
                    "matrix key '{}' must never grant unscoped harness channels",
                    entry.underscore_name
                );
                // Every emitted tool name must pass the driver restriction charset check.
                for tool in &resolved.tools {
                    assert!(
                        !tool.is_empty()
                            && tool.len() <= 128
                            && tool
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"_.:*-".contains(&b)),
                        "derived tool '{tool}' for '{}' is not a valid harness tool name",
                        entry.action_id
                    );
                }
            }
            ActionToolSupport::NoToolYet => {
                no_tool_yet_count += 1;
                assert!(
                    entry.tools.is_empty(),
                    "no_tool_yet action '{}' must have no tools",
                    entry.action_id
                );
                assert!(
                    entry.no_tool_reason.is_some(),
                    "no_tool_yet action '{}' must state a no_tool_reason",
                    entry.action_id
                );
                assert_eq!(
                    res,
                    Err(ToolAllowlistError::NoToolYet {
                        name: entry.underscore_name.clone(),
                        action_id: entry.action_id.clone(),
                    }),
                    "no_tool_yet action '{}' must fail closed with NoToolYet",
                    entry.action_id
                );
            }
        }
    }

    assert!(supported_count > 0, "expected supported matrix actions");
    assert!(no_tool_yet_count > 0, "expected no_tool_yet matrix actions");
}

#[test]
fn matrix_aliases_including_pr1054_resolve_to_their_canonical_actions() {
    // `#1054` remapped `iac.state.apply` to `infra.apply.production` (101, judged-only / no_tool_yet).
    let iac = lookup_matrix_action("iac_state_apply").expect("iac_state_apply alias resolves");
    assert_eq!(iac.action_id, "infra.apply.production");
    assert_eq!(iac.support, ActionToolSupport::NoToolYet);

    // Nonprod `infra.apply` requires an `env = nonprod` fact not populated on shell calls (so
    // `terraform apply` classifies as `deploy.production` 101) and is honestly `no_tool_yet`.
    let infra = lookup_matrix_action("infra_apply").expect("infra_apply resolves");
    assert_eq!(infra.action_id, "infra.apply");
    assert_eq!(infra.support, ActionToolSupport::NoToolYet);
    assert_eq!(infra.no_tool_reason, Some("unclassified_in_shell"));

    // `tracker.read` alias `tool:issue_read`.
    let issue_read = lookup_matrix_action("tool:issue_read").expect("tool:issue_read resolves");
    assert_eq!(issue_read.action_id, "tracker.read");
    assert_eq!(issue_read.support, ActionToolSupport::Supported);

    // `#1054` decision keys exist in the matrix and are clearly marked `no_tool_yet` (human gates).
    let freeze = lookup_matrix_action("change_freeze_toggle").expect("change_freeze_toggle exists");
    assert_eq!(freeze.action_id, "change_freeze.toggle");
    assert_eq!(freeze.support, ActionToolSupport::NoToolYet);

    // `#1054` git.history.rewrite exists and is clearly reported.
    let rewrite = lookup_matrix_action("git_history_rewrite").expect("git_history_rewrite exists");
    assert_eq!(rewrite.action_id, "git.history.rewrite");
}

#[test]
fn tracker_read_grants_scoped_shell_without_writes_proxy_or_test_gate() {
    let resolved = resolve_step_tools(&["tracker_read".to_owned()]).expect("tracker_read resolves");
    assert!(resolved.allowed_matrix_actions.contains("tracker.read"));
    assert_eq!(
        resolved.tools,
        vec!["Bash".to_owned()],
        "tracker_read must only grant concrete runnable tools (no mcp__* wildcard or token-gated tools)"
    );
    assert!(!resolved.write, "tracker_read must not grant writes");
    assert!(
        !resolved.harness_shell,
        "tracker_read must not grant unscoped harness shell"
    );
    assert!(
        !resolved.mutating_matrix_shell,
        "tracker_read is read-only shell"
    );
    assert!(
        !resolved.has_non_readonly_matrix_action,
        "tracker_read is read-only for triage"
    );
    assert!(!resolved.tests && !resolved.lint, "no test gate");
    assert!(
        !resolved.needs_worktree(),
        "read-only tracker_read must not require a worktree"
    );
}

#[test]
fn catalog_marks_unrunnable_categories_honestly_and_lists_all_forms_in_no_tool_yet_names() {
    let parsed = allowed_tools_catalog();
    let no_tool_names: BTreeSet<&str> = parsed["no_tool_yet_names"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    // Always-human (101) actions must be no_tool_yet with dot, underscore, and alias forms listed.
    let secrets = lookup_matrix_action("fs_read_secrets").unwrap();
    assert_eq!(secrets.support, ActionToolSupport::NoToolYet);
    assert_eq!(secrets.no_tool_reason, Some("always_human"));
    assert!(no_tool_names.contains("fs.read.secrets"));
    assert!(no_tool_names.contains("fs_read_secrets"));

    // Workflow-step sleep refusal (`schedule.create`).
    let sched = lookup_matrix_action("schedule_create").unwrap();
    assert_eq!(sched.support, ActionToolSupport::NoToolYet);
    assert_eq!(sched.no_tool_reason, Some("workflow_step_sleep_refused"));

    // TurnRegistry proxy actions (`mcp.servers.read`, `mcp.servers.call`).
    let mcp_read = lookup_matrix_action("mcp_servers_read").unwrap();
    assert_eq!(mcp_read.support, ActionToolSupport::NoToolYet);
    assert_eq!(mcp_read.no_tool_reason, Some("turn_registry_required"));

    // Agent-token-gated `tamma-mcp` actions (e.g. `thread.message`).
    let thread_msg = lookup_matrix_action("thread_message").unwrap();
    assert_eq!(thread_msg.support, ActionToolSupport::NoToolYet);
    assert_eq!(thread_msg.no_tool_reason, Some("agent_token_required"));

    // External-MCP-only actions without command_map forms (e.g. `forge.pr.create`).
    let pr_create = lookup_matrix_action("forge_pr_create").unwrap();
    assert_eq!(pr_create.support, ActionToolSupport::NoToolYet);
    assert_eq!(pr_create.no_tool_reason, Some("external_mcp_unclassified"));

    // Alias forms of no_tool_yet actions are included in `no_tool_yet_names` too.
    assert!(no_tool_names.contains("iac.state.apply"));
    assert!(no_tool_names.contains("iac_state_apply"));

    // No supported entry ever emits the wide `mcp__*` wildcard.
    for entry in all_matrix_action_tools() {
        assert!(
            !entry.tools.iter().any(|t| t == "mcp__*" || t.contains('*')),
            "entry '{}' must not emit wildcard tool names: {:?}",
            entry.action_id,
            entry.tools
        );
    }
}

#[test]
fn mixed_harness_and_matrix_names_and_error_reporting() {
    let mixed = resolve_step_tools(&[
        "read".to_owned(),
        "grep".to_owned(),
        "tracker_read".to_owned(),
        "web_fetch".to_owned(),
    ])
    .expect("mixed names resolve");
    assert!(mixed.harness_read);
    assert!(!mixed.harness_write);
    assert!(!mixed.harness_shell);
    assert!(mixed.matrix_shell);
    assert!(!mixed.write);
    assert!(mixed.allowed_matrix_actions.contains("tracker.read"));
    assert!(mixed.allowed_matrix_actions.contains("web.fetch"));
    assert!(mixed.tools.iter().any(|t| t == "Read"));
    assert!(mixed.tools.iter().any(|t| t == "Grep"));
    assert!(mixed.tools.iter().any(|t| t == "Bash"));
    assert!(mixed.tools.iter().any(|t| t == "WebFetch"));

    // Unknown tool fails and names the unrecognized entry.
    let err = resolve_step_tools(&["read".to_owned(), "totally_made_up_tool".to_owned()])
        .expect_err("unknown name must fail");
    assert_eq!(
        err,
        ToolAllowlistError::UnknownTool {
            name: "totally_made_up_tool".to_owned()
        }
    );
    assert!(err.to_string().contains("totally_made_up_tool"));
    assert_eq!(err.receipt_reason(), "provider_turn.invalid_tool_allowlist");

    // Known matrix action with no tool yet fails clearly rather than silently skipping it.
    let err = resolve_step_tools(&["read".to_owned(), "secret_rotate".to_owned()])
        .expect_err("no_tool_yet action must fail clearly");
    assert_eq!(
        err,
        ToolAllowlistError::NoToolYet {
            name: "secret_rotate".to_owned(),
            action_id: "secret.rotate".to_owned(),
        }
    );
    assert!(err.to_string().contains("secret.rotate"));
    assert!(err.to_string().contains("secret_rotate"));
    assert_eq!(err.receipt_reason(), "provider_turn.tool_unavailable");
}

#[test]
fn the_checked_in_brain_allowed_tools_catalog_is_current() {
    let generated = allowed_tools_catalog_text();
    let parsed = allowed_tools_catalog();
    assert_eq!(parsed["schema"], BRAIN_ALLOWED_TOOLS_SCHEMA);
    assert_eq!(parsed["format"], BRAIN_ALLOWED_TOOLS_FORMAT);
    assert_eq!(
        parsed["harness_tools"].as_array().unwrap().len(),
        HARNESS_TOOLS.len()
    );
    assert_eq!(
        parsed["matrix_actions"].as_array().unwrap().len(),
        shipped_matrix().actions.len()
    );

    let path = checked_in_catalog_path();
    if std::env::var_os("TAMMA_UPDATE_BRAIN_TOOLS").is_some() {
        std::fs::write(&path, &generated).expect("write brain-allowed-tools.v1.json");
    }
    let on_disk = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "missing {} ({e}); run `TAMMA_UPDATE_BRAIN_TOOLS=1 cargo test -p tamma-workflows --test brain_tools the_checked_in_brain_allowed_tools_catalog_is_current`",
            path.display()
        )
    });
    assert_eq!(
        on_disk, generated,
        "{} is out of date; run `TAMMA_UPDATE_BRAIN_TOOLS=1 cargo test -p tamma-workflows --test brain_tools the_checked_in_brain_allowed_tools_catalog_is_current`",
        path.display()
    );
}
