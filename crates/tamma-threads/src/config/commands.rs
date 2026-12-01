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

#[cfg(test)]
mod tests {
    use super::*;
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
