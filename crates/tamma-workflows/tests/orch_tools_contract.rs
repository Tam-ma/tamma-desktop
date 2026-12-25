//! Story D15-7 contract tests — Core Orchestrator Tools Parity.
//!
//! Verifies:
//! 1. Unified schema-to-handler parity for every registered tool (closed schemas, uniform
//!    `cursor`/`limit`/`next_cursor` paging, strict `project_id` scoping, closed `RefusalCode`,
//!    and dead `mcp.invoke` removal).
//! 2. `docs.fetch` lockfile-pinned resolution (`Cargo.lock`, `package-lock.json`, `pnpm-lock.yaml`,
//!    `go.sum`) and rejection of unpinned deps and path-traversal attempts.
//! 3. `code.owners` real `CODEOWNERS` parsing & last-match-wins path matching.
//! 4. `log.append` / `log.search` per-project JSONL persistence, zero cross-project leakage, and
//!    `cursor`/`next_cursor` pagination.
//! 5. `diagram.render` syntax validation, shell-injection rejection, and real exit-code / missing
//!    binary handling.
//! 6. `escalation.raise` / `escalation.resolve` tracked IDs, project scoping, and non-auto-resume.
//! 7. Action Catalog gating on `cloud.restart`, `cloud.scale`, `secret.request`, `alert.ack`,
//!    plus real local `git.*`, `issue.search`/`find_duplicates`, and one-shot text tools.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use common::Harness;
use serde_json::{json, Map, Value};
use tamma_workflows::governance::shipped_catalog;
use tamma_workflows::issues::{Issue, RecordingIssues, Tracker};
use tamma_workflows::orch_tools::{
    orch_tool, validate_orch_tool_args, RefusalCode, ALL_REFUSAL_CODES, ORCH_TOOLS,
};
use tamma_workflows::tools::ToolCaller;
use tamma_workflows::Workflows;

fn tamma(project: &str) -> ToolCaller {
    ToolCaller::Tamma {
        project_id: project.into(),
        orc_id: "orc-d15-7".into(),
    }
}

fn person(project: &str, confirmed: bool) -> ToolCaller {
    ToolCaller::Person {
        project_id: project.into(),
        principal: "local-uid:501".into(),
        confirmed,
    }
}

fn set_dial(wf: &Workflows, dial: u8) {
    wf.governance_dial_set(json!({"value": dial}), "local:test")
        .unwrap();
}

fn open_with_state_root(h: &Harness) -> (Workflows, PathBuf) {
    (h.open(), h.base.join("state"))
}

fn assert_closed_refusal_code(val: &Value) -> RefusalCode {
    let raw = val["code"]
        .as_str()
        .unwrap_or_else(|| panic!("missing closed refusal `code` in {val}"));
    RefusalCode::parse(raw)
        .unwrap_or_else(|| panic!("refusal code `{raw}` is not in closed RefusalCode enum"))
}

