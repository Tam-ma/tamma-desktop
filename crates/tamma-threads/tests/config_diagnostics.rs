#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use serde_json::{json, Value};
use tamma_threads::config::{
    context_mounts, get_path, remove_path, resolve, set_path, validate, Inputs,
};

#[test]
fn invalid_field_values_identify_the_field_to_correct_in_the_studio() {
    let base = resolve(&Inputs::default()).value;
    for (path, invalid, valid) in [
        ("project.test_command", json!([""]), json!(["check"])),
        ("project.preview_command", json!(false), json!([])),
        ("project.build_command", json!([false]), json!(["build"])),
        (
            "project.lint_command",
            json!(vec!["a"; 65]),
            json!(vec!["a"; 64]),
        ),
        (
            "project.preview_url",
            json!("localhost"),
            json!("http://localhost"),
        ),
        ("project.setup", json!(false), json!("")),
        ("project.setup_env", json!([123]), json!(["BUILD_MODE"])),
        ("project.thread_mode", json!("other"), json!("local")),
        ("project.test_command_declined", json!(0), json!(false)),
        (
            "project.test_command_fingerprint",
            json!("abc"),
            json!("a".repeat(64)),
        ),
        (
            "project.lint_command_fingerprint",
            json!("abc"),
            json!("a".repeat(64)),
        ),
        (
            "project.lint_command_declined",
            json!([[]]),
            json!([["npm", "run", "lint"]]),
        ),
        ("project.jev_reasoning", json!("true"), json!(true)),
        ("project.visual_verify", json!(1), json!("auto")),
        ("agents.messaging.enabled", json!([]), json!(true)),
        ("agents.messaging.cross_project", json!({}), json!(false)),
        ("config.max_depth", json!(9), json!(8)),
        (
            "config.studio.switching.failoverAtPct",
            json!(49),
            json!(50),
        ),
        ("config.studio.review.minApprovals", json!(4), json!(3)),
        (
            "config.studio.tasks.review",
            json!([]),
            json!(["provider/model"]),
        ),
        (
            "config.studio.tasks.review",
            json!(["model"]),
            json!(["provider/model#account"]),
        ),
        (
            "config.studio.tasks.review",
            json!(["provider/model#!"]),
            json!(["provider/model#work"]),
        ),
    ] {
        let mut config = base.clone();
        for (value, should_fail) in [(invalid, true), (valid, false)] {
            set_path(&mut config, path, value).unwrap();
            let diagnostics = validate(&config);
            let errors: Vec<_> = diagnostics
                .iter()
                .filter(|d| d.is_error() && d.path == path)
                .collect();
            assert_eq!(
                errors.len(),
                usize::from(should_fail),
                "{path}: {diagnostics:?}"
            );
            if let Some(error) = errors.first() {
                assert_eq!(error.code, "CONFIG.INVALID_VALUE");
                assert!(!error.message.is_empty());
            }
        }
    }
}

#[test]
fn editing_nested_paths_preserves_siblings_and_prunes_empty_tables() {
    let mut doc = Value::Null;
    set_path(&mut doc, "tasks.build.enabled", json!(true)).unwrap();
    set_path(&mut doc, "tasks.review.enabled", json!(false)).unwrap();
    let saved = doc.clone();
    for path in ["", "tasks.build.enabled.extra"] {
        assert!(set_path(&mut doc, path, json!(0)).is_err());
        assert_eq!(doc, saved);
        assert!(!remove_path(&mut doc, path));
    }
    assert!(remove_path(&mut doc, "tasks.build.enabled"));
    assert_eq!(get_path(&doc, "tasks.build"), None);
    assert_eq!(get_path(&doc, "tasks.review.enabled"), Some(&json!(false)));
    assert!(remove_path(&mut doc, "tasks.review.enabled"));
    assert_eq!(doc, json!({}));
}

