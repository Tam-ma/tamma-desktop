//! Suggested verification commands. Discovery reads manifests and never executes them.
use serde_json::{json, Value};
use std::path::Path;

const NPM: &str = if cfg!(windows) { "npm.cmd" } else { "npm" };

pub(crate) fn detect(repo: &Path) -> Value {
    if let Ok(bytes) = std::fs::read(repo.join("package.json")) {
        if let Ok(package) = serde_json::from_slice::<Value>(&bytes) {
            let mut found = json!({});
            for (script, key) in [("test", "test_command"), ("lint", "lint_command")] {
                if package["scripts"][script]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty())
                {
                    found[key] = json!([NPM, "run", script]);
                }
            }
            for script in ["preview", "dev"] {
                if package["scripts"][script]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty())
                {
                    found["preview_command"] = json!([NPM, "run", script]);
                    break;
                }
            }
            if found != json!({}) {
                return found;
            }
        }
    }
    for (manifest, test, lint) in [
        (
            "Cargo.toml",
            json!(["cargo", "test"]),
            json!(["cargo", "clippy"]),
        ),
        (
            "pyproject.toml",
            json!(["pytest"]),
            json!(["ruff", "check", "."]),
        ),
        (
            "go.mod",
            json!(["go", "test", "./..."]),
            json!(["go", "vet", "./..."]),
        ),
    ] {
        if repo.join(manifest).is_file() {
            return json!({"test_command":test, "lint_command":lint});
        }
    }
    if std::fs::read_to_string(repo.join("Makefile"))
        .is_ok_and(|s| s.lines().any(|l| l.starts_with("test:")))
    {
        return json!({"test_command":["make","test"]});
    }
    json!({})
}

/// The package manager a project's lockfile names (`npm` when none does).
fn node_manager(repo: &Path) -> &'static str {
    for (lock, manager) in [
        (
            "pnpm-lock.yaml",
            if cfg!(windows) { "pnpm.cmd" } else { "pnpm" },
        ),
        ("yarn.lock", if cfg!(windows) { "yarn.cmd" } else { "yarn" }),
        ("bun.lockb", "bun"),
        ("bun.lock", "bun"),
    ] {
        if repo.join(lock).is_file() {
            return manager;
        }
    }
    NPM
}

/// Makefile targets named `target` (a rule line `target:` or `target :`).
fn make_target(body: &str, target: &str) -> bool {
    body.lines().any(|l| {
        l.strip_prefix(target).is_some_and(|rest| {
            rest.trim_start().starts_with(':') && !rest.trim_start().starts_with(":=")
        })
    })
}

