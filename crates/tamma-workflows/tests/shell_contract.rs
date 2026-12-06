//! Desktop's shell checks some fields of a daemon op before tammad ever sees it. Those lists
//! live in the shell's own Cargo workspace, so they are read here from its source: each must
//! equal what tammad takes, and tammad's lists must equal what its waits really offer.
//! (v0.1.43: the shell still refused the `dismiss` route tammad had taken since #477.)
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use tamma_workflows::{devruns, requirements};

const SHELL_OPS: &str = include_str!("../../../apps/desktop/src-tauri/src/daemon_ops.rs");
const REQUIREMENTS_POLICY: &str = include_str!("../src/requirements/policy.rs");
const DEVRUNS_SOURCES: [&str; 3] = [
    include_str!("../src/devruns/debug.rs"),
    include_str!("../src/devruns/coding.rs"),
    include_str!("../src/devruns/driver.rs"),
];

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
        offered_choices(REQUIREMENTS_POLICY),
        set(requirements::policy::CHOICES)
    );
    let devruns: BTreeSet<String> = DEVRUNS_SOURCES
        .iter()
        .flat_map(|s| offered_choices(s))
        .collect();
    assert_eq!(devruns, set(devruns::RESPOND_CHOICES));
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
