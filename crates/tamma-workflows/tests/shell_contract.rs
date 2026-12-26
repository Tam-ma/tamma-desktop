//! Desktop's shell checks some fields of a daemon op before tammad ever sees it. Those lists
//! live in the shell's own Cargo workspace, so they are read here from its source: each must
//! equal what tammad takes, and tammad's lists must equal what its waits really offer.
//! (v0.1.43: the shell still refused the `dismiss` route tammad had taken since #477.)
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use tamma_workflows::{devruns, requirements};

const SHELL_OPS: &str = include_str!("../../../apps/desktop/src-tauri/src/daemon_ops.rs");
/// The one place a `WaitChoice` is built as a struct literal: its constructor.
const WAIT_CHOICE_HOME: &str = "requirements/mod.rs";

/// Every `.rs` file under `src/`, as (path relative to `src/`, code before `#[cfg(test)]`).
fn daemon_sources() -> Vec<(String, String)> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    walk(&src, &mut files);
    files
        .into_iter()
        .map(|path| {
            let source = std::fs::read_to_string(&path).unwrap();
            let code = source.split("#[cfg(test)]").next().unwrap().to_owned();
            let rel = path.strip_prefix(&src).unwrap().to_string_lossy();
            (rel.replace('\\', "/"), code)
        })
        .collect()
}

/// The choices offered by the sources under `src/<dir>/`.
fn offered_in(dir: &str) -> BTreeSet<String> {
    daemon_sources()
        .iter()
        .filter(|(path, _)| path.starts_with(&format!("{dir}/")))
        .flat_map(|(_, code)| offered_choices(code))
        .collect()
}

/// The string literals of the shell's `const NAME: &[&str] = &[…];`.
fn shell_list(name: &str) -> BTreeSet<String> {
    let head = format!("const {name}: &[&str] = &[");
    let start = SHELL_OPS
        .find(&head)
        .unwrap_or_else(|| panic!("the shell has no list {name}"));
    let body = &SHELL_OPS[start + head.len()..];
    let body = &body[..body.find("];").unwrap()];
    body.split(',')
        .map(|item| item.trim().trim_matches('"').to_owned())
        .filter(|item| !item.is_empty())
        .collect()
}

fn set(values: &[&str]) -> BTreeSet<String> {
    values.iter().map(|v| (*v).to_owned()).collect()
}

/// The choice ids passed to `WaitChoice::new(…)` outside tests: a `CHOICE_*` constant (its
/// value is its name in lower case) or a string literal.
fn offered_choices(source: &str) -> BTreeSet<String> {
    let code = source.split("#[cfg(test)]").next().unwrap();
    code.split("WaitChoice::new(")
        .skip(1)
        .map(|rest| {
            let id = rest.split(',').next().unwrap().trim();
            let id = id.rsplit("::").next().unwrap();
            match id.strip_prefix("CHOICE_") {
                Some(name) => name.to_lowercase(),
                None => id.trim_matches('"').to_owned(),
            }
        })
        .collect()
}

/// The choices of Tamma AI's own coding and debugging questions, from the shared file.
fn asked_by_tamma_ai() -> BTreeSet<String> {
    let file: serde_json::Value = serde_json::from_str(include_str!(
        "../../tamma-brain-client/contracts/server-steps.v1.json"
    ))
    .unwrap();
    let flows = file["flows"].as_array().unwrap();
    let choices: BTreeSet<String> = flows
        .iter()
        .filter(|f| f["flow"] == "desktop-coding" || f["flow"] == "desktop-debug")
        .flat_map(|f| f["questions"].as_array().unwrap())
        .flat_map(|q| q["choices"].as_array().unwrap())
        .map(|c| c.as_str().unwrap().to_owned())
        .collect();
    assert!(choices.contains("retry"));
    choices
}

#[test]
fn the_shell_takes_every_route_and_choice_tammad_takes() {
    assert_eq!(shell_list("REQUIREMENTS_ROUTES"), set(requirements::ROUTES));
    assert_eq!(
        shell_list("REQUIREMENTS_CHOICES"),
        set(requirements::policy::CHOICES)
    );
    assert_eq!(shell_list("DEVRUNS_CHOICES"), set(devruns::RESPOND_CHOICES));
}

#[test]
fn tammads_lists_are_the_choices_its_waits_offer() {
    assert_eq!(
        offered_in("requirements"),
        set(requirements::policy::CHOICES)
    );
    let mut devrun_choices = offered_in("devruns");
    devrun_choices.extend(asked_by_tamma_ai());
    assert_eq!(devrun_choices, set(devruns::RESPOND_CHOICES));
    // Choices are offered only where the reader above looks, and only through
    // `WaitChoice::new`: a struct literal elsewhere would offer a choice it cannot see.
    for (path, code) in daemon_sources() {
        if !(path.starts_with("requirements/") || path.starts_with("devruns/")) {
            assert!(offered_choices(&code).is_empty(), "{path} offers a choice");
        }
        if path != WAIT_CHOICE_HOME {
            assert!(
                !code.replace("-> WaitChoice {", "").contains("WaitChoice {"),
                "{path} builds a WaitChoice as a struct literal; use WaitChoice::new"
            );
        }
    }
}

#[test]
fn the_readers_see_what_they_should() {
    // A list the reader cannot find, or a choice it would misread, fails loudly.
    assert!(std::panic::catch_unwind(|| shell_list("NO_SUCH_LIST")).is_err());
    assert_eq!(
        offered_choices(
            "WaitChoice::new(coding::CHOICE_MORE_INFO, \"More\"), WaitChoice::new(\"retry\", \"x\")\n#[cfg(test)]\nWaitChoice::new(\"test_only\", \"t\")"
        ),
        set(&["more_info", "retry"])
    );
}