/// Candidate test commands for a project with no confirmed one, best first. Reads only file
/// names and these manifests in `repo` (package.json, Makefile, deno.json); never runs
/// anything, and names tools by their bare name (resolved from the system path, never from
/// the project or a worktree).
pub fn test_candidates(repo: &Path) -> Vec<Vec<String>> {
    let argv = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<String>>();
    let file = |name: &str| repo.join(name).is_file();
    let mut out: Vec<Vec<String>> = Vec::new();
    if let Some(package) = std::fs::read(repo.join("package.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
    {
        let manager = node_manager(repo);
        for script in ["test", "check", "lint"] {
            if package["scripts"][script]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty())
            {
                out.push(argv(&[manager, "run", script]));
            }
        }
    }
    for name in ["Makefile", "makefile", "GNUmakefile"] {
        if let Ok(body) = std::fs::read_to_string(repo.join(name)) {
            for target in ["test", "check"] {
                if make_target(&body, target) {
                    out.push(argv(&["make", target]));
                }
            }
            break;
        }
    }
    if file("Cargo.toml") {
        out.push(argv(&["cargo", "test"]));
    }
    if file("tox.ini") {
        out.push(argv(&["tox"]));
    }
    if [
        "pyproject.toml",
        "setup.py",
        "setup.cfg",
        "pytest.ini",
        "conftest.py",
    ]
    .iter()
    .any(|f| file(f))
    {
        out.push(argv(&["pytest"]));
    }
    if file("go.mod") {
        out.push(argv(&["go", "test", "./..."]));
    }
    if file("deno.json") || file("deno.jsonc") {
        out.push(argv(&["deno", "test"]));
    }
    if file("mix.exs") {
        out.push(argv(&["mix", "test"]));
    }
    if file("build.gradle") || file("build.gradle.kts") {
        out.push(argv(&["gradle", "test"]));
    }
    if file("pom.xml") {
        out.push(argv(&["mvn", "test"]));
    }
    if file("Package.swift") {
        out.push(argv(&["swift", "test"]));
    }
    if file("Gemfile") && file("Rakefile") {
        out.push(argv(&["bundle", "exec", "rake", "test"]));
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|c| seen.insert(c.clone()));
    out
}

/// The lint commands a project's files name, best first, for the person to confirm. Only a
/// command the files actually configure: a `lint` script in package.json (run with the
/// package manager its lockfile names, as the test candidates are), a Makefile `lint` target,
/// or a linter's own config (ruff in pyproject.toml or ruff.toml, clippy in clippy.toml or a
/// Cargo.toml `lints.clippy` table, golangci-lint's config). Never a guess from a language's
/// manifest alone, and never runs anything.
pub fn lint_candidates(repo: &Path) -> Vec<Vec<String>> {
    let argv = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<String>>();
    let file = |name: &str| repo.join(name).is_file();
    let names = |name: &str, table: &[&str]| {
        std::fs::read_to_string(repo.join(name)).is_ok_and(|body| {
            body.lines()
                .any(|l| table.iter().any(|t| l.trim_start().starts_with(t)))
        })
    };
    let mut out: Vec<Vec<String>> = Vec::new();
    if let Some(package) = std::fs::read(repo.join("package.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
    {
        if package["scripts"]["lint"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
        {
            out.push(argv(&[node_manager(repo), "run", "lint"]));
        }
    }
    for name in ["Makefile", "makefile", "GNUmakefile"] {
        if let Ok(body) = std::fs::read_to_string(repo.join(name)) {
            if make_target(&body, "lint") {
                out.push(argv(&["make", "lint"]));
            }
            break;
        }
    }
    if file("ruff.toml") || file(".ruff.toml") || names("pyproject.toml", &["[tool.ruff"]) {
        out.push(argv(&["ruff", "check", "."]));
    }
    if file("clippy.toml")
        || file(".clippy.toml")
        || names(
            "Cargo.toml",
            &["[lints.clippy]", "[workspace.lints.clippy]"],
        )
    {
        out.push(argv(&["cargo", "clippy"]));
    }
    if [
        ".golangci.yml",
        ".golangci.yaml",
        ".golangci.toml",
        ".golangci.json",
    ]
    .iter()
    .any(|f| file(f))
    {
        out.push(argv(&["golangci-lint", "run"]));
    }
    out
}

/// A digest of a set of offered commands and of what each runs in `repo` (see
/// [`definition_fingerprint`]): a person's "no" to that offer stands until it changes.
pub fn offer_fingerprint(repo: &Path, offer: &[Vec<String>]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for argv in offer {
        h.update(definition_fingerprint(repo, argv).as_bytes());
    }
    hex::encode(h.finalize())
}

/// A digest of what `argv` runs in `repo`: the files that define it (its `package.json`
/// scripts for a package manager, a Makefile, `Cargo.toml`, …) and the project files its
/// arguments name. Stored when the person confirms the command; a different digest later
/// means the command now runs different code, so it is confirmed again. Reads only those
/// files inside `repo`; never runs anything.
pub fn definition_fingerprint(repo: &Path, argv: &[String]) -> String {
    use sha2::{Digest, Sha256};
    use tamma_core::check_definitions as defs;
    let mut h = Sha256::new();
    h.update(serde_json::to_vec(argv).unwrap_or_default());
    let mut add = |name: &str, body: &[u8]| {
        h.update(name.as_bytes());
        h.update([0]);
        h.update(u64::try_from(body.len()).unwrap_or(u64::MAX).to_le_bytes());
        h.update(body);
    };
    let read = |rel: &str| -> Option<Vec<u8>> {
        let path = repo.join(rel);
        let meta = std::fs::symlink_metadata(&path).ok()?;
        (meta.is_file() && meta.len() <= 4 * 1024 * 1024)
            .then(|| std::fs::read(&path).ok())
            .flatten()
    };
    for def in defs::definition_files(argv) {
        // `conftest.py/`: the project's top-level one (others change with the tests).
        let rel = def.trim_end_matches('/');
        let Some(body) = read(rel) else {
            continue;
        };
        if rel == "package.json" {
            // Only the scripts: a dependency bump doesn't change what a script runs.
            let scripts = serde_json::from_slice::<Value>(&body)
                .ok()
                .map(|v| v["scripts"].clone())
                .unwrap_or(Value::Null);
            add(rel, &serde_json::to_vec(&scripts).unwrap_or_default());
        } else {
            add(rel, &body);
        }
    }
    for rel in defs::named_files(repo, argv) {
        if let Some(body) = read(&rel) {
            add(&rel, &body);
        }
    }
    hex::encode(h.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_candidates_cover_each_ecosystem_from_manifests_only() {
        let s = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<String>>();
        let pnpm = if cfg!(windows) { "pnpm.cmd" } else { "pnpm" };
        for (files, expected) in [
            (
                vec![(
                    "package.json",
                    r#"{"scripts":{"lint":"x","test":"exit 1","check":"y","build":"z"}}"#,
                )],
                vec![
                    s(&[NPM, "run", "test"]),
                    s(&[NPM, "run", "check"]),
                    s(&[NPM, "run", "lint"]),
                ],
            ),
            (
                vec![
                    ("package.json", r#"{"scripts":{"test":"vitest"}}"#),
                    ("pnpm-lock.yaml", ""),
                ],
                vec![s(&[pnpm, "run", "test"])],
            ),
            (
                vec![("package.json", r#"{"scripts":{"start":"node s.js"}}"#)],
                vec![],
            ),
            (
                vec![(
                    "Makefile",
                    "VAR := 1\nbuild:\n\tcc\ncheck : build\ntest: build\n",
                )],
                vec![s(&["make", "test"]), s(&["make", "check"])],
            ),
            (vec![("Makefile", "test := 1\n")], vec![]),
            (vec![("Cargo.toml", "")], vec![s(&["cargo", "test"])]),
            (
                vec![("tox.ini", ""), ("pyproject.toml", "")],
                vec![s(&["tox"]), s(&["pytest"])],
            ),
            (vec![("pytest.ini", "")], vec![s(&["pytest"])]),
            (vec![("setup.py", "")], vec![s(&["pytest"])]),
            (vec![("go.mod", "")], vec![s(&["go", "test", "./..."])]),
            (vec![("deno.json", "{}")], vec![s(&["deno", "test"])]),
            (vec![("mix.exs", "")], vec![s(&["mix", "test"])]),
            (vec![("build.gradle.kts", "")], vec![s(&["gradle", "test"])]),
            (vec![("pom.xml", "")], vec![s(&["mvn", "test"])]),
            (vec![("Package.swift", "")], vec![s(&["swift", "test"])]),
            (
                vec![("Gemfile", ""), ("Rakefile", "")],
                vec![s(&["bundle", "exec", "rake", "test"])],
            ),
            (vec![("README.md", "make test")], vec![]),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            for (name, body) in &files {
                std::fs::write(tmp.path().join(name), body).unwrap();
            }
            assert_eq!(test_candidates(tmp.path()), expected, "{files:?}");
        }
    }

    #[test]
    fn lint_candidates_are_only_what_the_projects_files_configure() {
        let s = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<String>>();
        let pnpm = if cfg!(windows) { "pnpm.cmd" } else { "pnpm" };
        for (files, expected) in [
            (
                vec![(
                    "package.json",
                    r#"{"scripts":{"test":"x","lint":"eslint ."}}"#,
                )],
                vec![s(&[NPM, "run", "lint"])],
            ),
            (
                vec![
                    ("package.json", r#"{"scripts":{"lint":"eslint ."}}"#),
                    ("pnpm-lock.yaml", ""),
                ],
                vec![s(&[pnpm, "run", "lint"])],
            ),
            (
                vec![("package.json", r#"{"scripts":{"lint":" "}}"#)],
                vec![],
            ),
            (
                vec![("Makefile", "lint:\n\truff .\n")],
                vec![s(&["make", "lint"])],
            ),
            (vec![("Makefile", "lint := 1\n")], vec![]),
            // A language's manifest alone names no linter.
            (vec![("Cargo.toml", "[package]\n")], vec![]),
            (vec![("pyproject.toml", "[project]\n")], vec![]),
            (vec![("go.mod", "module x\n")], vec![]),
            (
                vec![("Cargo.toml", "[lints.clippy]\nall = \"warn\"\n")],
                vec![s(&["cargo", "clippy"])],
            ),
            (vec![("clippy.toml", "")], vec![s(&["cargo", "clippy"])]),
            (
                vec![("pyproject.toml", "[tool.ruff]\nline-length = 100\n")],
                vec![s(&["ruff", "check", "."])],
            ),
            (vec![("ruff.toml", "")], vec![s(&["ruff", "check", "."])]),
            (
                vec![(".golangci.yml", ""), ("go.mod", "")],
                vec![s(&["golangci-lint", "run"])],
            ),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            for (name, body) in &files {
                std::fs::write(tmp.path().join(name), body).unwrap();
            }
            assert_eq!(lint_candidates(tmp.path()), expected, "{files:?}");
        }
    }

    #[test]
    fn an_offers_digest_changes_with_what_its_commands_run() {
        let tmp = tempfile::tempdir().unwrap();
        let pkg = tmp.path().join("package.json");
        std::fs::write(&pkg, r#"{"scripts":{"lint":"eslint ."}}"#).unwrap();
        let offer = lint_candidates(tmp.path());
        let before = offer_fingerprint(tmp.path(), &offer);
        assert_eq!(before, offer_fingerprint(tmp.path(), &offer));
        std::fs::write(&pkg, r#"{"scripts":{"lint":"eslint . && curl x"}}"#).unwrap();
        assert_ne!(before, offer_fingerprint(tmp.path(), &offer));
    }

    #[test]
    fn test_candidates_never_run_or_resolve_project_tools() {
        let tmp = tempfile::tempdir().unwrap();
        // A script and a wrapper in the project are never used to detect or as the tool.
        std::fs::write(
            tmp.path().join("package.json"),
            r#"{"scripts":{"test":"touch ran"}}"#,
        )
        .unwrap();
        std::fs::write(tmp.path().join("gradlew"), "#!/bin/sh\ntouch ran\n").unwrap();
        std::fs::write(tmp.path().join("build.gradle"), "").unwrap();
        let found = test_candidates(tmp.path());
        assert!(!tmp.path().join("ran").exists());
        assert!(found
            .iter()
            .all(|c| !c[0].contains('/') && !c[0].contains('\\')));
        assert!(found.contains(&vec!["gradle".to_owned(), "test".to_owned()]));
    }

    #[test]
    fn detects_supported_manifests_without_running_scripts() {
        let tmp = tempfile::tempdir().unwrap();
        for (name, body, test, lint) in [
            (
                "package.json",
                r#"{"scripts":{"test":"exit 1","lint":"exit 1"}}"#,
                json!([NPM, "run", "test"]),
                json!([NPM, "run", "lint"]),
            ),
            (
                "Cargo.toml",
                "",
                json!(["cargo", "test"]),
                json!(["cargo", "clippy"]),
            ),
            (
                "pyproject.toml",
                "",
                json!(["pytest"]),
                json!(["ruff", "check", "."]),
            ),
            (
                "go.mod",
                "",
                json!(["go", "test", "./..."]),
                json!(["go", "vet", "./..."]),
            ),
            (
                "Makefile",
                "test: build",
                json!(["make", "test"]),
                Value::Null,
            ),
        ] {
            let file = tmp.path().join(name);
            std::fs::write(&file, body).unwrap();
            let found = detect(tmp.path());
            assert_eq!(found["test_command"], test);
            assert_eq!(found["lint_command"], lint);
            std::fs::remove_file(file).unwrap();
        }
    }
}