/// Builds a minimal valid argument object for any of the 35 `ORCH_TOOLS`.
fn minimal_valid_args(name: &str) -> Value {
    match name {
        "git.status" => json!({}),
        "git.diff" => json!({"limit": 10}),
        "git.log" => json!({"limit": 5}),
        "git.history" => json!({"query": "init", "limit": 5}),
        "git.stash" => json!({"action": "list"}),
        "worktree.list" => json!({"limit": 10}),
        "worktree.remove" => json!({"worktree_id": "wt-1"}),
        "checkpoint.restore" => json!({"checkpoint_id": "cp-1", "expected_generation": 1}),
        "stack.restack" => json!({"base_ref": "main", "branches": ["feat-a"], "dry_run": true}),
        "pr.read" => json!({"pr": "#42"}),
        "pr.label" => json!({"pr": "#42", "labels_add": ["bug"]}),
        "pr.comment" => json!({"pr": "#42", "body": "LGTM"}),
        "ci.status" => json!({"pr": "#42", "limit": 10}),
        "ci.logs" => json!({"run_id": "run-1", "limit": 10}),
        "ci.rerun" => json!({"run_id": "run-1"}),
        "issue.search" => json!({"query": "crash", "limit": 10}),
        "issue.find_duplicates" => json!({"title": "Crash on save", "limit": 10}),
        "code.owners" => json!({"paths": ["src/lib.rs"]}),
        "docs.fetch" => json!({"package": "serde"}),
        "diagram.render" => json!({"format": "mermaid", "source": "flowchart LR\n  A --> B"}),
        "alert.ack" => json!({"alert_id": "alert-1"}),
        "log.append" => json!({"message": "Checked latency spike"}),
        "log.search" => json!({"limit": 10}),
        "escalation.raise" => json!({"title": "DB pool saturated", "reason": "All conns busy"}),
        "escalation.resolve" => json!({"escalation_id": "esc-1", "resolution": "Scaled pool"}),
        "cloud.read" => json!({"environment": "staging", "service": "api", "kind": "status"}),
        "cloud.restart" => json!({"environment": "production", "service": "api", "reason": "OOM"}),
        "cloud.scale" => json!({
            "environment": "production",
            "service": "api",
            "replicas": 4,
            "reason": "Traffic surge"
        }),
        "secret.request" => json!({"secret_name": "STRIPE_KEY", "purpose": "Billing webhook"}),
        "cert.status" => json!({"host": "example.com"}),
        "dns.lookup" => json!({"host": "localhost", "record_type": "A"}),
        "summarize-thread" => json!({"messages": ["Deploy succeeded", "Latency normal"]}),
        "explain-technical" => json!({"subject": "DCB", "content": "Dynamic Consistency Boundary"}),
        "review-prose" => json!({"text": "The service restarts cleanly after failover."}),
        "record-decision" => json!({
            "title": "Use JSONL for logbook",
            "context": "Need atomic append-only per-project log",
            "decision": "Store entries in <state_root>/projects/<id>/logbook.jsonl"
        }),
        other => panic!("unmapped tool in contract test: {other}"),
    }
}