#[test]
fn discovery_view_reads_skill_metadata_with_and_without_front_matter() {
    let root = tempfile::tempdir().unwrap();
    for (name, body) in [
        ("named", "---\nname: Sample\ndescription: Notes\n---\nbody"),
        ("plain", "plain body"),
        ("unfinished", "---\nno end"),
        ("list", "---\n- one\n---\nbody"),
        ("invalid", "---\n: [\n---\nbody"),
    ] {
        let dir = root.path().join("skills").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), body).unwrap();
    }
    let result = resolve(&Inputs {
        global_dir: Some(root.path().into()),
        ..Default::default()
    });
    let view = context_mounts(&result, false, None);
    let skills = view["skills"].as_array().unwrap();
    for id in ["named", "plain", "unfinished", "list", "invalid"] {
        let skill = skills.iter().find(|v| v["id"] == id).unwrap();
        assert_eq!(skill["name"], if id == "named" { "Sample" } else { id });
        assert_eq!(
            skill["description"],
            if id == "named" { "Notes" } else { "" }
        );
        assert_eq!(skill["digest"].as_str().unwrap().len(), 64);
        assert!(skill.get("body").is_none());
    }
}

mod common;

fn validate_candidate(candidate: Value) -> Value {
    let fixture = common::Fx::new();
    common::ok(
        &fixture.threads(),
        "config.validate",
        json!({
            "repo_path":fixture.repo_str(),"format":"json","content":candidate.to_string()
        }),
    )
}

