//! Layer 1: the built-in Tamma catalog compiled into `tammad`.
//!
//! Every default agent role (plus legacy persona aliases), role/task/review/handoff prompts, a
//! renderable template for each of D4's 17 canonical document types, forge templates, the
//! standard YAML workflow catalog and the platform governance floors.

use serde_json::{json, Map, Value};
use tamma_workflows::documents::DocumentTypeKey;

use super::Asset;

/// Default role catalog: `(id, display name, description, default workspace mode, produces)`.
const ROLES: &[(&str, &str, &str, &str, &[&str])] = &[
    (
        "orchestrator",
        "Orchestrator (orc)",
        "Resident orchestrator: delegates, inspects and settles the thread tree.",
        "shared",
        &["prose"],
    ),
    (
        "analyst",
        "Analyst",
        "Assesses ambiguity and drafts clarifications and acceptance criteria.",
        "shared",
        &[
            "ambiguity-assessment",
            "clarification",
            "acceptance-criteria",
        ],
    ),
    (
        "researcher",
        "Researcher",
        "Gathers evidence-cited findings about the codebase and issue.",
        "shared",
        &["findings"],
    ),
    (
        "architect",
        "Architect",
        "Designs the change: components, interfaces and trade-offs.",
        "worktree",
        &["design", "threat-model"],
    ),
    (
        "planner",
        "Planner",
        "Decomposes work into ordered, testable plans and sprint plans.",
        "shared",
        &[
            "plan",
            "decomposition",
            "sprint-plan",
            "backlog-ordering",
            "test-plan",
        ],
    ),
    (
        "implementer",
        "Implementer",
        "Writes production code and unit/integration tests inside an isolated Git worktree.",
        "worktree",
        &["prose", "test-spec"],
    ),
    (
        "reviewer",
        "Reviewer",
        "Reviews a pinned revision against the plan, tests and rubric.",
        "shared",
        &["review"],
    ),
    (
        "tester",
        "Tester",
        "Specifies and runs tests; reports coverage and regressions.",
        "worktree",
        &["test-spec", "test-plan"],
    ),
    (
        "debugger",
        "Debugger",
        "Reproduces and diagnoses failures.",
        "worktree",
        &["diagnosis"],
    ),
    (
        "ux-designer",
        "UX Designer",
        "Specifies user experience flows and states.",
        "shared",
        &["ux-spec"],
    ),
    (
        "tech-writer",
        "Technical Writer",
        "Writes release notes and user-facing documentation.",
        "shared",
        &["prose"],
    ),
    (
        "devops",
        "DevOps",
        "Maintains local build, CI configuration and release automation.",
        "worktree",
        &["prose"],
    ),
    (
        "security",
        "Security",
        "Threat-models changes and reviews security findings.",
        "shared",
        &["threat-model", "review"],
    ),
];

/// The ids of the built-in roles a thread can be delegated to (`orchestrator`, `implementer`,
/// `security`, ...): the AI turns the orchestrator's delegation runs as on this computer.
pub fn role_ids() -> impl Iterator<Item = &'static str> {
    ROLES.iter().map(|(id, ..)| *id)
}

/// The role-scoped tool that lets a role use the design service (the Juice connector).
pub const DESIGN_TOOL: &str = tamma_workflows::design_tools::ROLE_TOOL;
/// The one built-in role that has [`DESIGN_TOOL`].
pub const DESIGNER_ROLE: &str = "ux-designer";

/// Legacy persona keys (Tamma SaaS) and desktop role names → canonical role ids.
pub const ALIASES: &[(&str, &str)] = &[
    ("developer", "implementer"),
    ("senior_developer", "implementer"),
    ("product_owner", "analyst"),
    ("project_manager", "planner"),
    ("scrum_master", "planner"),
    ("tech_writer", "tech-writer"),
    ("ux_designer", "ux-designer"),
    ("orc", "orchestrator"),
    ("coder", "implementer"),
    ("writer", "tech-writer"),
    ("triager", "analyst"),
];