#[test]
fn schema_to_handler_parity_and_dead_mcp_invoke_removed() {
    let h = Harness::new();
    let (wf, _) = open_with_state_root(&h);
    let catalog = shipped_catalog();

    // 1. Dead `mcp.invoke` must be absent from advertised tools and listed as excluded.
    let listing = wf.orc_tools().unwrap();
    let tools = listing["tools"].as_array().unwrap();
    assert!(
        tools.iter().all(|t| t["name"] != "mcp.invoke"),
        "dead mcp.invoke must be removed from orc.tools"
    );
    assert!(
        listing["excluded"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e == "mcp.invoke"),
        "mcp.invoke must be explicitly excluded"
    );
    assert!(orch_tool("mcp.invoke").is_none());

    // 2. Every advertised tool in `orc.tools` has a closed JSON Schema with documented properties.
    let mut seen_names = BTreeSet::new();
    for entry in tools {
        let name = entry["name"].as_str().unwrap();
        assert!(seen_names.insert(name.to_owned()), "duplicate tool {name}");
        let schema = &entry["input_schema"];
        assert_eq!(schema["type"], "object", "{name} schema must be object");
        assert_eq!(
            schema["additionalProperties"], false,
            "{name} must declare additionalProperties: false"
        );
        let props = schema["properties"].as_object().unwrap();
        for (prop_name, prop_schema) in props {
            assert!(
                prop_schema["description"]
                    .as_str()
                    .is_some_and(|d| !d.trim().is_empty()),
                "{name}.{prop_name} missing description"
            );
        }
        for req in schema["required"].as_array().unwrap() {
            let key = req.as_str().unwrap();
            assert!(
                props.contains_key(key),
                "{name} required field `{key}` missing from properties"
            );
        }
    }

    // A person's chat reply is passed on with workflow.answer's `person_message_id`: the
    // closed schema names it.
    let answer = tools
        .iter()
        .find(|t| t["name"] == "workflow.answer")
        .expect("workflow.answer is advertised");
    assert!(
        answer["input_schema"]["properties"]["person_message_id"].is_object(),
        "workflow.answer must advertise person_message_id"
    );

    // 3. Every Story D15-7 tool in ORCH_TOOLS has exact handler-schema parity, catalogued v2
    //    action, uniform paging fields, no project_id arg, and closed refusal codes on bad input.
    assert_eq!(
        ORCH_TOOLS.len(),
        35,
        "expected all 35 FLOW-CATALOG §6 tools"
    );
    for spec in ORCH_TOOLS {
        assert!(
            seen_names.contains(spec.name),
            "{} missing from orc.tools",
            spec.name
        );
        let desc = catalog
            .get(spec.action_id)
            .unwrap_or_else(|| panic!("action_id {} not in v2 catalog", spec.action_id));
        assert_eq!(
            spec.read_only,
            desc.risk == "read-only",
            "{}: read_only mismatch with catalog risk {}",
            spec.name,
            desc.risk
        );

        let schema = (spec.schema)();
        let props = schema["properties"].as_object().unwrap();
        assert!(
            !props.contains_key("project_id") && !props.contains_key("projectId"),
            "{} must never accept project_id in args",
            spec.name
        );

        if spec.paginated {
            assert!(
                props.contains_key("cursor") && props.contains_key("limit"),
                "paginated tool {} must declare cursor and limit",
                spec.name
            );
        }

        // Valid minimal args must parse & validate cleanly.
        let valid = minimal_valid_args(spec.name);
        validate_orch_tool_args(spec.name, valid.clone())
            .unwrap_or_else(|e| panic!("{} rejected minimal valid args: {e}", spec.name));

        // Unknown fields (including injected `project_id`) must be rejected with INVALID_ARGUMENTS.
        for bad_key in ["unexpected_unknown_field", "project_id"] {
            let mut with_extra = valid.as_object().cloned().unwrap_or_else(Map::new);
            with_extra.insert(bad_key.into(), json!("injected"));
            let err = validate_orch_tool_args(spec.name, Value::Object(with_extra))
                .expect_err(&format!("{} must reject `{bad_key}`", spec.name));
            assert_eq!(
                err.stable_code(),
                Some(RefusalCode::InvalidArguments.as_str()),
                "{} wrong refusal code for `{bad_key}`",
                spec.name
            );
        }

        // Omitting each declared required field must fail with INVALID_ARGUMENTS.
        for req in schema["required"].as_array().unwrap() {
            let key = req.as_str().unwrap();
            let mut missing = valid.as_object().cloned().unwrap();
            missing.remove(key);
            let err = validate_orch_tool_args(spec.name, Value::Object(missing)).expect_err(
                &format!("{} must reject missing required `{key}`", spec.name),
            );
            assert_eq!(
                err.stable_code(),
                Some(RefusalCode::InvalidArguments.as_str()),
                "{} missing required `{key}` refusal code",
                spec.name
            );
        }

        // Invalid pagination cursor / limit must fail with INVALID_ARGUMENTS.
        if spec.paginated {
            let mut bad_cursor = valid.as_object().cloned().unwrap();
            bad_cursor.insert("cursor".into(), json!("not-a-valid-cursor"));
            let err = validate_orch_tool_args(spec.name, Value::Object(bad_cursor)).unwrap_err();
            assert_eq!(
                err.stable_code(),
                Some(RefusalCode::InvalidArguments.as_str())
            );
            let mut bad_limit = valid.as_object().cloned().unwrap();
            bad_limit.insert("limit".into(), json!(0));
            let err = validate_orch_tool_args(spec.name, Value::Object(bad_limit)).unwrap_err();
            assert_eq!(
                err.stable_code(),
                Some(RefusalCode::InvalidArguments.as_str())
            );
        }
    }

    // 4. Closed refusal code enum round-trips completely.
    for code in ALL_REFUSAL_CODES {
        assert_eq!(RefusalCode::parse(code.as_str()), Some(*code));
    }
    assert_eq!(RefusalCode::parse("NOT_A_REAL_CODE"), None);
}

