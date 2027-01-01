//! The ratchet behind `tamma_core::long_lived`: every place the run's own crates (and the
//! daemon, which runs the cloud brain's checks) start a program records it for the run:
//! `Cmd::spawn_long_lived` or `Cmd::spawn_retrying_long_lived`, or a plain spawn followed by
//! `long_lived::started` before the next spawn in the same function. Each spawn is checked on
//! its own, comments left out. A new place that starts a program and records nothing fails
//! here: record it, or (for a program that cannot outlive the call) say why below.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use regex::Regex;

/// The crates whose programs a run starts.
const CRATES: &[&str] = &["tamma-workflows", "tamma-computer-use", "tammad"];

/// Places that start a program and need no record, as `(file, function, why)`.
const NOT_LONG_LIVED: &[(&str, &str, &str)] = &[
    (
        "tammad/src/secret_providers.rs",
        "run",
        "the password manager's `op` read: waited for and killed at its timeout in the call",
    ),
    (
        "tammad/src/secrets/targets.rs",
        "run",
        "a secret written to a tool's stdin: waited for and killed at its timeout in the call",
    ),
    (
        "tamma-workflows/src/orch_tools/diagram.rs",
        "run_diagram_render",
        "graphviz `dot` render: stdin written and waited for with wait_with_output inside the call",
    ),
    (
        "tammad/src/blocks_v1_executor.rs",
        "probe_binary_version",
        "short `--version` probe: waited for and killed at its 5-second timeout inside the call",
    ),
];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            // A `tests` folder inside `src` holds unit tests only.
            if path.file_name().is_some_and(|n| n != "tests") {
                rust_files(&path, out);
            }
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The production part of a file: up to its unit tests.
fn production(text: &str) -> &str {
    let tests = Regex::new(r"(?m)^#\[cfg\(test\)\]\s*\n\s*mod \w+").unwrap();
    tests.find(text).map_or(text, |m| &text[..m.start()])
}

/// `text` without its comments, line for line: `//` to the end of a line, and `/* … */` where
/// it starts a line (one inside a string, such as a glob, is code).
fn without_comments(text: &str) -> Vec<String> {
    let block = Regex::new(r"(?ms)^[ \t]*/\*.*?\*/").unwrap();
    let text = block.replace_all(text, |m: &regex::Captures<'_>| {
        // Keep the line count: each line of the comment stays as an empty line.
        "\n".repeat(m[0].matches('\n').count())
    });
    text.lines()
        .map(|line| line.split("//").next().unwrap_or_default().to_owned())
        .collect()
}

/// Every `(function, line)` of `text` that starts a program, and whether that start is
/// recorded.
fn scan(text: &str) -> Vec<(String, String, bool)> {
    let start = Regex::new(
        r"\.spawn\(\)|\.spawn_retrying\(\)|\.spawn_std\(|\.spawn_long_lived\(|\.spawn_retrying_long_lived\(",
    )
    .unwrap();
    let records_itself = Regex::new(r"spawn_long_lived\(|spawn_retrying_long_lived\(").unwrap();
    let records_after = Regex::new(r"long_lived::started\(").unwrap();
    let function = Regex::new(r"^\s*(pub(\([a-z]+\))?\s+)?(const\s+)?(async\s+)?fn (\w+)").unwrap();
    let lines = without_comments(text);
    let spawns: Vec<usize> = (0..lines.len())
        .filter(|i| start.is_match(&lines[*i]))
        .collect();
    let mut found = Vec::new();
    for (n, &i) in spawns.iter().enumerate() {
        let line = lines[i].trim().to_owned();
        // The function the spawn sits in, up to the next one.
        let Some(begin) = (0..=i).rev().find(|j| function.is_match(&lines[*j])) else {
            found.push((String::new(), line, false));
            continue;
        };
        let end = (i + 1..lines.len())
            .find(|j| function.is_match(&lines[*j]))
            .unwrap_or(lines.len());
        let name = function.captures(&lines[begin]).unwrap()[5].to_owned();
        // A plain spawn is recorded by a `started` after it and before the next spawn.
        let until = spawns.get(n + 1).copied().unwrap_or(end).min(end);
        let recorded = records_itself.is_match(&lines[i])
            || lines[i..until].iter().any(|l| records_after.is_match(l));
        found.push((name, line, recorded));
    }
    found
}

/// Every `(file, function, line)` that starts a program, and whether that start is recorded.
fn starts() -> Vec<(String, String, String, bool)> {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut found = Vec::new();
    for name in CRATES {
        let mut files = Vec::new();
        rust_files(&crates.join(name).join("src"), &mut files);
        files.sort();
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap();
            let rel = file
                .strip_prefix(crates)
                .unwrap()
                .display()
                .to_string()
                .replace('\\', "/");
            for (function, line, recorded) in scan(production(&text)) {
                found.push((rel.clone(), function, line, recorded));
            }
        }
    }
    found
}

#[test]
fn every_program_a_run_starts_is_recorded_for_it() {
    let found = starts();
    // The scan sees the places it is meant to.
    assert!(
        found.len() >= 5,
        "the scan found too few places that start a program: {found:#?}"
    );
    let missing: Vec<_> = found
        .iter()
        .filter(|(file, function, _, recorded)| {
            !recorded
                && !NOT_LONG_LIVED
                    .iter()
                    .any(|(f, n, _)| file.ends_with(f) && function == n)
        })
        .collect();
    assert!(
        missing.is_empty(),
        "these start a program and record nothing for the run (use Cmd::spawn_long_lived, \
         Cmd::spawn_retrying_long_lived or tamma_core::long_lived::started):\n{missing:#?}"
    );
}

#[test]
fn each_spawn_is_checked_on_its_own_and_comments_count_for_nothing() {
    let text =
        "fn two() {\n    a.spawn()?;\n    b.spawn()?;\n    long_lived::started(k, 1, true);\n}\n\
                fn commented() {\n    c.spawn()?; // long_lived::started(k, 1, true);\n\
                \x20   /* long_lived::started(k, 1, true);\n */\n}\n\
                fn glob() {\n    let g = \"src/**/*.rs\";\n    f.spawn()?;\n}\n\
                fn itself() {\n    d.spawn_long_lived(k)?;\n}\n\
                // fn hidden() { e.spawn()?; }\n";
    let found: Vec<(String, bool)> = scan(text)
        .into_iter()
        .map(|(function, _, recorded)| (function, recorded))
        .collect();
    assert_eq!(
        found,
        [
            ("two".to_owned(), false),
            ("two".to_owned(), true),
            ("commented".to_owned(), false),
            ("glob".to_owned(), false),
            ("itself".to_owned(), true),
        ]
    );
}
