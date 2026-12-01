use std::collections::BTreeSet;
use std::io::Read;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{json, Value};

use crate::documents::DocumentTypeKey;
use crate::documents::{ReferenceSets, ValidationReport, Violation};
use crate::engine::StageDef;
use crate::lifecycle::StageSpec;

pub(crate) const STAGE_ID: &str = "ux_design";
pub(crate) const ROLE: &str = "ux_designer";
pub(crate) const ACTION_KEY: &str = "agent-action:design-ux";

const PROMPT: &str = r#"Create a project-specific UI design brief before implementation. Read the project's existing design system in the working directory: design tokens, CSS variables, theme files, styles and reusable components. Reuse their actual names and values, and cite every source file used. Do not edit any project file; the brief is a run artifact.

Required checklist:
- designSystem: summarize the existing visual language and list sourceFiles, tokens (name and value), and reusable components. Never invent token names when project tokens exist.
- Every screen: concrete layout, components used, and user-facing copy. Specify empty, loading, error, longContent and rtl states. Use notApplicable with a reason for RTL only when the project does not support it.
- accessibility: contrast AA, focus order and keyboard behavior, plus screen-specific accessibility details.
- responsive: explicit breakpoints, ranges and layout changes.
- avoid: name generic AI patterns to avoid, including purple gradients by default, emoji icons and centred hero cliches, unless the project already uses them.
- checkableItems: observable checks for later visual UI testing. Cover the design system, every screen state, copy, accessibility and responsive behavior. Each item needs a stable id, section and expected result; add screenId when relevant.

Derive every choice from the issue, plan and project evidence rather than a generic style. Return only the JSON document body."#;

pub(crate) fn stage() -> StageDef {
    StageDef::Lifecycle {
        spec: Box::new(StageSpec {
            stage_id: STAGE_ID.into(),
            document_type: DocumentTypeKey::UxSpec,
            role: ROLE.into(),
            action: "design-ux".into(),
            brief: PROMPT.into(),
            input_stages: vec!["plan".into()],
            reviewers: 0,
            subject: None,
            refs: ReferenceSets::default(),
        }),
        review_of: None,
    }
}

fn request_mentions_ui(request: &str) -> bool {
    static UI: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(screens?|design|ui|ux|interfaces?|front[- ]?end)\b")
            .expect("UI request regex compiles")
    });
    static PAGE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\bpages?\b").expect("page request regex compiles"));
    static PAGE_COUNT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)page\s*count|pagecount|pagination|paginate|partial pages|\b(?:\d+|one|two|three|four|five|six|seven|eight|nine|ten)\s+pages?\b",
        )
        .expect("page count regex compiles")
    });
    UI.is_match(request) || (PAGE.is_match(request) && !PAGE_COUNT.is_match(request))
}

fn frontend_path(path: &str) -> bool {
    let path = path.replace('\\', "/").to_ascii_lowercase();
    let path = format!("/{}", path.trim_start_matches('/'));
    let ext = Path::new(&path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    if matches!(
        ext,
        "css"
            | "scss"
            | "sass"
            | "less"
            | "html"
            | "htm"
            | "svelte"
            | "vue"
            | "jsx"
            | "tsx"
            | "astro"
    ) {
        return true;
    }
    let frontend_dir = [
        "/components/",
        "/pages/",
        "/routes/",
        "/styles/",
        "/frontend/",
        "/apps/desktop/src/",
        "/apps/ios/",
        "/apps/android/",
    ]
    .iter()
    .any(|part| path.contains(part));
    if frontend_dir && matches!(ext, "js" | "ts" | "json" | "swift" | "kt" | "java" | "rs") {
        return true;
    }
    let name = Path::new(&path)
        .file_stem()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    matches!(ext, "swift" | "kt" | "java")
        && ["screen", "view", "activity", "fragment", "composable"]
            .iter()
            .any(|part| name.contains(part))
}

fn collect_planned_files(value: &Value, files: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                if key == "files" {
                    if let Some(items) = value.as_array() {
                        files.extend(items.iter().filter_map(Value::as_str).map(str::to_owned));
                    }
                } else {
                    collect_planned_files(value, files);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_planned_files(item, files);
            }
        }
        _ => {}
    }
}

