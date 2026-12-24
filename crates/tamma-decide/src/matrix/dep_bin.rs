//! A program of the project's dependencies run by its path (`node_modules/.bin/vitest run`,
//! `.venv/bin/pytest -q`): read as the program it is named for, as `npx --no vitest run` reads
//! it, only when the project declares it (the command map's `dependency_bins`). Owner's rule
//! (#1117): running and testing apps never asks at the default dial, in a project whose
//! dependencies were installed before Tamma saw it too. An npm program counts when the
//! project's `package.json` and a lockfile both name its package and the installed package
//! lists the program; a Python program when `pyproject.toml` or a `requirements*.txt` names the
//! package it is named for (and its lockfile, when it has one, holds it), or it is the
//! environment's own interpreter. Anything else there is a program file the rules cannot read.

use std::path::{Component, Path, PathBuf};

use super::command_map::{CommandMap, DeclaredBy};
use super::host_disk;

/// The program `program`, a path the command runs from `cwd` inside the run folder
/// `run_root`, is read as: its name, when it is a declared program of one of the map's
/// dependency folders at a project's top.
pub(crate) fn declared_program(program: &str, cwd: &Path, run_root: &Path) -> Option<String> {
    let spelled = program.replace('\\', "/");
    let rel = spelled.strip_prefix("./").unwrap_or(&spelled);
    let segs: Vec<&str> = rel.split('/').collect();
    // Only a path from the command's folder down: no root, drive, `.` or `..`.
    let down = |s: &&str| {
        let mut parts = Path::new(s).components();
        matches!((parts.next(), parts.next()), (Some(Component::Normal(_)), None))
            && !s.contains(':')
    };
    if rel.is_empty() || !segs.iter().all(down) {
        return None;
    }
    let map = CommandMap::builtin_ref();
    let (file, dirs) = segs.split_last()?;
    let name = map.without_launcher_suffix(file);
    if name.is_empty() {
        return None;
    }
    map.dependency_bins().iter().find_map(|spec| {
        let folder: Vec<&str> = spec.folder.split('/').filter(|s| !s.is_empty()).collect();
        let at = dirs.len().checked_sub(folder.len())?;
        let same = dirs[at..]
            .iter()
            .zip(&folder)
            .all(|(a, b)| a.eq_ignore_ascii_case(b));
        if !same {
            return None;
        }
        let project: PathBuf = cwd.join(dirs[..at].iter().collect::<PathBuf>());
        // The project's own top, inside the run folder: not a dependency's own dependencies.
        if !project.starts_with(run_root) || map.in_dependency_folder(Path::new(&dirs[..at].join("/")))
        {
            return None;
        }
        let path = cwd.join(rel);
        host_disk::symlink_metadata(&path).ok()?;
        let declared = match spec.declared_by {
            DeclaredBy::Npm => npm_declares(&project, name, &path),
            DeclaredBy::Python => python_declares(&project, name),
        };
        declared.then(|| name.to_owned())
    })
}

fn read_json(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_str(&host_disk::read_to_string(path).ok()?).ok()
}

/// Whether the project at `project` declares the npm package that installed `name` at `bin`.
fn npm_declares(project: &Path, name: &str, bin: &Path) -> bool {
    let Some(manifest) = read_json(&project.join("package.json")) else {
        return false;
    };
    let declared = ["dependencies", "devDependencies", "optionalDependencies"]
        .iter()
        .filter_map(|k| manifest.get(k).and_then(|v| v.as_object()))
        .flat_map(|deps| deps.keys().cloned());
    let modules = project.join("node_modules");
    declared.into_iter().any(|package| {
        let dir = modules.join(&package);
        installed_bins(&dir, &package).iter().any(|b| b == name)
            && locked_npm(project, &package)
            && links_into(bin, &dir)
    })
}

/// The programs the package installed in `dir` names in its `package.json` `bin`.
fn installed_bins(dir: &Path, package: &str) -> Vec<String> {
    match read_json(&dir.join("package.json")).and_then(|m| m.get("bin").cloned()) {
        Some(serde_json::Value::String(_)) => {
            vec![package.rsplit('/').next().unwrap_or(package).to_owned()]
        }
        Some(serde_json::Value::Object(bins)) => bins.keys().cloned().collect(),
        _ => Vec::new(),
    }
}

