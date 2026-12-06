//! Every command the shell registers must be declared in `build.rs` and granted to the main
//! window. A missing entry makes the command silently fail in the packaged app.
#![allow(clippy::disallowed_types)]
use std::collections::BTreeSet;

fn src(path: &str) -> String {
    std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(path)).unwrap()
}

fn between<'a>(text: &'a str, start: &str, end: &str) -> &'a str {
    let from = text
        .find(start)
        .unwrap_or_else(|| panic!("missing {start}"))
        + start.len();
    let to = text[from..].find(end).unwrap() + from;
    &text[from..to]
}

#[test]
fn registered_commands_are_declared_and_granted() {
    let lib = src("src/lib.rs");
    let registered: BTreeSet<String> = between(&lib, "generate_handler![", "]")
        .split(',')
        .map(|entry| entry.trim().rsplit("::").next().unwrap().to_owned())
        .filter(|name| !name.is_empty())
        .collect();
    assert!(registered.contains("inherited_account_folders"));

    let build = src("build.rs");
    let declared: BTreeSet<String> = between(&build, ".commands(&[", "])")
        .split(',')
        .map(|entry| entry.trim().trim_matches('"').to_owned())
        .filter(|name| !name.is_empty())
        .collect();

    let capability: serde_json::Value =
        serde_json::from_str(&src("capabilities/main-window.json")).unwrap();
    let granted: BTreeSet<String> = capability["permissions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p.as_str())
        .map(str::to_owned)
        .collect();

    for name in &registered {
        assert!(declared.contains(name), "`{name}` is missing from build.rs");
        let permission = format!("allow-{}", name.replace('_', "-"));
        assert!(
            granted.contains(&permission),
            "`{permission}` is missing from capabilities/main-window.json"
        );
    }
}