fn plan_touches_frontend(plan: &Value) -> bool {
    let mut files = Vec::new();
    collect_planned_files(plan, &mut files);
    files.iter().any(|path| frontend_path(path))
}

fn ui_only_project(root: &Path) -> bool {
    if !root.is_dir()
        || [
            "crates",
            "src-tauri",
            "server",
            "backend",
            "apps/desktop/src-tauri",
        ]
        .iter()
        .any(|path| root.join(path).exists())
    {
        return false;
    }
    let manifest = std::fs::read_to_string(root.join("package.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
    let mut ui = root.join("index.html").is_file();
    let mut backend = false;
    if let Some(manifest) = manifest {
        for section in ["dependencies", "devDependencies"] {
            let Some(deps) = manifest[section].as_object() else {
                continue;
            };
            for name in deps.keys() {
                ui |= matches!(
                    name.as_str(),
                    "react"
                        | "react-dom"
                        | "svelte"
                        | "vue"
                        | "next"
                        | "nuxt"
                        | "astro"
                        | "expo"
                        | "@tauri-apps/api"
                ) || name.starts_with("@angular/");
                backend |= matches!(
                    name.as_str(),
                    "express" | "fastify" | "koa" | "@nestjs/core" | "django" | "flask"
                );
            }
        }
    }
    ui && !backend
}

pub(crate) fn ensure_stage(
    graph: &mut Vec<StageDef>,
    plan: Option<&Value>,
    request: &str,
    repo_path: Option<&Path>,
) -> bool {
    if graph.iter().any(|stage| stage.id() == STAGE_ID) {
        return false;
    }
    let needed = request_mentions_ui(request)
        || plan.is_some_and(plan_touches_frontend)
        || repo_path.is_some_and(ui_only_project);
    if !needed {
        return false;
    }
    let Some(index) = graph
        .iter()
        .position(|stage| matches!(stage, StageDef::Implement { .. }) || stage.id() == "test_spec")
    else {
        return false;
    };
    graph.insert(index, stage());
    for next in graph.iter_mut().skip(index + 1) {
        if let StageDef::Lifecycle { spec, .. } = next {
            if spec.stage_id == "test_spec" && !spec.input_stages.iter().any(|id| id == STAGE_ID) {
                spec.input_stages.push(STAGE_ID.into());
            }
        }
    }
    true
}

fn missing(out: &mut Vec<Violation>, pointer: String, section: &str) {
    out.push(Violation::new(
        "UX_DESIGN.SECTION_MISSING",
        pointer,
        format!("required design brief section: {section}"),
        true,
    ));
}

fn validate_grounding(body: &Value, root: &Path, out: &mut Vec<Violation>) {
    let files = body["designSystem"]["sourceFiles"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if files.is_empty() {
        missing(
            out,
            "/designSystem/sourceFiles".into(),
            "project source files used as design evidence",
        );
        return;
    }
    let mut evidence = String::new();
    for (index, file) in files.iter().enumerate() {
        let Some(relative) = file.as_str() else {
            continue;
        };
        let path = crate::ports::contained(root, relative).filter(|path| path.is_file());
        let Some(path) = path else {
            out.push(Violation::new(
                "UX_DESIGN.SOURCE_NOT_FOUND",
                format!("/designSystem/sourceFiles/{index}"),
                "design evidence must name an existing project file",
                true,
            ));
            continue;
        };
        if let Ok(file) = std::fs::File::open(path) {
            let mut chunk = String::new();
            if file.take(1024 * 1024).read_to_string(&mut chunk).is_ok() {
                evidence.push_str(&chunk);
                evidence.push('\n');
            }
        }
    }
    static CSS_TOKEN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"--[A-Za-z0-9_-]+").expect("CSS token regex compiles"));
    let css_tokens: BTreeSet<&str> = CSS_TOKEN.find_iter(&evidence).map(|m| m.as_str()).collect();
    let tokens = body["designSystem"]["tokens"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let names: BTreeSet<&str> = tokens.iter().filter_map(|t| t["name"].as_str()).collect();
    if !css_tokens.is_empty() && !names.iter().any(|name| css_tokens.contains(name)) {
        out.push(Violation::new(
            "UX_DESIGN.TOKENS_NOT_REUSED",
            "/designSystem/tokens".into(),
            "reuse at least one CSS variable from the cited project sources",
            true,
        ));
    }
    for (index, name) in tokens.iter().filter_map(|t| t["name"].as_str()).enumerate() {
        if !evidence.contains(name) {
            out.push(Violation::new(
                "UX_DESIGN.TOKEN_NOT_GROUNDED",
                format!("/designSystem/tokens/{index}/name"),
                "token name must appear in the cited project sources",
                true,
            ));
        }
    }
}

pub(crate) fn validate_brief(body: &Value, cwd: Option<&Path>) -> ValidationReport {
    let mut out = Vec::new();
    for (field, label) in [
        ("designSystem", "project design system"),
        (
            "accessibility",
            "contrast, focus order and keyboard accessibility",
        ),
        ("responsive", "responsive breakpoints"),
        ("avoid", "generic design patterns to avoid"),
        ("checkableItems", "structured visual checks"),
    ] {
        if body.get(field).is_none() {
            missing(&mut out, format!("/{field}"), label);
        }
    }
    for (index, screen) in body["screens"].as_array().into_iter().flatten().enumerate() {
        for (field, label) in [
            ("layout", "screen layout"),
            ("components", "components used"),
            ("copy", "screen copy"),
        ] {
            if screen.get(field).is_none() {
                missing(&mut out, format!("/screens/{index}/{field}"), label);
            }
        }
        for (field, label) in [
            ("longContent", "long content state"),
            ("rtl", "RTL state or an explicit unsupported reason"),
        ] {
            if screen["states"].get(field).is_none() {
                missing(&mut out, format!("/screens/{index}/states/{field}"), label);
            }
        }
    }
    if let Some(root) = cwd.filter(|_| body.get("designSystem").is_some()) {
        validate_grounding(body, root, &mut out);
    }
    ValidationReport::from_violations(out)
}

pub(crate) fn artifact(document_id: &str, brief: &Value) -> Value {
    json!({
        "artifact_id": document_id,
        "brief": brief,
        "checkable_items": brief["checkableItems"],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_ui_requests_and_frontend_plan_files() {
        for request in [
            "Redesign this screen",
            "Add a settings page",
            "Improve the design",
            "Update the front-end",
        ] {
            assert!(request_mentions_ui(request), "{request}");
        }
        assert!(!request_mentions_ui("Fix database pagination"));
        assert!(!request_mentions_ui(
            "Fix pageCount(25,10) to return three pages."
        ));
        for path in [
            "src/App.svelte",
            "src/lib/Button.tsx",
            "apps/desktop/src/lib/stores/run.ts",
            "Sources/SettingsScreen.swift",
            "app/src/main/SettingsActivity.kt",
        ] {
            assert!(frontend_path(path), "{path}");
        }
        assert!(!frontend_path("crates/core/src/service.rs"));
        assert!(!frontend_path("src/lib/utils.ts"));
    }

    #[test]
    fn required_sections_have_stable_validation_codes() {
        let report = validate_brief(&json!({"screens": [], "flows": []}), None);
        assert!(!report.ok);
        assert!(report
            .violations
            .iter()
            .all(|v| v.code == "UX_DESIGN.SECTION_MISSING"));
        assert!(report
            .violations
            .iter()
            .any(|v| v.pointer == "/designSystem"));
        assert!(report
            .violations
            .iter()
            .any(|v| v.pointer == "/checkableItems"));
    }
}