fn role(id: &str, name: &str, desc: &str, ws: &str, produces: &[&str]) -> Value {
    let (allowed, denied, chain, max_concurrent): (&[&str], &[&str], &str, u32) = match ws {
        "worktree" => (
            &[
                "file_read",
                "file_edit",
                "shell_exec",
                "git_local",
                "test_run",
                "doc_emit",
            ],
            &["pr_merge", "git_force_push", "linear_delete"],
            "coding-primary",
            3,
        ),
        _ => (
            &["file_read", "git_local", "doc_emit"],
            &["file_edit", "pr_merge", "git_force_push", "linear_delete"],
            "reasoning-primary",
            4,
        ),
    };
    // The design service (Juice) is the designer's alone. Another role gets it only when the
    // person adds it to that role's `allowed_tools` in their own configuration.
    let mut allowed: Vec<&str> = allowed.to_vec();
    if id == DESIGNER_ROLE {
        allowed.push(DESIGN_TOOL);
    }
    let chain = if id == "reviewer" || id == "security" {
        "review-panel"
    } else {
        chain
    };
    let persona: Vec<&str> = ALIASES
        .iter()
        .filter(|(_, to)| *to == id)
        .map(|(from, _)| *from)
        .collect();
    json!({
        "id": id,
        "display_name": name,
        "description": desc,
        "prompt_template": format!("roles/{id}"),
        "provider_chain": chain,
        "routing_role": id,
        "default_workspace_mode": ws,
        "allowed_tools": allowed,
        "denied_tools": denied,
        "produces_documents": produces,
        "max_turns": 80,
        "max_concurrent_instances": max_concurrent,
        "mcp_mounts": ["tamma-mcp"],
        "persona_keys": persona,
    })
}

fn prompt(body: String) -> Value {
    Asset::new(body).to_value()
}

/// The built-in layer document (same shape as a loaded file layer).
pub fn document() -> Value {
    let mut roles = Map::new();
    for (id, name, desc, ws, produces) in ROLES {
        roles.insert((*id).to_owned(), role(id, name, desc, ws, produces));
    }
    let mut aliases = Map::new();
    for (from, to) in ALIASES {
        aliases.insert((*from).to_owned(), json!(to));
    }

    let mut prompts = Map::new();
    for (id, name, desc, _, _) in ROLES {
        prompts.insert(
            format!("roles/{id}"),
            prompt(format!(
                "You are the Tamma {name} ({{{{role}}}}).\n{desc}\n\nProject: {{{{project}}}}\nTask: {{{{task}}}}\n"
            )),
        );
    }
    // The SaaS role+action prompt store, front matter included.
    for (key, body) in super::role_prompts::builtin_entries() {
        prompts.insert(key, prompt(body.to_owned()));
    }
    prompts.insert(
        "tasks/brief".into(),
        prompt("Task brief for {{role}}:\n{{task}}\n\nContext:\n{{context}}\n".into()),
    );
    prompts.insert(
        "handoff/context-handoff".into(),
        prompt("Context handoff from {{from}} to {{to}}.\nCompleted: {{completed}}\nRemaining: {{remaining}}\n".into()),
    );
    prompts.insert(
        "review/rubric".into(),
        prompt("Review {{subject}} at revision {{revision}}.\nReturn JSON: {\"verdict\": \"approve|request_changes\", \"findings\": [...]}\n".into()),
    );
    prompts.insert(
        "review/panel-aggregate".into(),
        prompt("Unified panel review of {{subject}}: {{members}} independent reviewers.\n".into()),
    );

    let mut documents = Map::new();
    for key in DocumentTypeKey::ALL {
        documents.insert(
            key.wire().to_owned(),
            prompt(format!(
                "# {{{{title}}}}\n\n<!-- tamma:document type={wire} schema=1 -->\n\n## {name}\n\n{{{{summary}}}}\n",
                wire = key.wire(),
                name = key.name()
            )),
        );
    }

    let mut forge = Map::new();
    for (k, body) in [
        (
            "pr-body",
            "## Summary\n{{summary}}\n\n## Test plan\n{{test_plan}}\n",
        ),
        ("commit-message", "{{type}}: {{subject}}\n\n{{body}}\n"),
        (
            "issue-story",
            "# {{title}}\n\nAs a {{persona}}, I want {{goal}}.\n",
        ),
        ("linear-document", "# {{title}}\n\n{{body}}\n"),
    ] {
        forge.insert(k.to_owned(), prompt(body.to_owned()));
    }

    let mut conventions = Map::new();
    conventions.insert(
        "tamma-core".into(),
        prompt("Prefer small, reviewed, test-backed changes. Never commit secrets.\n".into()),
    );

    json!({
        "agents": {"messaging":{"enabled":true,"cross_project":false}},
        "project": {
            "test_command": [],
            "test_command_declined": false,
            "test_command_fingerprint": "",
            "lint_command": [],
            "lint_command_fingerprint": "",
            "lint_command_declined": [],
            "build_command": [],
            "preview_command": [],
            "preview_url": "",
            "visual_verify": "auto",
            "setup": "",
            "setup_env": [],
            "thread_mode": "worktree",
            "jev_reasoning": false
        },
        "config": {
            "autonomy": 75,
            "max_depth": 4,
            "max_concurrent_threads": 8,
            "trusted_repos": [],
            "aliases": Value::Object(aliases),
            "studio": studio_default(),
        },
        "providers": {},
        "chains": {},
        "governance": {
            "min_autonomy": 0,
            "max_autonomy": 100,
            "allow_ci_agent_dispatch": false,
            "always_escalate": ["effect:forge.pr.merge", "effect:git.push.force", "effect:repo.delete", "effect:deploy.production", "effect:secret.rotate"],
            "denied_actions": [],
            "panel": {"min_members": 2, "max_members": 3, "require_distinct_families": true},
        },
        "connectors": {},
        "decisions": tamma_decide::DecisionSettings::default(),
        "mcp": {"servers": {"tamma-mcp": {"builtin": true, "required": true, "roles": ["*"]}}},
        "roles": Value::Object(roles),
        "prompts": Value::Object(prompts),
        "documents": Value::Object(documents),
        "forge": Value::Object(forge),
        "conventions": Value::Object(conventions),
        "skills": {},
    })
}

