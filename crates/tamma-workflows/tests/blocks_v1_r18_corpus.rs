//! Shared `blocks.v1` r18 fixture corpus test (valid, invalid, cases, held).
//!
//! Runs `blocks_v1::validator::validate_flow_for_piece(..., 1)` against the frozen r18 corpus
//! copied under `tests/fixtures/blocks_v1_r18/` alongside its `HASH.txt`.
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use serde_json::Value;

use tamma_workflows::blocks_v1::validator;

const EXPECTED_R18_HASH: &str = "fdbdf434e15148b133204ded64583e8be9b5ca3acc9e73e60a0a3827dec135ef";

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("blocks_v1_r18")
}

fn json_files(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("json"))
        .collect();
    out.sort();
    out
}

#[test]
fn r18_corpus_hash_and_piece1_validation() {
    let root = fixture_root();
    let hash = std::fs::read_to_string(root.join("HASH.txt"))
        .unwrap()
        .trim()
        .to_owned();
    assert_eq!(hash, EXPECTED_R18_HASH);

    // 1. `valid/`: every file must either pass piece 1 (`Ok`) or be refused cleanly as `not_built_yet`.
    let valid_files = json_files(&root.join("valid"));
    assert_eq!(valid_files.len(), 33);
    let mut valid_p1_ok = 0usize;
    let mut valid_later = 0usize;
    for path in &valid_files {
        let raw_text = std::fs::read_to_string(path).unwrap();
        let val: Value = serde_json::from_str(&raw_text).unwrap();
        match validator::validate_flow_for_piece(&val, 1) {
            Ok(()) => valid_p1_ok += 1,
            Err(e) if e.code == "not_built_yet" => valid_later += 1,
            Err(e) => panic!(
                "valid/{} failed with unexpected error {}: {}",
                path.file_name().unwrap().to_string_lossy(),
                e.code,
                e.message
            ),
        }
    }
    assert_eq!(valid_p1_ok, 6, "expected 6 piece-1 valid flows");
    assert_eq!(valid_later, 27, "expected 27 later-piece valid flows");

    // 2. `held/`: every file has `expect: []`; must either pass piece 1 (`Ok`) or be `not_built_yet`.
    let held_files = json_files(&root.join("held"));
    assert_eq!(held_files.len(), 222);
    let mut held_p1_ok = 0usize;
    let mut held_later = 0usize;
    for path in &held_files {
        let raw: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let flow = raw.get("flow").unwrap_or(&raw);
        match validator::validate_flow_for_piece(flow, 1) {
            Ok(()) => held_p1_ok += 1,
            Err(e) if e.code == "not_built_yet" => held_later += 1,
            Err(e) => panic!(
                "held/{} failed with unexpected error {}: {}",
                path.file_name().unwrap().to_string_lossy(),
                e.code,
                e.message
            ),
        }
    }
    assert_eq!(held_p1_ok, 85, "expected 85 piece-1 held flows");
    assert_eq!(held_later, 137, "expected 137 later-piece held flows");

    // 3. `invalid/`: every file whose `expect` contains a shape/allowlist code checked by the
    // runtime piece-1 validator must be refused (never accepted as valid).
    let invalid_files = json_files(&root.join("invalid"));
    assert_eq!(invalid_files.len(), 591);
    let runtime_shape_codes = [
        "not_built_yet",
        "wrong_form",
        "other_form_version",
        "unknown_field",
        "unknown_kind",
        "who_missing",
        "bad_done_when",
        "wrong_type",
        "nothing_inside",
        "state_missing",
        "bad_way",
        "loop_without_else",
        "bad_test",
        "bad_setting",
        "type_not_allowed",
        "name_twice",
    ];
    let mut missed_invalid = Vec::new();
    for path in &invalid_files {
        let raw_text = std::fs::read_to_string(path).unwrap();
        // Deeply nested invalid fixtures (e.g. `bad_way` too deep) exceed serde_json's recursion
        // limit and are rejected at parse time, which counts as refused.
        let Ok(raw) = serde_json::from_str::<Value>(&raw_text) else {
            continue;
        };
        let expect: Vec<&str> = raw
            .get("expect")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let flow = raw.get("flow").unwrap_or(&raw);
        let raw_odd = validator::check_raw_json_odd_values(&raw_text);
        let res = validator::validate_flow_for_piece(flow, 1);
        if expect.iter().any(|c| runtime_shape_codes.contains(c)) && raw_odd.is_ok() && res.is_ok()
        {
            missed_invalid.push(format!(
                "invalid/{} expected {:?}",
                path.file_name().unwrap().to_string_lossy(),
                expect
            ));
        }
    }
    assert!(
        missed_invalid.is_empty(),
        "runtime validator accepted {} invalid fixture(s):\n{}",
        missed_invalid.len(),
        missed_invalid.join("\n")
    );

    // 4. `cases/`: every `expect: []` case must either pass piece 1 (`Ok`) or be `not_built_yet`.
    let case_files = json_files(&root.join("cases"));
    assert_eq!(case_files.len(), 229);
    for path in &case_files {
        let raw: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let expect: Vec<&str> = raw
            .get("expect")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let flow = raw.get("flow").unwrap_or(&raw);
        if expect.is_empty() {
            match validator::validate_flow_for_piece(flow, 1) {
                Ok(()) => {}
                Err(e) if e.code == "not_built_yet" => {}
                Err(e) => panic!(
                    "cases/{} (expect: []) failed with unexpected error {}: {}",
                    path.file_name().unwrap().to_string_lossy(),
                    e.code,
                    e.message
                ),
            }
        }
    }
}