#[test]
fn docs_fetch_resolves_pinned_lockfiles_and_rejects_unpinned_or_traversal() {
    let h = Harness::new();
    let (wf, _) = open_with_state_root(&h);
    set_dial(&wf, 100);

    let project_dir = h.base.join("proj-docs");
    std::fs::create_dir_all(&project_dir).unwrap();
    // Place an outside lockfile to prove traversal cannot read it.
    std::fs::write(
        h.base.join("Cargo.lock"),
        "version = 3\n[[package]]\nname = \"secret-outside\"\nversion = \"9.9.9\"\n",
    )
    .unwrap();

    // Populate all four supported lockfiles inside project_dir.
    std::fs::write(
        project_dir.join("Cargo.lock"),
        "version = 3\n\n[[package]]\nname = \"serde\"\nversion = \"1.0.217\"\n",
    )
    .unwrap();
    std::fs::write(
        project_dir.join("package-lock.json"),
        r#"{
            "name": "web",
            "lockfileVersion": 3,
            "packages": {
                "node_modules/react": { "version": "19.0.1" },
                "node_modules/@types/node": { "version": "22.10.2" }
            }
        }"#,
    )
    .unwrap();
    std::fs::write(
        project_dir.join("pnpm-lock.yaml"),
        "lockfileVersion: '9.0'\npackages:\n  zod@3.24.1:\n    resolution: {integrity: sha512-abc}\n",
    )
    .unwrap();
    std::fs::write(
        project_dir.join("go.sum"),
        "github.com/stretchr/testify v1.10.0 h1:abc=\ngithub.com/stretchr/testify v1.10.0/go.mod h1:def=\n",
    )
    .unwrap();

    let dir_clone = project_dir.clone();
    wf.set_project_folder(Arc::new(move |_| Ok(Some(dir_clone.clone()))));

    // Cargo.lock
    let out = wf
        .orch_tool_call(
            &tamma("proj-a"),
            "docs.fetch",
            json!({"package": "serde", "topic": "de"}),
        )
        .unwrap();
    assert_eq!(out["status"], "completed", "{out}");
    assert_eq!(out["result"]["version"], "1.0.217");
    assert_eq!(out["result"]["ecosystem"], "cargo");
    assert_eq!(out["result"]["pinned"], true);
    assert_eq!(
        out["result"]["docs_url"],
        "https://docs.rs/serde/1.0.217/de"
    );

    // package-lock.json
    let out = wf
        .orch_tool_call(&tamma("proj-a"), "docs.fetch", json!({"package": "react"}))
        .unwrap();
    assert_eq!(out["status"], "completed", "{out}");
    assert_eq!(out["result"]["version"], "19.0.1");
    assert_eq!(out["result"]["ecosystem"], "npm");

    // pnpm-lock.yaml
    let out = wf
        .orch_tool_call(
            &tamma("proj-a"),
            "docs.fetch",
            json!({"package": "zod", "ecosystem": "pnpm"}),
        )
        .unwrap();
    assert_eq!(out["status"], "completed", "{out}");
    assert_eq!(out["result"]["version"], "3.24.1");
    assert_eq!(out["result"]["ecosystem"], "pnpm");

    // go.sum
    let out = wf
        .orch_tool_call(
            &tamma("proj-a"),
            "docs.fetch",
            json!({"package": "github.com/stretchr/testify", "ecosystem": "go"}),
        )
        .unwrap();
    assert_eq!(out["status"], "completed", "{out}");
    assert_eq!(out["result"]["version"], "v1.10.0");
    assert_eq!(out["result"]["ecosystem"], "go");

    // Unpinned package is refused with UNPINNED_DEPENDENCY.
    let unpinned = wf
        .orch_tool_call(
            &tamma("proj-a"),
            "docs.fetch",
            json!({"package": "totally-unpinned-crate"}),
        )
        .unwrap();
    assert_eq!(unpinned["status"], "refused", "{unpinned}");
    assert_eq!(
        assert_closed_refusal_code(&unpinned),
        RefusalCode::UnpinnedDependency
    );

    // Path traversal via `../Cargo.lock` or absolute path is refused with PATH_TRAVERSAL.
    for bad_lock in ["../Cargo.lock", "/etc/passwd"] {
        let escaped = wf
            .orch_tool_call(
                &tamma("proj-a"),
                "docs.fetch",
                json!({"package": "secret-outside", "lockfile": bad_lock}),
            )
            .unwrap();
        assert_eq!(escaped["status"], "refused", "{escaped}");
        assert_eq!(
            assert_closed_refusal_code(&escaped),
            RefusalCode::PathTraversal
        );
    }
}

