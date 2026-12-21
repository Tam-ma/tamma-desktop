//! Lockfile-pinned documentation resolution (`docs.fetch`).
//!
//! Resolves the exact pinned version of a package from `Cargo.lock`, `package-lock.json`,
//! `pnpm-lock.yaml`, or `go.sum` inside the caller's project root. Unpinned packages and any
//! path-traversal attempt outside the project root are refused with closed [`RefusalCode`]s.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{json, Value};
use tamma_core::ErrorCode;

use super::schema::{
    coded_error, enum_prop, object_schema, refused_response, resolve_safe_relative_path, str_prop,
    RefusalCode,
};
use crate::error::Result;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DocsFetchArgs {
    pub package: String,
    #[serde(default)]
    pub ecosystem: Option<String>,
    #[serde(default)]
    pub lockfile: Option<String>,
    #[serde(default)]
    pub topic: Option<String>,
}

pub fn docs_fetch_schema() -> Value {
    object_schema(
        &[
            ("package", str_prop("Exact package, crate, or Go module name to resolve from the project's lockfile.")),
            (
                "ecosystem",
                enum_prop(
                    &["cargo", "npm", "pnpm", "go"],
                    "Optional package ecosystem; auto-detected from project lockfiles when omitted.",
                ),
            ),
            (
                "lockfile",
                str_prop("Optional project-relative lockfile path (e.g. Cargo.lock, package-lock.json, pnpm-lock.yaml, go.sum)."),
            ),
            ("topic", str_prop("Optional documentation symbol, module, or section topic.")),
        ],
        &["package"],
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedDocResolution {
    pub package: String,
    pub version: String,
    pub ecosystem: String,
    pub lockfile: String,
    pub docs_url: String,
}

pub fn validate_docs_fetch(args: DocsFetchArgs) -> Result<DocsFetchArgs> {
    let pkg = args.package.trim();
    if pkg.is_empty() || pkg.len() > 256 || pkg.chars().any(char::is_control) {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            "`package` must be 1-256 printable characters",
        ));
    }
    if let Some(eco) = args.ecosystem.as_deref().map(str::trim) {
        if !matches!(eco, "" | "cargo" | "npm" | "pnpm" | "go") {
            return Err(coded_error(
                RefusalCode::InvalidArguments,
                ErrorCode::InvalidParams,
                "`ecosystem` must be cargo, npm, pnpm, or go",
            ));
        }
    }
    if let Some(topic) = args.topic.as_deref() {
        if topic.len() > 256 || topic.chars().any(char::is_control) {
            return Err(coded_error(
                RefusalCode::InvalidArguments,
                ErrorCode::InvalidParams,
                "`topic` must be at most 256 printable characters",
            ));
        }
    }
    Ok(args)
}

