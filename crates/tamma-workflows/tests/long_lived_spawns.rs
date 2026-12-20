//! The ratchet behind `tamma_core::long_lived`: every place the run's own crates start a
//! program records it for the run, through `Cmd::spawn_long_lived`,
//! `Cmd::spawn_retrying_long_lived` or `long_lived::started` in the same function. A new place
//! that starts a program and records nothing fails here: record it, or (for a program that
//! cannot outlive the call) say why below.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use regex::Regex;

/// The crates whose programs a run starts.
const CRATES: &[&str] = &["tamma-workflows", "tamma-computer-use"];

/// Places that start a program and need no record, as `(file, function, why)`. Empty today.
const NOT_LONG_LIVED: &[(&str, &str, &str)] = &[];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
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

/// Every `(file, function, line)` that starts a program, and whether its function records it.
fn starts() -> Vec<(String, String, String, bool)> {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let start = Regex::new(
        r"\.spawn\(\)|\.spawn_retrying\(\)|\.spawn_std\(|\.spawn_long_lived\(|\.spawn_retrying_long_lived\(",
    )
    .unwrap();
    let records =
        Regex::new(r"spawn_long_lived\(|spawn_retrying_long_lived\(|long_lived::started\(")
            .unwrap();
    let function = Regex::new(r"^\s*(pub(\([a-z]+\))?\s+)?(const\s+)?(async\s+)?fn (\w+)").unwrap();
    let mut found = Vec::new();
    for name in CRATES {
        let mut files = Vec::new();
        rust_files(&crates.join(name).join("src"), &mut files);
        files.sort();
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap();
            let lines: Vec<&str> = production(&text).lines().collect();
            let rel = file.strip_prefix(crates).unwrap().display().to_string();
            for (i, line) in lines.iter().enumerate() {
                let code = line.split("//").next().unwrap_or_default();
                if !start.is_match(code) {
                    continue;
                }
                // The function the line sits in, up to the next one.
                let begin = (0..=i).rev().find(|j| function.is_match(lines[*j]));
                let Some(begin) = begin else {
                    found.push((rel.clone(), String::new(), line.trim().to_owned(), false));
                    continue;
                };
                let end = (i + 1..lines.len())
                    .find(|j| function.is_match(lines[*j]))
                    .unwrap_or(lines.len());
                let name = function.captures(lines[begin]).unwrap()[5].to_owned();
                let body = lines[begin..end].join("\n");
                found.push((
                    rel.clone(),
                    name,
                    line.trim().to_owned(),
                    records.is_match(&body),
                ));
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
