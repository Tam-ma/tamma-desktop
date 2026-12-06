//! Store B never depends on store A: `tamma-context` must not reach `tamma-store` (and so
//! `dcb_events`), directly or through any dependency.
#![allow(clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};

fn lockfile() -> toml::Table {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.lock");
    std::fs::read_to_string(path).unwrap().parse().unwrap()
}

/// Every package `root` reaches in the workspace lockfile (normal, build and dev dependencies).
fn reachable(lock: &toml::Table, root: &str) -> BTreeSet<String> {
    let mut deps: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for pkg in lock["package"].as_array().unwrap() {
        let name = pkg["name"].as_str().unwrap().to_owned();
        let list: Vec<String> = pkg
            .get("dependencies")
            .and_then(|d| d.as_array())
            .map(|d| {
                d.iter()
                    .map(|v| v.as_str().unwrap().split(' ').next().unwrap().to_owned())
                    .collect()
            })
            .unwrap_or_default();
        deps.entry(name).or_default().extend(list);
    }
    let mut seen = BTreeSet::new();
    let mut todo = vec![root.to_owned()];
    while let Some(next) = todo.pop() {
        if seen.insert(next.clone()) {
            todo.extend(deps.get(&next).cloned().unwrap_or_default());
        }
    }
    seen
}

#[test]
fn tamma_context_cannot_reach_tamma_store() {
    let lock = lockfile();
    let reached = reachable(&lock, "tamma-context");
    assert!(
        reached.contains("tamma-core"),
        "the walk found nothing: {reached:?}"
    );
    assert!(
        !reached.contains("tamma-store"),
        "tamma-context reaches tamma-store"
    );
}

#[test]
fn the_manifest_names_no_store_a() {
    let manifest = include_str!("../Cargo.toml");
    let table: toml::Table = manifest.parse().unwrap();
    for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(deps) = table.get(section).and_then(|d| d.as_table()) {
            assert!(
                !deps.contains_key("tamma-store"),
                "[{section}] names tamma-store"
            );
        }
    }
}