#[test]
fn code_owners_matches_real_codeowners_rules_and_rejects_traversal() {
    let h = Harness::new();
    let (wf, _) = open_with_state_root(&h);
    set_dial(&wf, 100);

    let project_dir = h.base.join("proj-owners");
    std::fs::create_dir_all(project_dir.join(".github")).unwrap();
    std::fs::write(
        project_dir.join(".github/CODEOWNERS"),
        r#"
# Global fallback
* @org/core-maintainers

# Rust files anywhere
*.rs @org/rust-team

# Specific crate overrides *.rs (last match wins)
/crates/tamma-workflows/ @org/workflows-owners @alice

# Docs directory anywhere
docs/ @org/tech-writers

# Root Cargo.toml only
/Cargo.toml @org/release-eng
"#,
    )
    .unwrap();

    let dir_clone = project_dir.clone();
    wf.set_project_folder(Arc::new(move |_| Ok(Some(dir_clone.clone()))));

    let out = wf
        .orch_tool_call(
            &tamma("proj-a"),
            "code.owners",
            json!({
                "paths": [
                    "README.md",
                    "crates/tamma-core/src/lib.rs",
                    "crates/tamma-workflows/src/orch_tools/mod.rs",
                    "docs/spec/FLOW-CATALOG.md",
                    "Cargo.toml",
                    "crates/tamma-core/Cargo.toml"
                ]
            }),
        )
        .unwrap();
    assert_eq!(out["status"], "completed", "{out}");
    assert_eq!(out["result"]["codeowners_file"], ".github/CODEOWNERS");
    let matches = out["result"]["matches"].as_array().unwrap();
    assert_eq!(matches[0]["owners"], json!(["@org/core-maintainers"]));
    assert_eq!(matches[1]["owners"], json!(["@org/rust-team"]));
    assert_eq!(
        matches[2]["owners"],
        json!(["@org/workflows-owners", "@alice"])
    );
    assert_eq!(matches[3]["owners"], json!(["@org/tech-writers"]));
    assert_eq!(matches[4]["owners"], json!(["@org/release-eng"]));
    assert_eq!(matches[5]["owners"], json!(["@org/core-maintainers"]));

    // Path traversal refused with PATH_TRAVERSAL.
    let bad = wf
        .orch_tool_call(
            &tamma("proj-a"),
            "code.owners",
            json!({"paths": ["../escape.rs"]}),
        )
        .unwrap();
    assert_eq!(bad["status"], "refused");
    assert_eq!(assert_closed_refusal_code(&bad), RefusalCode::PathTraversal);
}