/// The desktop `StudioConfig` "balanced-75" preset (apps/desktop `presetConfig`).
pub fn studio_default() -> Value {
    json!({
        "preset": "balanced-75",
        "autonomy": 75,
        "switching": {"autoWithinTier": true, "autoReturnOnRecovery": true, "failoverAtPct": 90},
        "review": {"humanOnBreaking": true, "minApprovals": 1},
        "tasks": {
            "research": ["anthropic/claude-sonnet", "openai/gpt-5-codex", "google/gemini-pro"],
            "clarity": ["anthropic/claude-sonnet", "openai/gpt-5-codex", "google/gemini-pro"],
            "planning": ["anthropic/claude-opus", "openai/gpt-5-codex", "google/gemini-pro"],
            "testing": ["moonshot/kimi-k2", "anthropic/claude-sonnet"],
            "coding": ["anthropic/claude-sonnet", "openai/gpt-5-codex", "moonshot/kimi-k2"],
            "review": ["openai/gpt-5-codex", "anthropic/claude-opus"],
            "debug": ["anthropic/claude-sonnet", "openai/gpt-5-codex", "moonshot/kimi-k2"],
            "chat": ["anthropic/claude-sonnet", "openai/gpt-5-codex", "google/gemini-pro"],
            "docs": ["google/gemini-pro", "anthropic/claude-sonnet"],
        },
        "roles": {
            "orc": {"allow": [], "deny": []},
            "researcher": {"allow": [], "deny": []},
            "analyst": {"allow": [], "deny": []},
            "architect": {"allow": [], "deny": []},
            "coder": {"allow": [], "deny": []},
            "reviewer": {"allow": [], "deny": []},
            "tester": {"allow": [], "deny": []},
            "debugger": {"allow": [], "deny": []},
            "writer": {"allow": [], "deny": []},
        },
    })
}

/// Relative "source path" of a built-in section entry (provenance display only).
pub fn source_path(section: &str, key: &str) -> String {
    match section {
        "roles" => format!("builtin:agents/{key}.toml"),
        "prompts" => format!("builtin:templates/prompts/{key}.md"),
        "documents" => format!("builtin:templates/documents/{key}.md"),
        "forge" => format!("builtin:templates/forge/{key}.md"),
        "conventions" => format!("builtin:conventions/{key}.md"),
        other => format!("builtin:{other}.toml"),
    }
}