#[test]
fn fractional_studio_thresholds_are_reported_to_the_editor() {
    let response = validate_candidate(
        json!({"config":{"studio":{"switching":{"failoverAtPct":80.5},"review":{"minApprovals":1.5}}}}),
    );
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

#[test]
fn duplicate_models_are_reported_to_the_editor() {
    let response = validate_candidate(
        json!({"config":{"studio":{"tasks":{"review":["provider/model","provider/model"]}}}}),
    );
    assert!(response["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["path"] == "config.studio.tasks.review"));
    assert_eq!(response["valid"], false);
}

#[test]
fn unreadable_layer_entries_are_diagnosed_while_valid_siblings_still_resolve() {
    let root = tempfile::tempdir().unwrap();
    let base = root.path();
    std::fs::create_dir_all(base.join("agents")).unwrap();
    std::fs::create_dir_all(base.join("templates/documents")).unwrap();
    std::fs::create_dir_all(base.join("skills/bad")).unwrap();
    std::fs::write(base.join("skills/bad/SKILL.md"), [0xff]).unwrap();
    std::fs::write(base.join("agents/unreadable.toml"), [0xff]).unwrap();
    std::fs::write(base.join("agents/malformed.toml"), "id = [").unwrap();
    std::fs::write(base.join("agents/sample.toml"), "id = 'different'").unwrap();
    std::fs::write(
        base.join("templates/documents/oversize.md"),
        vec![b'z'; 256 * 1024 + 1],
    )
    .unwrap();
    std::fs::write(base.join("config.toml"), "max_depth = 6").unwrap();
    let r = resolve(&Inputs {
        global_dir: Some(base.to_owned()),
        ..Default::default()
    });
    assert_eq!(r.max_depth(), 6);
    assert_eq!(r.role("sample").unwrap()["id"], "sample");
    for (path, code) in [
        ("skills/bad/SKILL.md", "CONFIG.UNREADABLE"),
        ("agents/unreadable.toml", "CONFIG.UNREADABLE"),
        ("roles.sample", "CONFIG.ROLE_ID_MISMATCH"),
        ("templates/documents/oversize.md", "CONFIG.FILE_TOO_LARGE"),
    ] {
        assert!(
            r.errors().iter().any(|d| d.path == path && d.code == code),
            "{path}: {:?}",
            r.diagnostics
        );
    }
    assert!(r.role("malformed").is_none());
    assert_eq!(r.provenance_of("documents.oversize")["found"], false);
}

#[test]
fn role_diagnostics_name_the_fields_in_the_candidate_that_need_repair() {
    let mut value = resolve(&Inputs::default()).value;
    value["roles"]["sample"] = json!({
        "display_name": "", "description":"", "prompt_template":"unknown-template",
        "default_workspace_mode":"other","allowed_tools":["inspect"],"denied_tools":["inspect"],
        "produces_documents":["unknown-document"],"max_turns":0,"max_concurrent_instances":33
    });
    value["roles"]["unstructured"] = json!(false);
    value["config"]["aliases"]["missing"] = json!("absent");
    let diagnostics = validate(&value);
    for (path, code, severity) in [
        ("roles.sample.display_name", "CONFIG.INVALID_ROLE", "error"),
        ("roles.sample.description", "CONFIG.INVALID_ROLE", "error"),
        (
            "roles.sample.prompt_template",
            "CONFIG.UNRESOLVED_REFERENCE",
            "error",
        ),
        (
            "roles.sample.default_workspace_mode",
            "CONFIG.INVALID_ROLE",
            "error",
        ),
        (
            "roles.sample.allowed_tools",
            "CONFIG.TOOL_DENIED_OVERRIDES_ALLOW",
            "warning",
        ),
        (
            "roles.sample.produces_documents",
            "CONFIG.UNKNOWN_DOCUMENT_TYPE",
            "error",
        ),
        ("roles.sample.max_turns", "CONFIG.INVALID_ROLE", "error"),
        (
            "roles.sample.max_concurrent_instances",
            "CONFIG.INVALID_ROLE",
            "error",
        ),
        ("roles.unstructured", "CONFIG.INVALID_ROLE", "error"),
        (
            "config.aliases.missing",
            "CONFIG.UNRESOLVED_REFERENCE",
            "error",
        ),
    ] {
        assert!(
            diagnostics
                .iter()
                .any(|d| d.path == path && d.code == code && d.severity == severity),
            "{path}: {diagnostics:?}"
        );
    }
}

#[test]
fn template_validation_and_rendering_report_the_same_missing_inputs() {
    use tamma_threads::config::{placeholders, render};
    let template = "{{ title }}: {{count}}/{{count}} ({{details}})";
    let mut vars = serde_json::Map::new();
    assert_eq!(
        placeholders(template).unwrap(),
        ["title", "count", "details"]
    );
    vars.insert("title".into(), json!("review"));
    assert_eq!(
        render(template, &vars).unwrap_err(),
        "missing template variables: count, details"
    );
    vars.insert("count".into(), json!(3));
    vars.insert("details".into(), json!(["done"]));
    assert_eq!(
        render(template, &vars).unwrap(),
        r#"review: 3/3 (["done"])"#
    );
    for invalid in ["{{", "{{ }}", "{{ invalid name }}"] {
        assert_eq!(
            placeholders(invalid).unwrap_err(),
            render(invalid, &vars).unwrap_err()
        );
    }
}

#[test]
fn resolving_retired_decisions_removes_their_provenance_but_preserves_active_settings() {
    let result = resolve(&Inputs {
        runtime: vec![
            ("decisions.retired.example".into(), json!(true)),
            ("decisions.consent".into(), json!(true)),
        ],
        ..Default::default()
    });
    assert_eq!(result.value["decisions"]["consent"], true);
    assert!(result.value["decisions"].get("retired").is_none());
    let removed = result.provenance_of("decisions.retired");
    assert_eq!(removed["found"], false);
    assert_eq!(removed["leaves"], json!({}));
    let active = result.provenance_of("decisions.consent");
    assert_eq!(active["winning_layer"], "local");
    assert_eq!(active["value"], true);
    assert_eq!(
        active["chain"].as_array().unwrap().last().unwrap(),
        &json!({"layer":"local","value":true})
    );
}

#[test]
fn malformed_studio_settings_still_publish_the_default_form_with_effective_autonomy() {
    let defaults = resolve(&Inputs::default());
    let candidate = resolve(&Inputs {
        runtime: vec![("config.studio".into(), json!("incomplete"))],
        ..Default::default()
    });
    assert_eq!(candidate.studio(), defaults.studio());
    assert_eq!(candidate.studio()["autonomy"], candidate.autonomy());
}

#[test]
fn the_editor_names_missing_document_templates_and_each_section_with_invalid_placeholders() {
    let mut value = resolve(&Inputs::default()).value;
    let names: Vec<_> = value["documents"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    value["documents"] = json!({});
    for section in ["prompts", "documents", "forge"] {
        value[section]["draft"] = json!({"body":"{{ unclosed"});
    }
    let diagnostics = validate(&value);
    let missing: Vec<_> = diagnostics
        .iter()
        .filter(|d| d.code == "CONFIG.MISSING_TEMPLATE")
        .map(|d| d.path.as_str())
        .collect();
    assert!(!names.is_empty());
    for name in names {
        assert!(
            missing.contains(&format!("documents.{name}").as_str()),
            "{missing:?}"
        );
    }
    for section in ["prompts", "documents", "forge"] {
        assert!(diagnostics
            .iter()
            .any(|d| d.code == "CONFIG.TEMPLATE_SYNTAX" && d.path == format!("{section}.draft")));
    }
}

#[test]
fn local_parse_errors_name_the_source_line_and_keep_the_repository_convention_body_out_of_the_view()
{
    use tamma_threads::config::local_path;
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join(".tamma")).unwrap();
    std::fs::write(root.path().join("AGENTS.md"), "Team notes").unwrap();
    std::fs::write(local_path(root.path()), "[config]\nmax_depth = ?\n").unwrap();
    let r = resolve(&Inputs {
        repo_root: Some(root.path().to_owned()),
        ..Default::default()
    });
    let error = r
        .errors()
        .into_iter()
        .find(|d| d.code == "CONFIG.PARSE_ERROR")
        .unwrap();
    assert_eq!(error.layer, Some("local"));
    assert_eq!(error.file.as_deref(), Some(".tamma/local.toml"));
    assert_eq!(error.line, Some(2));
    let provenance = r.provenance_of("conventions.adapter/AGENTS");
    assert_eq!(provenance["winning_layer"], "repo");
    assert_eq!(provenance["value"]["bytes"], 10);
    assert!(!provenance.to_string().contains("Team notes"));
}

#[test]
fn role_discovery_reports_unconfigured_required_mounts_and_omits_servers_for_other_roles() {
    let r = resolve(&Inputs {
        runtime: vec![
            (
                "roles.planner.mcp_mounts".into(),
                json!(["missing", "notes"]),
            ),
            ("mcp.servers.notes.roles".into(), json!(["planner"])),
            ("mcp.servers.other.roles".into(), json!(["reviewer"])),
            ("mcp.servers.shared.roles".into(), json!(["*"])),
        ],
        ..Default::default()
    });
    let view = context_mounts(&r, true, Some("planner"));
    assert_eq!(view["role"], "planner");
    assert_eq!(view["runnable"], false);
    assert_eq!(view["blocked_required_mounts"], json!(["missing"]));
    let servers = view["mcp_servers"].as_array().unwrap();
    assert!(!servers.iter().any(|s| s["name"] == "other"));
    assert!(servers
        .iter()
        .any(|s| s["name"] == "notes" && s["required"] == true && s["status"] == "available"));
    assert!(servers
        .iter()
        .any(|s| s["name"] == "shared" && s["required"] == false));
}

#[test]
fn a_scalar_cannot_be_exported_as_a_toml_document() {
    let error = tamma_threads::config::to_toml(&json!(true)).unwrap_err();
    assert!(!error.trim().is_empty());
    let source = json!({"project":{"label":"Sample"}});
    let saved = tamma_threads::config::to_toml(&source).unwrap();
    assert_eq!(
        tamma_threads::config::parse_toml(&saved, "saved.toml").unwrap(),
        source
    );
}

#[test]
fn a_malformed_governance_table_names_the_layer_that_supplied_it() {
    for path in ["governance", "governance.panel"] {
        let r = resolve(&Inputs {
            runtime: vec![(path.into(), json!("draft"))],
            ..Default::default()
        });
        assert!(r.has_errors());
        let diagnostic = r
            .errors()
            .into_iter()
            .find(|d| d.path == "governance" && d.code == "CONFIG.GOVERNANCE_FLOOR")
            .unwrap();
        assert_eq!(diagnostic.layer, Some("local"));
        assert!(diagnostic.message.contains("must be tables"));
    }
}

#[test]
fn every_parsed_toml_value_converts_to_json() {
    let value = tamma_threads::config::parse_toml(
        "a = nan\nb = -inf\nc = 1979-05-27T07:32:00Z\nd = 07:32:00\n[t]\nx = [1, 2.5, \"s\", true]\n[[arr]]\ny = {}\n",
        "values.toml",
    )
    .unwrap();
    assert!(value["a"].is_null());
    assert!(value["b"].is_null());
    assert!(!value["c"].is_null());
    assert_eq!(value["t"]["x"][3], serde_json::json!(true));
    assert!(value["arr"][0]["y"].is_object());
}