/// A link in the programs folder points into the package's own folder (npm and Yarn link,
/// pnpm writes a small script, Windows gets `.cmd` and `.ps1` files).
fn links_into(bin: &Path, dir: &Path) -> bool {
    let is_link = host_disk::symlink_metadata(bin).is_ok_and(|m| m.file_type().is_symlink());
    if !is_link {
        return true;
    }
    match (host_disk::canonicalize(bin), host_disk::canonicalize(dir)) {
        (Ok(target), Ok(dir)) => target.starts_with(dir),
        _ => false,
    }
}

/// Whether one of the project's npm lockfiles holds `package`.
fn locked_npm(project: &Path, package: &str) -> bool {
    let npm_lock = |file: &str| {
        read_json(&project.join(file)).is_some_and(|lock| {
            lock.get("packages")
                .and_then(|p| p.get(format!("node_modules/{package}")))
                .is_some()
                || lock.get("dependencies").and_then(|d| d.get(package)).is_some()
        })
    };
    let text = |file: &str| host_disk::read_to_string(project.join(file)).ok();
    let pnpm = || {
        text("pnpm-lock.yaml").is_some_and(|t| {
            t.lines().any(|l| {
                let key = l.trim_start().trim_end_matches(':');
                l.trim_end().ends_with(':') && key.trim_matches(['\'', '"']) == package
            })
        })
    };
    let yarn = || {
        text("yarn.lock").is_some_and(|t| {
            t.lines().any(|l| {
                let l = l.trim_start_matches('"');
                l.strip_prefix(package).is_some_and(|rest| rest.starts_with('@'))
            })
        })
    };
    let bun = || text("bun.lock").is_some_and(|t| t.contains(&format!("\"{package}\": [")));
    npm_lock("package-lock.json") || npm_lock("npm-shrinkwrap.json") || pnpm() || yarn() || bun()
}

/// A Python package name in its normal form (PEP 503): lower case, runs of `-`, `_`, `.` as `-`.
fn normal_name(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if matches!(c, '-' | '_' | '.') {
            if !out.ends_with('-') {
                out.push('-');
            }
        } else {
            out.push(c.to_ascii_lowercase());
        }
    }
    out
}

/// The package a requirement (`pytest>=8`, `ruff[extra]; python_version>'3'`) names.
fn requirement_name(req: &str) -> String {
    let name: String = req
        .trim()
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect();
    normal_name(&name)
}

/// The packages `pyproject.toml` names: its project's dependencies and extras, its dependency
/// groups, and uv's, Poetry's and PDM's development dependencies.
fn pyproject_names(doc: &toml::Value) -> Vec<String> {
    let at = |path: &[&str]| path.iter().try_fold(doc, |v, k| v.get(k));
    let strings = |v: Option<&toml::Value>| -> Vec<String> {
        v.and_then(toml::Value::as_array)
            .map(|a| a.iter().filter_map(|r| r.as_str().map(requirement_name)).collect())
            .unwrap_or_default()
    };
    let lists_in = |v: Option<&toml::Value>| -> Vec<String> {
        v.and_then(toml::Value::as_table)
            .map(|t| t.values().flat_map(|l| strings(Some(l))).collect())
            .unwrap_or_default()
    };
    let keys = |v: Option<&toml::Value>| -> Vec<String> {
        v.and_then(toml::Value::as_table)
            .map(|t| t.keys().map(|k| normal_name(k)).collect())
            .unwrap_or_default()
    };
    let mut names = strings(at(&["project", "dependencies"]));
    names.extend(lists_in(at(&["project", "optional-dependencies"])));
    names.extend(lists_in(at(&["dependency-groups"])));
    names.extend(strings(at(&["tool", "uv", "dev-dependencies"])));
    names.extend(lists_in(at(&["tool", "pdm", "dev-dependencies"])));
    names.extend(keys(at(&["tool", "poetry", "dependencies"])));
    names.extend(keys(at(&["tool", "poetry", "dev-dependencies"])));
    if let Some(groups) = at(&["tool", "poetry", "group"]).and_then(toml::Value::as_table) {
        names.extend(groups.values().flat_map(|g| keys(g.get("dependencies"))));
    }
    names
}