pub fn run_docs_fetch(
    project_root: Option<&Path>,
    tool: &str,
    action_id: &str,
    decision_id: &str,
    args: DocsFetchArgs,
) -> std::result::Result<Value, Value> {
    let Some(root) = project_root else {
        return Err(refused_response(
            tool,
            action_id,
            decision_id,
            RefusalCode::NotFound,
            "no project folder is registered for this project",
            None,
        ));
    };
    let package = args.package.trim();
    let topic = args
        .topic
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    // Reject path-traversal characters inside topic or package names.
    if package.contains("..") || topic.is_some_and(|t| t.contains("..")) {
        return Err(refused_response(
            tool,
            action_id,
            decision_id,
            RefusalCode::PathTraversal,
            "package or topic contains disallowed path-traversal sequence `..`",
            None,
        ));
    }

    let candidates: Vec<(String, PathBuf, &'static str)> = if let Some(rel) =
        args.lockfile.as_deref()
    {
        let resolved = resolve_safe_relative_path(root, rel).map_err(|(code, msg)| {
            refused_response(tool, action_id, decision_id, code, msg, None)
        })?;
        let eco = infer_ecosystem(args.ecosystem.as_deref(), &resolved).ok_or_else(|| {
            refused_response(
                tool,
                action_id,
                decision_id,
                RefusalCode::InvalidArguments,
                format!("unsupported lockfile `{rel}`; expected Cargo.lock, package-lock.json, pnpm-lock.yaml, or go.sum"),
                None,
            )
        })?;
        if !resolved.is_file() {
            return Err(refused_response(
                tool,
                action_id,
                decision_id,
                RefusalCode::NotFound,
                format!("lockfile `{rel}` does not exist in project root"),
                None,
            ));
        }
        vec![(rel.trim().to_owned(), resolved, eco)]
    } else {
        default_lockfiles(root, args.ecosystem.as_deref())
    };

    if candidates.is_empty() {
        return Err(refused_response(
            tool,
            action_id,
            decision_id,
            RefusalCode::UnpinnedDependency,
            "no supported lockfile (Cargo.lock, package-lock.json, pnpm-lock.yaml, go.sum) found in project root",
            Some(json!({"package": package})),
        ));
    }

    for (rel_label, path, eco) in &candidates {
        let content = match std::fs::read_to_string(path) {
            Ok(c) => c,
            Err(e) => {
                return Err(refused_response(
                    tool,
                    action_id,
                    decision_id,
                    RefusalCode::IoError,
                    format!("failed to read lockfile `{rel_label}`: {e}"),
                    None,
                ));
            }
        };
        let found = match *eco {
            "cargo" => parse_cargo_lock(&content, package),
            "npm" => parse_package_lock(&content, package),
            "pnpm" => parse_pnpm_lock(&content, package),
            "go" => parse_go_sum(&content, package),
            _ => None,
        };
        if let Some(version) = found {
            let docs_url = build_docs_url(eco, package, &version, topic);
            return Ok(json!({
                "package": package,
                "version": version,
                "ecosystem": eco,
                "lockfile": rel_label,
                "pinned": true,
                "docs_url": docs_url,
                "topic": topic,
            }));
        }
    }

    Err(refused_response(
        tool,
        action_id,
        decision_id,
        RefusalCode::UnpinnedDependency,
        format!("package `{package}` has no pinned version in project lockfiles; unpinned doc lookups are refused"),
        Some(json!({
            "package": package,
            "checked_lockfiles": candidates.iter().map(|(l, _, _)| l).collect::<Vec<_>>(),
        })),
    ))
}

fn infer_ecosystem(explicit: Option<&str>, path: &Path) -> Option<&'static str> {
    if let Some(e) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return match e {
            "cargo" => Some("cargo"),
            "npm" => Some("npm"),
            "pnpm" => Some("pnpm"),
            "go" => Some("go"),
            _ => None,
        };
    }
    match path.file_name().and_then(|n| n.to_str()) {
        Some("Cargo.lock") => Some("cargo"),
        Some("package-lock.json") => Some("npm"),
        Some("pnpm-lock.yaml") => Some("pnpm"),
        Some("go.sum") => Some("go"),
        _ => None,
    }
}

fn default_lockfiles(root: &Path, ecosystem: Option<&str>) -> Vec<(String, PathBuf, &'static str)> {
    const ALL: &[(&str, &str)] = &[
        ("Cargo.lock", "cargo"),
        ("package-lock.json", "npm"),
        ("pnpm-lock.yaml", "pnpm"),
        ("go.sum", "go"),
    ];
    let filter = ecosystem.map(str::trim).filter(|s| !s.is_empty());
    let mut out = Vec::new();
    for (file, eco) in ALL {
        if filter.is_some_and(|f| f != *eco) {
            continue;
        }
        let p = root.join(file);
        if p.is_file() {
            out.push(((*file).to_owned(), p, *eco));
        }
    }
    out
}

fn build_docs_url(ecosystem: &str, package: &str, version: &str, topic: Option<&str>) -> String {
    let base = match ecosystem {
        "cargo" => format!("https://docs.rs/{package}/{version}"),
        "npm" | "pnpm" => format!("https://www.npmjs.com/package/{package}/v/{version}"),
        "go" => format!("https://pkg.go.dev/{package}@{version}"),
        _ => format!("https://docs.rs/{package}/{version}"),
    };
    match topic {
        Some(t) => format!("{base}/{t}"),
        None => base,
    }
}