#[test]
fn logbook_persists_per_project_with_zero_cross_project_leak_and_clean_paging() {
    let h = Harness::new();
    let (wf, state_root) = open_with_state_root(&h);
    set_dial(&wf, 100);

    // Append 5 entries to proj-alpha and 2 entries to proj-beta.
    for i in 1..=5 {
        let out = wf
            .orch_tool_call(
                &tamma("proj-alpha"),
                "log.append",
                json!({
                    "message": format!("Alpha event #{i}"),
                    "severity": if i == 5 { "critical" } else { "info" },
                    "tags": ["oncall", format!("seq-{i}")],
                    "source": "inc-42"
                }),
            )
            .unwrap();
        assert_eq!(out["status"], "completed", "{out}");
        assert_eq!(out["result"]["entry"]["project_id"], "proj-alpha");
    }
    for i in 1..=2 {
        let out = wf
            .orch_tool_call(
                &tamma("proj-beta"),
                "log.append",
                json!({"message": format!("Beta secret incident #{i}"), "severity": "warn"}),
            )
            .unwrap();
        assert_eq!(out["status"], "completed", "{out}");
    }

    // Verify real JSONL files live under `<state_root>/projects/<project_id>/logbook.jsonl`.
    assert!(state_root
        .join("projects/proj-alpha/logbook.jsonl")
        .is_file());
    assert!(state_root
        .join("projects/proj-beta/logbook.jsonl")
        .is_file());

    // Paginate proj-alpha with limit=2 and verify zero cross-project leakage and exact ordering.
    let mut collected = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let args = match &cursor {
            Some(c) => json!({"limit": 2, "cursor": c}),
            None => json!({"limit": 2}),
        };
        let page = wf
            .orch_tool_call(&tamma("proj-alpha"), "log.search", args)
            .unwrap();
        assert_eq!(page["status"], "completed", "{page}");
        pages += 1;
        for entry in page["result"]["entries"].as_array().unwrap() {
            assert_eq!(entry["project_id"], "proj-alpha");
            assert!(!entry["message"].as_str().unwrap().contains("Beta"));
            collected.push(entry["message"].as_str().unwrap().to_owned());
        }
        cursor = page["result"]["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(pages, 3, "5 entries at limit 2 = 3 pages");
    assert_eq!(
        collected,
        vec![
            "Alpha event #5",
            "Alpha event #4",
            "Alpha event #3",
            "Alpha event #2",
            "Alpha event #1",
        ]
    );

    // Filter by severity + query on proj-alpha.
    let crit = wf
        .orch_tool_call(
            &tamma("proj-alpha"),
            "log.search",
            json!({"severity": "critical", "tag": "oncall"}),
        )
        .unwrap();
    assert_eq!(crit["result"]["entries"].as_array().unwrap().len(), 1);
    assert_eq!(crit["result"]["entries"][0]["message"], "Alpha event #5");

    // Searching proj-beta for "Alpha" yields 0 entries.
    let beta = wf
        .orch_tool_call(&tamma("proj-beta"), "log.search", json!({"query": "Alpha"}))
        .unwrap();
    assert_eq!(beta["result"]["total"], 0);
}

#[test]
fn escalation_raise_and_resolve_tracks_ids_and_enforces_project_scope() {
    let h = Harness::new();
    let (wf, _) = open_with_state_root(&h);
    set_dial(&wf, 100);

    let raised = wf
        .orch_tool_call(
            &tamma("proj-a"),
            "escalation.raise",
            json!({
                "title": "Prod canary error rate 8%",
                "reason": "Exceeds 1% SLO burn threshold",
                "severity": "critical",
                "tier": 2,
                "source_run_id": "wf-canary-1"
            }),
        )
        .unwrap();
    assert_eq!(raised["status"], "completed", "{raised}");
    let esc_id = raised["result"]["escalation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(esc_id.starts_with("esc-"));
    assert_eq!(raised["result"]["status"], "open");
    assert_eq!(raised["result"]["tier"], 2);

    // Another project cannot resolve proj-a's escalation.
    let cross = wf
        .orch_tool_call(
            &tamma("proj-b"),
            "escalation.resolve",
            json!({"escalation_id": esc_id, "resolution": "trying cross-project"}),
        )
        .unwrap();
    assert_eq!(cross["status"], "refused", "{cross}");
    assert_eq!(assert_closed_refusal_code(&cross), RefusalCode::NotFound);

    // Owning project resolves cleanly with auto_resumed: false.
    let resolved = wf
        .orch_tool_call(
            &tamma("proj-a"),
            "escalation.resolve",
            json!({
                "escalation_id": esc_id,
                "resolution": "Rolled back canary revision",
                "outcome": "mitigated"
            }),
        )
        .unwrap();
    assert_eq!(resolved["status"], "completed", "{resolved}");
    assert_eq!(resolved["result"]["status"], "resolved");
    assert_eq!(resolved["result"]["outcome"], "mitigated");
    assert_eq!(resolved["result"]["auto_resumed"], false);

    // Resolving an already-resolved escalation returns CONFLICT.
    let dup = wf
        .orch_tool_call(
            &tamma("proj-a"),
            "escalation.resolve",
            json!({"escalation_id": esc_id, "resolution": "again"}),
        )
        .unwrap();
    assert_eq!(dup["status"], "refused", "{dup}");
    assert_eq!(assert_closed_refusal_code(&dup), RefusalCode::Conflict);

    // Canonical DCB events emitted.
    let types = h.event_types();
    assert!(types.iter().any(|t| t == "ESCALATION.OPENED"));
    assert!(types.iter().any(|t| t == "ESCALATION.RESOLVED"));
}

#[test]
fn gated_cloud_and_secret_tools_refuse_ungated_execution_with_closed_codes() {
    let h = Harness::new();
    let (wf, _) = open_with_state_root(&h);

    // Even at dial 100, production cloud.restart, production cloud.scale, and secret.request
    // are locked at level 101 (always human) and MUST refuse ungated execution.
    set_dial(&wf, 100);
    for (tool, args) in [
        (
            "cloud.restart",
            json!({"environment": "production", "service": "payments", "reason": "hung worker"}),
        ),
        (
            "cloud.scale",
            json!({"environment": "production", "service": "payments", "replicas": 8, "reason": "load"}),
        ),
        (
            "secret.request",
            json!({"secret_name": "PROD_DB_PASSWORD", "purpose": "migration"}),
        ),
    ] {
        let out = wf.orch_tool_call(&tamma("proj-a"), tool, args).unwrap();
        assert_eq!(out["status"], "needs_you", "{tool} at dial 100: {out}");
        assert_eq!(
            assert_closed_refusal_code(&out),
            RefusalCode::ApprovalRequired,
            "{tool}"
        );
    }

    // At dial 50, non-prod cloud.restart (80), non-prod cloud.scale (85), and alert.ack (60)
    // also require approval.
    set_dial(&wf, 50);
    for (tool, args) in [
        (
            "cloud.restart",
            json!({"environment": "staging", "service": "api", "reason": "deploy"}),
        ),
        (
            "cloud.scale",
            json!({"environment": "staging", "service": "api", "replicas": 3, "reason": "test"}),
        ),
        (
            "alert.ack",
            json!({"alert_id": "alert-99", "note": "looking"}),
        ),
    ] {
        let out = wf.orch_tool_call(&tamma("proj-a"), tool, args).unwrap();
        assert_eq!(out["status"], "needs_you", "{tool} at dial 50: {out}");
        assert_eq!(
            assert_closed_refusal_code(&out),
            RefusalCode::ApprovalRequired
        );
    }

    // Explicit human confirmation lets `secret.request` record a tracked ticket (without any
    // secret value) and `alert.ack` persist an acknowledgement.
    let sec = wf
        .orch_tool_call(
            &person("proj-a", true),
            "secret.request",
            json!({"secret_name": "PROD_DB_PASSWORD", "purpose": "migration"}),
        )
        .unwrap();
    assert_eq!(sec["status"], "completed", "{sec}");
    assert!(sec["result"]["request_id"]
        .as_str()
        .unwrap()
        .starts_with("sec-req-"));

    let ack = wf
        .orch_tool_call(
            &person("proj-a", true),
            "alert.ack",
            json!({"alert_id": "alert-99", "note": "investigating"}),
        )
        .unwrap();
    assert_eq!(ack["status"], "completed", "{ack}");
    assert_eq!(ack["result"]["alert_id"], "alert-99");
}

#[test]
fn diagram_render_validates_syntax_blocks_shell_injection_and_reports_typed_status() {
    let h = Harness::new();
    let (wf, _) = open_with_state_root(&h);
    set_dial(&wf, 100);

    // Invalid mermaid syntax -> INVALID_INPUT.
    let bad_mmd = wf
        .orch_tool_call(
            &tamma("proj-a"),
            "diagram.render",
            json!({"format": "mermaid", "source": "this is not valid mermaid"}),
        )
        .unwrap();
    assert_eq!(bad_mmd["status"], "refused");
    assert_eq!(
        assert_closed_refusal_code(&bad_mmd),
        RefusalCode::InvalidInput
    );

    // Unbalanced DOT -> INVALID_INPUT.
    let bad_dot = wf
        .orch_tool_call(
            &tamma("proj-a"),
            "diagram.render",
            json!({"format": "dot", "source": "digraph G { a -> b"}),
        )
        .unwrap();
    assert_eq!(bad_dot["status"], "refused");
    assert_eq!(
        assert_closed_refusal_code(&bad_dot),
        RefusalCode::InvalidInput
    );

    // Shell injection in renderer is rejected at argument validation.
    let err = wf
        .orch_tool_call(
            &tamma("proj-a"),
            "diagram.render",
            json!({
                "format": "mermaid",
                "source": "flowchart LR\n  A --> B",
                "renderer": "mmdc; rm -rf /"
            }),
        )
        .unwrap_err();
    assert_eq!(
        err.stable_code(),
        Some(RefusalCode::InvalidArguments.as_str())
    );

    // Valid DOT either renders cleanly (exit_code 0) or reports closed BINARY_MISSING.
    let valid_dot = wf
        .orch_tool_call(
            &tamma("proj-a"),
            "diagram.render",
            json!({"format": "dot", "source": "digraph G { a -> b; }"}),
        )
        .unwrap();
    match valid_dot["status"].as_str() {
        Some("completed") => assert_eq!(valid_dot["result"]["exit_code"], 0),
        Some("refused") => assert_eq!(
            assert_closed_refusal_code(&valid_dot),
            RefusalCode::BinaryMissing
        ),
        other => panic!("unexpected diagram.render status {other:?}: {valid_dot}"),
    }
}

#[test]
fn git_issue_search_and_one_shot_text_tools_work_end_to_end() {
    let h = Harness::new();
    let (wf, _) = open_with_state_root(&h);
    set_dial(&wf, 100);

    // Real temporary git repo for git.* tools.
    let repo = h.base.join("repo-git");
    std::fs::create_dir_all(&repo).unwrap();
    common::git(&repo, &["init", "-q", "-b", "main"]);
    common::git(&repo, &["config", "user.name", "Test User"]);
    common::git(&repo, &["config", "user.email", "test@example.com"]);
    std::fs::write(repo.join("a.txt"), "hello\n").unwrap();
    common::git(&repo, &["add", "a.txt"]);
    common::git(&repo, &["commit", "-q", "-m", "initial commit"]);
    std::fs::write(repo.join("b.txt"), "world\n").unwrap();
    common::git(&repo, &["add", "b.txt"]);
    common::git(&repo, &["commit", "-q", "-m", "add b file"]);

    let repo_clone = repo.clone();
    wf.set_project_folder(Arc::new(move |_| Ok(Some(repo_clone.clone()))));

    let st = wf
        .orch_tool_call(&tamma("proj-a"), "git.status", json!({}))
        .unwrap();
    assert_eq!(st["status"], "completed", "{st}");
    assert_eq!(st["result"]["branch"], "main");
    assert_eq!(st["result"]["clean"], true);

    let log_p1 = wf
        .orch_tool_call(&tamma("proj-a"), "git.log", json!({"limit": 1}))
        .unwrap();
    assert_eq!(log_p1["status"], "completed");
    assert_eq!(log_p1["result"]["commits"][0]["subject"], "add b file");
    let next = log_p1["result"]["next_cursor"].as_str().unwrap();
    let log_p2 = wf
        .orch_tool_call(
            &tamma("proj-a"),
            "git.log",
            json!({"limit": 1, "cursor": next}),
        )
        .unwrap();
    assert_eq!(log_p2["result"]["commits"][0]["subject"], "initial commit");

    let hist = wf
        .orch_tool_call(&tamma("proj-a"), "git.history", json!({"query": "initial"}))
        .unwrap();
    assert_eq!(hist["result"]["commits"].as_array().unwrap().len(), 1);

    let wt = wf
        .orch_tool_call(&tamma("proj-a"), "worktree.list", json!({}))
        .unwrap();
    assert_eq!(wt["status"], "completed");
    assert!(!wt["result"]["worktrees"].as_array().unwrap().is_empty());

    let restack = wf
        .orch_tool_call(
            &tamma("proj-a"),
            "stack.restack",
            json!({"base_ref": "main", "branches": ["feat-1", "feat-2"], "dry_run": true}),
        )
        .unwrap();
    assert_eq!(restack["status"], "completed");
    assert_eq!(restack["result"]["plan"].as_array().unwrap().len(), 2);

    // Issue search + duplicate finder.
    let issues = RecordingIssues::new();
    issues.add(Issue {
        tracker: Tracker::Github,
        reference: "acme/app#10".into(),
        title: "Crash when saving empty file in editor".into(),
        body: "Opening an empty file and pressing save crashes the desktop app.".into(),
        state: "open".into(),
        labels: vec!["bug".into(), "tamma:ready".into()],
        comments: vec![],
        linked_prs: vec![],
        url: "https://github.com/acme/app/issues/10".into(),
        updated_at: "2026-12-01T00:00:00Z".into(),
        parent: None,
        children: vec![],
        triaging: false,
        blocked: false,
        source_alert: None,
    });
    wf.set_issue_tracker(issues);

    let found = wf
        .orch_tool_call(
            &tamma("proj-a"),
            "issue.search",
            json!({"query": "empty file"}),
        )
        .unwrap();
    assert_eq!(found["status"], "completed");
    assert_eq!(found["result"]["total"], 1);

    let dupes = wf
        .orch_tool_call(
            &tamma("proj-a"),
            "issue.find_duplicates",
            json!({"title": "App crashes when saving an empty file"}),
        )
        .unwrap();
    assert_eq!(dupes["status"], "completed");
    assert_eq!(dupes["result"]["candidates"][0]["reference"], "acme/app#10");

    // One-shot text tools.
    let review = wf
        .orch_tool_call(
            &tamma("proj-a"),
            "review-prose",
            json!({"text": "This doc has the the repeated word and TODO marker."}),
        )
        .unwrap();
    assert_eq!(review["status"], "completed");
    let findings = review["result"]["findings"].as_array().unwrap();
    assert!(findings.iter().any(|f| f["kind"] == "duplicate_word"));
    assert!(findings
        .iter()
        .any(|f| f["kind"] == "unresolved_placeholder"));

    let dec = wf
        .orch_tool_call(
            &tamma("proj-a"),
            "record-decision",
            json!({
                "title": "Standardize closed refusal codes",
                "context": "Orchestrator tools returned untyped error strings",
                "decision": "Every refusal uses RefusalCode enum"
            }),
        )
        .unwrap();
    assert_eq!(dec["status"], "completed");
    assert!(dec["result"]["decision_id"]
        .as_str()
        .unwrap()
        .starts_with("dec-"));
}