/// The packages the project's `requirements*.txt` files name.
fn requirements_names(project: &Path) -> Vec<String> {
    let Ok(entries) = host_disk::read_dir(project) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_ascii_lowercase();
            n.starts_with("requirements") && n.ends_with(".txt")
        })
        .filter_map(|e| host_disk::read_to_string(e.path()).ok())
        .flat_map(|t| {
            t.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with(['#', '-']))
                .map(requirement_name)
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Whether the project at `project` declares the Python program `name` of its `.venv`.
fn python_declares(project: &Path, name: &str) -> bool {
    let wanted = normal_name(name);
    // The environment's own interpreter: what `python` is once it is active.
    let interpreter = ["python", "python3"].contains(&wanted.as_str())
        || wanted
            .strip_prefix("python3-")
            .is_some_and(|minor| !minor.is_empty() && minor.chars().all(|c| c.is_ascii_digit()));
    if interpreter {
        return host_disk::is_file(project.join(".venv").join("pyvenv.cfg"));
    }
    let mut names = requirements_names(project);
    if let Some(doc) = host_disk::read_to_string(project.join("pyproject.toml"))
        .ok()
        .and_then(|t| toml::from_str::<toml::Table>(&t).ok())
    {
        names.extend(pyproject_names(&toml::Value::Table(doc)));
    }
    if !names.contains(&wanted) {
        return false;
    }
    let locks: Vec<String> = ["uv.lock", "poetry.lock", "pdm.lock"]
        .iter()
        .filter_map(|f| host_disk::read_to_string(project.join(f)).ok())
        .collect();
    locks.is_empty()
        || locks.iter().any(|t| {
            t.lines().any(|l| {
                l.trim()
                    .strip_prefix("name = \"")
                    .and_then(|r| r.strip_suffix('"'))
                    .is_some_and(|n| normal_name(n) == wanted)
            })
        })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    /// A project whose dependencies were installed before Tamma saw it: `vitest` declared in
    /// `package.json` and the lockfile, `leftpad` installed and locked but not declared;
    /// `pytest` declared in a dependency group, `blackhat` in the environment only.
    fn project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "package.json", r#"{"devDependencies":{"vitest":"^2"}}"#);
        write(
            root,
            "package-lock.json",
            r#"{"lockfileVersion":3,"packages":{"":{"devDependencies":{"vitest":"^2"}},
               "node_modules/vitest":{"version":"2.0.0","bin":{"vitest":"vitest.mjs"}},
               "node_modules/leftpad":{"version":"1.0.0","bin":{"leftpad":"cli.js"}}}}"#,
        );
        for (pkg, bin) in [("vitest", "vitest.mjs"), ("leftpad", "cli.js")] {
            write(
                root,
                &format!("node_modules/{pkg}/package.json"),
                &format!(r#"{{"name":"{pkg}","bin":{{"{pkg}":"{bin}"}}}}"#),
            );
            write(root, &format!("node_modules/{pkg}/{bin}"), "#!/usr/bin/env node\n");
            write(root, &format!("node_modules/.bin/{pkg}"), "#!/bin/sh\n");
        }
        write(root, "pyproject.toml", "[project]\nname = \"p\"\n[dependency-groups]\ndev = [\"pytest>=8\"]\n");
        write(root, ".venv/pyvenv.cfg", "home = /usr/bin\n");
        for bin in ["python", "pytest", "blackhat"] {
            write(root, &format!(".venv/bin/{bin}"), "#!/bin/sh\n");
        }
        dir
    }

    #[test]
    fn a_declared_program_is_read_by_its_name_and_any_other_is_not() {
        let dir = project();
        let root = tamma_core::paths::canonicalize(dir.path()).unwrap();
        let read = |p: &str| declared_program(p, &root, &root);
        assert_eq!(read("node_modules/.bin/vitest").as_deref(), Some("vitest"));
        assert_eq!(read("./node_modules/.bin/vitest").as_deref(), Some("vitest"));
        assert_eq!(read(".venv/bin/pytest").as_deref(), Some("pytest"));
        assert_eq!(read(".venv/bin/python").as_deref(), Some("python"));
        // Installed and locked, but not declared by the project.
        assert_eq!(read("node_modules/.bin/leftpad"), None);
        assert_eq!(read(".venv/bin/blackhat"), None);
        // Not there, or not in a programs folder at the project's top.
        assert_eq!(read("node_modules/.bin/vite"), None);
        assert_eq!(read("node_modules/vitest/vitest.mjs"), None);
        assert_eq!(read("../x/node_modules/.bin/vitest"), None);
        assert_eq!(read("node_modules/x/node_modules/.bin/vitest"), None);
        // A Windows program file of the same program, in any case.
        write(&root, "node_modules/.bin/vitest.CMD", "@node ..\\vitest\\vitest.mjs %*\r\n");
        assert_eq!(read("node_modules\\.bin\\vitest.CMD").as_deref(), Some("vitest"));
    }

    /// The package must be in a lockfile: npm's, pnpm's, Yarn's or Bun's. Python's lockfile,
    /// when the project has one, must hold the tool too.
    #[test]
    fn a_declared_package_counts_only_when_a_lockfile_holds_it() {
        let dir = project();
        let root = tamma_core::paths::canonicalize(dir.path()).unwrap();
        let read = |p: &str| declared_program(p, &root, &root);
        std::fs::remove_file(root.join("package-lock.json")).unwrap();
        assert_eq!(read("node_modules/.bin/vitest"), None, "no lockfile");
        for (file, body) in [
            ("pnpm-lock.yaml", "importers:\n  .:\n    devDependencies:\n      vitest:\n        specifier: ^2\n"),
            ("yarn.lock", "\"vitest@^2\":\n  version \"2.0.0\"\n"),
            ("bun.lock", "{\n  \"packages\": {\n    \"vitest\": [\"vitest@2.0.0\"]\n  }\n}\n"),
        ] {
            write(&root, file, body);
            assert_eq!(read("node_modules/.bin/vitest").as_deref(), Some("vitest"), "{file}");
            std::fs::remove_file(root.join(file)).unwrap();
        }
        write(&root, "yarn.lock", "\"vitest-extra@^2\":\n  version \"2.0.0\"\n");
        assert_eq!(read("node_modules/.bin/vitest"), None, "another package's entry");

        write(&root, "uv.lock", "[[package]]\nname = \"requests\"\n");
        assert_eq!(read(".venv/bin/pytest"), None, "a lockfile without it");
        write(&root, "uv.lock", "[[package]]\nname = \"pytest\"\nversion = \"8.0\"\n");
        assert_eq!(read(".venv/bin/pytest").as_deref(), Some("pytest"));
    }

    /// Other places a Python project declares its tools: Poetry's groups, uv's development
    /// dependencies, a requirements file. The interpreter counts only in a real environment.
    #[test]
    fn a_python_tool_is_declared_wherever_a_project_lists_it() {
        let dir = project();
        let root = tamma_core::paths::canonicalize(dir.path()).unwrap();
        let read = |p: &str| declared_program(p, &root, &root);
        for (file, body) in [
            ("pyproject.toml", "[tool.poetry.group.dev.dependencies]\nBlackHat = \"^1\"\n"),
            ("pyproject.toml", "[tool.uv]\ndev-dependencies = [\"blackhat==1\"]\n"),
            ("requirements-dev.txt", "# tools\n-r requirements.txt\nblackhat>=1 ; python_version > '3'\n"),
        ] {
            write(&root, "pyproject.toml", "[project]\nname = \"p\"\n");
            write(&root, file, body);
            assert_eq!(read(".venv/bin/blackhat").as_deref(), Some("blackhat"), "{body}");
            let _ = std::fs::remove_file(root.join("requirements-dev.txt"));
        }
        std::fs::remove_file(root.join(".venv/pyvenv.cfg")).unwrap();
        assert_eq!(read(".venv/bin/python"), None);
    }

    /// A program link that leaves its package's folder is not the package's program.
    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_package_is_not_its_program() {
        let dir = project();
        let root = tamma_core::paths::canonicalize(dir.path()).unwrap();
        let bin = root.join("node_modules/.bin/vitest");
        std::fs::remove_file(&bin).unwrap();
        std::os::unix::fs::symlink("../vitest/vitest.mjs", &bin).unwrap();
        assert_eq!(declared_program("node_modules/.bin/vitest", &root, &root).as_deref(), Some("vitest"));
        std::fs::remove_file(&bin).unwrap();
        std::os::unix::fs::symlink("../leftpad/cli.js", &bin).unwrap();
        assert_eq!(declared_program("node_modules/.bin/vitest", &root, &root), None);
    }
}