/// Parses `Cargo.lock` TOML and returns the pinned version for `package`.
pub fn parse_cargo_lock(content: &str, package: &str) -> Option<String> {
    let doc: toml::Value = toml::from_str(content).ok()?;
    let packages = doc.get("package")?.as_array()?;
    for entry in packages {
        if entry.get("name").and_then(toml::Value::as_str) == Some(package) {
            if let Some(v) = entry.get("version").and_then(toml::Value::as_str) {
                if !v.trim().is_empty() {
                    return Some(v.trim().to_owned());
                }
            }
        }
    }
    None
}

/// Parses npm `package-lock.json` (lockfileVersion 1, 2, or 3).
pub fn parse_package_lock(content: &str, package: &str) -> Option<String> {
    let doc: Value = serde_json::from_str(content).ok()?;
    if let Some(packages) = doc.get("packages").and_then(Value::as_object) {
        let direct_key = format!("node_modules/{package}");
        if let Some(v) = packages
            .get(&direct_key)
            .and_then(|p| p.get("version"))
            .and_then(Value::as_str)
        {
            if !v.trim().is_empty() {
                return Some(v.trim().to_owned());
            }
        }
        let suffix = format!("/node_modules/{package}");
        for (k, entry) in packages {
            if k.ends_with(&suffix) {
                if let Some(v) = entry.get("version").and_then(Value::as_str) {
                    if !v.trim().is_empty() {
                        return Some(v.trim().to_owned());
                    }
                }
            }
        }
    }
    if let Some(deps) = doc.get("dependencies").and_then(Value::as_object) {
        if let Some(v) = deps
            .get(package)
            .and_then(|p| p.get("version"))
            .and_then(Value::as_str)
        {
            if !v.trim().is_empty() {
                return Some(v.trim().to_owned());
            }
        }
    }
    None
}

/// Parses `pnpm-lock.yaml` (v6 and v9 formats: `packages:` / `snapshots:` keys).
pub fn parse_pnpm_lock(content: &str, package: &str) -> Option<String> {
    let doc: serde_yaml_ng::Value = serde_yaml_ng::from_str(content).ok()?;
    for section in ["packages", "snapshots"] {
        if let Some(map) = doc.get(section).and_then(serde_yaml_ng::Value::as_mapping) {
            for (k, _) in map {
                let Some(key_raw) = k.as_str() else { continue };
                let key = key_raw.trim_start_matches('/');
                // Strip peer-dep suffix like `(react@18.2.0)` or `_...`
                let core = key.split('(').next().unwrap_or(key);
                // Format A (pnpm v9): `pkg@1.2.3` or `@scope/pkg@1.2.3`
                if let Some(rest) = core.strip_prefix(&format!("{package}@")) {
                    let ver = rest.split('_').next().unwrap_or(rest).trim();
                    if !ver.is_empty() {
                        return Some(ver.to_owned());
                    }
                }
                // Format B (pnpm v6): `pkg/1.2.3` or `@scope/pkg/1.2.3`
                if let Some(rest) = core.strip_prefix(&format!("{package}/")) {
                    let ver = rest.split('_').next().unwrap_or(rest).trim();
                    if !ver.is_empty() {
                        return Some(ver.to_owned());
                    }
                }
            }
        }
    }
    None
}

/// Parses Go `go.sum` (`<module> <version>[/go.mod] <hash>`).
pub fn parse_go_sum(content: &str, module: &str) -> Option<String> {
    for line in content.lines() {
        let mut parts = line.split_whitespace();
        let Some(mod_path) = parts.next() else {
            continue;
        };
        let Some(ver_raw) = parts.next() else {
            continue;
        };
        if mod_path == module {
            let ver = ver_raw.strip_suffix("/go.mod").unwrap_or(ver_raw).trim();
            if !ver.is_empty() {
                return Some(ver.to_owned());
            }
        }
    }
    None
}
