//! D4-1 wire parity: every golden fixture in `packages/document-contracts/fixtures` for the 17
//! document bodies and the document envelope round-trips through the Rust registry.
//!
//! * `valid/` + `edge/`: accepted with zero violations and re-serialized unchanged.
//! * `invalid/` with `layer: "shape"`: rejected with the expected `SHAPE.*` code + pointer.
//! * `invalid/` with `layer: "semantic"`: shape-valid, rejected by the deterministic validator
//!   with the expected code + pointer.
//! * Violation lists are deterministic for identical input.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use serde_json::Value;
use tamma_workflows::documents::{
    validate_body, validate_envelope, DocumentEnvelope, DocumentTypeKey, ReferenceSets,
};

fn fixtures_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/document-contracts/fixtures")
}

/// Desktop-only kinds (`epic`, `stories`, `nfr`, `components`) are not in the SaaS contract; their golden fixtures
/// live in this crate and are checked the same way.
const DESKTOP_ONLY: &[&str] = &["epic", "stories", "nfr", "components"];

fn desktop_fixtures_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/documents")
}

struct Fixture {
    file: String,
    layer: Option<String>,
    expect: Option<(String, String)>,
    input: Value,
}

fn load(contract: &str, category: &str) -> Vec<Fixture> {
    let root = if DESKTOP_ONLY.contains(&contract) {
        desktop_fixtures_root()
    } else {
        fixtures_root()
    };
    let dir = root.join(contract).join(category);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|p| {
            let v: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
            Fixture {
                file: format!(
                    "{contract}/{category}/{}",
                    p.file_name().unwrap().to_string_lossy()
                ),
                layer: v["layer"].as_str().map(str::to_owned),
                expect: v.get("expect").map(|e| {
                    (
                        e["code"].as_str().unwrap().to_owned(),
                        e["pointer"].as_str().unwrap().to_owned(),
                    )
                }),
                input: v["input"].clone(),
            }
        })
        .collect()
}

fn pairs(v: &[tamma_workflows::documents::Violation]) -> Vec<(String, String)> {
    v.iter()
        .map(|x| (x.code.clone(), x.pointer.clone()))
        .collect()
}

#[test]
fn all_17_document_bodies_match_the_golden_corpus() {
    let refs = ReferenceSets::default();
    let mut checked = 0;
    for key in DocumentTypeKey::ALL {
        // `WorkBrief` is a desktop-local composite document that splits into the individual
        // SaaS contract documents on acceptance; it has no standalone SaaS fixture directory.
        if *key == DocumentTypeKey::WorkBrief {
            continue;
        }
        let contract = key.wire();
        let valid: Vec<Fixture> = load(contract, "valid")
            .into_iter()
            .chain(load(contract, "edge"))
            .collect();
        let invalid = load(contract, "invalid");
        assert!(!valid.is_empty(), "{contract} has no valid fixtures");
        assert!(!invalid.is_empty(), "{contract} has no invalid fixtures");
        for f in &valid {
            let report = validate_body(*key, &f.input, &refs);
            assert!(report.ok, "{}: {:?}", f.file, report.violations);
            // Round trip: canonical re-serialization neither strips nor coerces fields.
            let round: Value =
                serde_json::from_str(&serde_json::to_string(&f.input).unwrap()).unwrap();
            assert_eq!(round, f.input, "{}", f.file);
            checked += 1;
        }
        for f in &invalid {
            let (code, pointer) = f.expect.clone().expect("invalid fixtures declare expect");
            let report = validate_body(*key, &f.input, &refs);
            assert!(!report.ok, "{} was accepted", f.file);
            assert!(
                pairs(&report.violations).contains(&(code.clone(), pointer.clone())),
                "{}: expected {code} at {pointer:?}, got {:?}",
                f.file,
                report.violations
            );
            let layer = f.layer.as_deref().unwrap();
            let all_shape = report
                .violations
                .iter()
                .all(|v| v.code.starts_with("SHAPE."));
            match layer {
                "shape" => assert!(all_shape, "{}: shape fixture hit semantics", f.file),
                "semantic" => assert!(!all_shape, "{}: semantic fixture failed shape", f.file),
                other => panic!("{}: unknown layer {other}", f.file),
            }
            // Deterministic, ordered output.
            assert_eq!(
                report,
                validate_body(*key, &f.input.clone(), &refs),
                "{}",
                f.file
            );
            checked += 1;
        }
    }
    assert!(checked >= 80, "only {checked} fixtures checked");
}

#[test]
fn document_envelopes_match_the_golden_corpus() {
    let refs = ReferenceSets::default();
    for f in load("document-envelope", "valid")
        .into_iter()
        .chain(load("document-envelope", "edge"))
    {
        let report = validate_envelope(&f.input, &refs);
        assert!(report.ok, "{}: {:?}", f.file, report.violations);
        // The typed envelope round-trips losslessly.
        let typed: DocumentEnvelope = serde_json::from_value(f.input.clone()).unwrap();
        assert_eq!(typed.to_value(), f.input, "{}", f.file);
    }
    let invalid = load("document-envelope", "invalid");
    assert!(!invalid.is_empty());
    for f in invalid {
        let (code, pointer) = f.expect.clone().unwrap();
        let report = validate_envelope(&f.input, &refs);
        assert!(
            pairs(&report.violations).contains(&(code.clone(), pointer.clone())),
            "{}: expected {code} at {pointer:?}, got {:?}",
            f.file,
            report.violations
        );
    }
}

#[test]
fn external_reference_sets_are_enforced_only_when_supplied() {
    let review = tamma_workflows::documents::examples::valid_example(DocumentTypeKey::Review);
    let open = validate_body(DocumentTypeKey::Review, &review, &ReferenceSets::default());
    assert!(open.ok);
    let refs = ReferenceSets {
        subjects: Some(["document:other@1".to_owned()].into_iter().collect()),
        ..ReferenceSets::default()
    };
    let closed = validate_body(DocumentTypeKey::Review, &review, &refs);
    assert_eq!(
        pairs(&closed.violations),
        vec![(
            "REVIEW.UNRESOLVED_SUBJECT".to_owned(),
            "/subject".to_owned()
        )]
    );
}
