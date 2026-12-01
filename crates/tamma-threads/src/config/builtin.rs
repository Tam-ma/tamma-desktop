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

/// Workflow catalog shipped as YAML so the built-in layer exercises the same compiler as
/// user and repository workflows.
const WORKFLOWS: &[(&str, &str)] = &[
    ("adl-full", ADL_FULL),
    ("feature-epic", FEATURE_EPIC),
    ("bugfix-fast", BUGFIX_FAST),
    ("pr-review-and-ci-fix", PR_REVIEW_CI_FIX),
    ("security-audit", SECURITY_AUDIT),
];

const ADL_FULL: &str = "\
id: adl-full
version: 1
title: Issue to merged PR
description: Research, clarify, design, plan, TDD in a worktree, independent review panel, PR and merge.
stages:
  - {id: research, kind: produce, role: researcher, document: findings}
  - {id: clarify, kind: produce, role: analyst, document: clarification, depends_on: [research]}
  - {id: design, kind: produce, role: architect, document: design, depends_on: [clarify]}
  - {id: plan, kind: produce, role: planner, document: plan, depends_on: [design]}
  - {id: implement, kind: implement, role: implementer, isolation: worktree, depends_on: [plan]}
  - {id: review, kind: panel, role: reviewer, document: review, members: 2, depends_on: [implement]}
  - {id: accept, kind: accept, action: 'document-type:review', depends_on: [review]}
  - {id: pr, kind: effect, action: 'effect:forge.pr.create', depends_on: [accept]}
  - {id: merge, kind: effect, action: 'effect:forge.pr.merge', depends_on: [pr]}
";

const FEATURE_EPIC: &str = "\
id: feature-epic
version: 1
title: Spec to parallel stories
description: Spec, epics, stories, implementation plans and a parallel sub-thread fan-out.
stages:
  - {id: decompose, kind: produce, role: planner, document: decomposition}
  - {id: criteria, kind: produce, role: analyst, document: acceptance-criteria, depends_on: [decompose]}
  - {id: sprint, kind: produce, role: planner, document: sprint-plan, depends_on: [criteria]}
  - {id: build, kind: implement, role: implementer, isolation: worktree, fan_out: 3, depends_on: [sprint]}
  - {id: review, kind: panel, role: reviewer, document: review, members: 2, depends_on: [build]}
";

const BUGFIX_FAST: &str = "\
id: bugfix-fast
version: 1
title: Fast bug fix
description: Reproduce, diagnose, fix, regression test, PR.
stages:
  - {id: diagnose, kind: produce, role: debugger, document: diagnosis}
  - {id: tests, kind: produce, role: tester, document: test-spec, depends_on: [diagnose]}
  - {id: fix, kind: implement, role: implementer, isolation: worktree, depends_on: [tests]}
  - {id: review, kind: review, role: reviewer, document: review, depends_on: [fix]}
  - {id: pr, kind: effect, action: 'effect:forge.pr.create', depends_on: [review]}
";

const PR_REVIEW_CI_FIX: &str = "\
id: pr-review-and-ci-fix
version: 1
title: PR review and CI fix
description: Watch a PR, read CI logs locally, fix failures and reply to review threads.
stages:
  - {id: triage, kind: produce, role: debugger, document: diagnosis}
  - {id: fix, kind: implement, role: implementer, isolation: worktree, depends_on: [triage]}
  - {id: push, kind: effect, action: 'effect:git.push', depends_on: [fix]}
";

const SECURITY_AUDIT: &str = "\
id: security-audit
version: 1
title: Security audit
description: Threat model, static analysis findings and an independent findings review.
stages:
  - {id: threat_model, kind: produce, role: security, document: threat-model}
  - {id: findings, kind: produce, role: researcher, document: findings, depends_on: [threat_model]}
  - {id: review, kind: panel, role: reviewer, document: review, members: 2, depends_on: [findings]}
";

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

    let mut workflows = Map::new();
    for (id, yaml) in WORKFLOWS {
        let v: Value = serde_yaml_ng::from_str(yaml).unwrap_or_else(|_| json!({"id": id}));
        workflows.insert((*id).to_owned(), v);
    }

    let mut conventions = Map::new();
    conventions.insert(
        "tamma-core".into(),
        prompt("Prefer small, reviewed, test-backed changes. Never commit secrets.\n".into()),
    );

    json!({
        "agents": {"messaging":{"enabled":true,"cross_project":false}},
        "project": {"test_command": [], "lint_command": [], "build_command": []},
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
            "min_autonomy": 70,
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
        "workflows": Value::Object(workflows),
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
        "workflows" => format!("builtin:workflows/{key}.yaml"),
        "conventions" => format!("builtin:conventions/{key}.md"),
        other => format!("builtin:{other}.toml"),
    }
}
