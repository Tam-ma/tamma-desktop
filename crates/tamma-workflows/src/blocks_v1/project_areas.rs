//! Project-areas list for `blocks.v1` steps that may read the project.
//!
//! Built strictly from `git` at the saved commit — never by an AI, never exposing individual file
//! names, always staying on this computer, and scrubbed for private values before any AI sees it.
//! Without git or a saved commit, returns `"The areas can't be listed"`.

use std::collections::BTreeMap;
use std::path::Path;

use super::safety;

/// Fallback text returned whenever git or a saved commit is unavailable.
pub const AREAS_UNAVAILABLE: &str = "The areas can't be listed";

/// One summarized project area (folder path and file count, never individual file names).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectArea {
    pub folder: String,
    pub file_count: usize,
    pub has_build_file: bool,
}

const BUILD_FILES: &[&str] = &[
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "go.mod",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "CMakeLists.txt",
    "Makefile",
];

/// Builds a scrubbed, bounded list of project areas (folder names + file counts, never file names)
/// from `git ls-tree -r --name-only <commit_sha>` at `repo_dir`.
pub fn build_project_areas_list(
    repo_dir: &Path,
    commit_sha: Option<&str>,
    max_areas: usize,
    private_values: &[String],
) -> String {
    let Some(sha) = commit_sha.map(str::trim).filter(|s| !s.is_empty()) else {
        return AREAS_UNAVAILABLE.to_owned();
    };
    if !repo_dir.exists() {
        return AREAS_UNAVAILABLE.to_owned();
    }

    let Ok(base_git) = tamma_git::Git::system() else {
        return AREAS_UNAVAILABLE.to_owned();
    };
    let Ok(guarded) = tamma_git::repo_guard::for_checks(&base_git, repo_dir, false) else {
        return AREAS_UNAVAILABLE.to_owned();
    };
    let Ok(out) = guarded
        .cmd(repo_dir)
        .env("GIT_NO_LAZY_FETCH", "1")
        .args(["ls-tree", "-r", "-z", "--name-only", sha])
        .run()
    else {
        return AREAS_UNAVAILABLE.to_owned();
    };
    let Ok(stdout) = String::from_utf8(out.stdout) else {
        return AREAS_UNAVAILABLE.to_owned();
    };

    let areas = summarize_paths(stdout.split('\0'));
    if areas.is_empty() {
        return AREAS_UNAVAILABLE.to_owned();
    }

    let cap = max_areas.max(1);
    let omitted = areas.len().saturating_sub(cap);
    let mut lines = Vec::with_capacity(areas.len().min(cap) + 2);
    lines.push("Project areas (folders and file counts):".to_owned());
    for area in areas.iter().take(cap) {
        let tag = if area.has_build_file { " [build]" } else { "" };
        lines.push(format!(
            "- {}: {} files{}",
            area.folder, area.file_count, tag
        ));
    }
    if omitted > 0 {
        lines.push(format!(
            "... and {omitted} more area(s) left out (showing top {cap} by file count)."
        ));
    }

    let joined = lines.join("\n");
    match safety::scan_and_clean(&joined, private_values) {
        Ok(cleaned) => cleaned.text,
        Err(_) => AREAS_UNAVAILABLE.to_owned(),
    }
}

/// Summarizes relative git paths into directory areas (folder names + file counts only).
pub fn summarize_paths<'a>(paths: impl IntoIterator<Item = &'a str>) -> Vec<ProjectArea> {
    let mut counts: BTreeMap<String, (usize, bool)> = BTreeMap::new();
    for raw in paths {
        let path = raw.trim();
        if path.is_empty() {
            continue;
        }
        let mut parts = path.split('/');
        let first = parts.next().unwrap_or_default();
        let second = parts.next();
        let file_name = path.rsplit('/').next().unwrap_or(path);
        let is_build = BUILD_FILES.contains(&file_name);

        // Group by top-level directory (or 2-level `crates/<name>`, `apps/<name>`, `packages/<name>`).
        let folder = match second {
            None => "(root)".to_owned(),
            Some(sub)
                if matches!(first, "crates" | "apps" | "packages" | "services" | "libs")
                    && path.matches('/').count() >= 2 =>
            {
                format!("{first}/{sub}")
            }
            Some(_) => first.to_owned(),
        };

        let entry = counts.entry(folder).or_insert((0, false));
        entry.0 += 1;
        entry.1 |= is_build;
    }

    let mut areas: Vec<ProjectArea> = counts
        .into_iter()
        .map(|(folder, (file_count, has_build_file))| ProjectArea {
            folder,
            file_count,
            has_build_file,
        })
        .collect();
    areas.sort_by(|a, b| {
        b.file_count
            .cmp(&a.file_count)
            .then_with(|| a.folder.cmp(&b.folder))
    });
    areas
}
