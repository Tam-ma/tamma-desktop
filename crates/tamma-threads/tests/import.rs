//! D1-3: signed legacy import — verify before commit, idempotent re-import with identical
//! counts and source-ID mappings, fail-closed tamper handling and no secret extraction.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{err_code, ok, signing_key, Fx};
use serde_json::{json, Value};
use tamma_threads::import::builder::{pack, sample};

fn write_archive(fx: &Fx, name: &str, bytes: &[u8]) -> String {
    let p = fx.base.join(name);
    std::fs::write(&p, bytes).unwrap();
    p.to_string_lossy().into_owned()
}

fn table_counts(fx: &Fx) -> Vec<i64> {
    let c = rusqlite::Connection::open(fx.home.join("threads/threads.sqlite")).unwrap();
    [
        "import_runs",
        "import_source_map",
        "imported_entities",
        "imported_events",
        "reauth_requirements",
        "event_outbox",
    ]
    .iter()
    .map(|t| {
        c.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get(0))
            .unwrap()
    })
    .collect()
}

#[test]
fn signed_archive_imports_once_and_replays_identically() {
    let fx = Fx::new();
    let t = fx.threads();
    let archive = write_archive(
        &fx,
        "tamma-local-export-v1.tar.gz",
        &sample("exp-2025-001").build(&signing_key(), "legacy-exporter-test"),
    );

    let dry = ok(
        &t,
        "import.legacy_v1",
        json!({"archive_path": archive, "dry_run": true}),
    );
    assert_eq!(dry["verified"], true);
    assert_eq!(table_counts(&fx)[0], 0, "a dry run commits nothing");

    let first = ok(&t, "import.legacy_v1", json!({"archive_path": archive}));
    assert_eq!(first["replayed"], false);
    for (k, n) in [
        ("roles", 2),
        ("prompt_overrides", 2),
        ("conventions", 1),
        ("documents", 2),
        ("workflows", 1),
        ("budgets", 1),
        ("action_policies", 2),
        ("events", 3),
        ("providers", 2),
        ("settings", 1),
    ] {
        assert_eq!(first["counts"][k], n, "count for {k}");
    }
    assert_eq!(first["reauth"].as_array().unwrap().len(), 2);
    let after_first = table_counts(&fx);
    let status1 = ok(
        &t,
        "import.status",
        json!({"export_id": "exp-2025-001", "include_map": true}),
    );

    let second = ok(&t, "import.legacy_v1", json!({"archive_path": archive}));
    assert_eq!(second["replayed"], true);
    assert_eq!(second["import_id"], first["import_id"]);
    assert_eq!(second["counts"], first["counts"]);
    assert_eq!(second["source_map_digest"], first["source_map_digest"]);
    assert_eq!(
        table_counts(&fx),
        after_first,
        "no new rows or events on replay"
    );
    let status2 = ok(
        &t,
        "import.status",
        json!({"export_id": "exp-2025-001", "include_map": true}),
    );
    assert_eq!(
        status1["imports"][0]["source_map"],
        status2["imports"][0]["source_map"]
    );
    assert_eq!(
        status1["imports"][0]["live_counts"],
        status2["imports"][0]["live_counts"]
    );

    // A fresh home importing the same archive derives the same mappings.
    let fx2 = Fx::new();
    let t2 = fx2.threads();
    let archive2 = write_archive(&fx2, "copy.tar.gz", &std::fs::read(&archive).unwrap());
    let other = ok(&t2, "import.legacy_v1", json!({"archive_path": archive2}));
    assert_eq!(other["source_map_digest"], first["source_map_digest"]);

    // Imported roles / prompts are materialized into the global layer with provenance.
    let prov = ok(
        &t,
        "config.provenance",
        json!({"path": "roles.release-captain.display_name"}),
    );
    assert_eq!(prov["value"], "Release Captain");
    assert_eq!(prov["winning_layer"], "global");
    assert_eq!(ok(&t, "config.resolve", json!({}))["valid"], true);
    // A workflow imported mid-run is paused, never resumed implicitly.
    assert_eq!(fx.count("WORKFLOW.IMPORT.PAUSED"), 1);
    let snap = fx.store.snapshot().unwrap();
    let workflows = snap.tables.iter().find(|t| t.name == "workflows").unwrap();
    assert_eq!(
        workflows
            .rows
            .iter()
            .filter(|r| r.status == "imported_paused")
            .count(),
        1
    );

    // Secrets were never read: only re-authorization checklist items exist.
    let req = status1["imports"][0]["reauth"][0]["requirement_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        ok(&t, "import.reauth.complete", json!({"requirement_id": req}))["status"],
        "completed"
    );
    assert_eq!(fx.count("MIGRATION.EVENT.IMPORTED"), 3);
    assert_eq!(fx.count("MIGRATION.IMPORT.COMPLETED"), 1);
    assert!(
        fx.rejected().is_empty(),
        "store rejected: {:?}",
        fx.rejected()
    );
}

#[test]
fn a_role_that_cannot_be_written_as_toml_fails_the_import_and_writes_no_role_file() {
    let fx = Fx::new();
    let t = fx.threads();
    let archive = write_archive(
        &fx,
        "unrepresentable-role.tar.gz",
        &sample("exp-toml-001")
            .component(
                "roles",
                vec![
                    json!({"id": "release-captain", "display_name": "Release Captain"}),
                    json!({"id": "qa-lead", "display_name": "QA Lead"}),
                    json!({"id": "big-tools", "display_name": "Big Tools", "allowed_tools": [u64::MAX]}),
                ],
            )
            .build(&signing_key(), "legacy-exporter-test"),
    );
    let err = t
        .call("import.legacy_v1", "test", json!({"archive_path": archive}))
        .unwrap_err();
    // Reduce the error to booleans so no part of it is formatted into the test output.
    let is_schema_error = err.stable_code() == Some("IMPORT.SCHEMA_INVALID");
    let names_role = err.to_string().contains("big-tools");
    assert!(is_schema_error, "fails with IMPORT.SCHEMA_INVALID");
    assert!(names_role, "the error names the role");
    assert!(
        !fx.home.join("agents").join("big-tools.toml").exists(),
        "no empty role file is materialized"
    );
    assert!(
        !fx.home.join("agents").join("release-captain.toml").exists(),
        "no role is materialized from a failed import"
    );
    assert_eq!(
        &table_counts(&fx)[..5],
        &[0, 0, 0, 0, 0],
        "nothing committed"
    );
}

#[test]
fn an_export_with_an_undecodable_filename_reports_the_entry_and_commits_nothing() {
    use std::io::Write;

    let mut header = tar::Header::new_gnu();
    header.set_path("manifest.json").unwrap();
    header.as_mut_bytes()[0] = 0xff;
    header.set_mode(0o600);
    header.set_size(2);
    header.set_cksum();
    let mut archive = tar::Builder::new(Vec::new());
    archive.append(&header, &b"{}"[..]).unwrap();
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(&archive.into_inner().unwrap()).unwrap();

    let fx = Fx::new();
    let service = fx.threads();
    let path = write_archive(&fx, "bad-name.tar.gz", &gz.finish().unwrap());
    let error = service
        .call("import.legacy_v1", "test", json!({"archive_path":path}))
        .unwrap_err();
    assert_eq!(error.stable_code(), Some("IMPORT.ARCHIVE_UNSAFE"));
    assert_eq!(error.message, "archive entry path is not valid UTF-8");
    assert_eq!(&table_counts(&fx)[..5], &[0; 5]);
}

fn tampered(f: impl Fn(&mut Vec<(String, Vec<u8>)>)) -> Vec<u8> {
    let mut entries = sample("exp-2025-002").entries(&signing_key(), "legacy-exporter-test");
    f(&mut entries);
    pack(&entries)
}

#[test]
fn tampered_untrusted_and_unsafe_archives_fail_closed() {
    let fx = Fx::new();
    let t = fx.threads();
    let cases: Vec<(&str, Vec<u8>, &str)> = vec![
        (
            "component",
            tampered(|e| {
                let roles = e.iter_mut().find(|(p, _)| p == "components/roles.json").unwrap();
                roles.1 = String::from_utf8(roles.1.clone()).unwrap().replace("Release Captain", "Release Kaptain").into_bytes();
            }),
            "IMPORT.CHECKSUM_MISMATCH",
        ),
        (
            "manifest",
            tampered(|e| {
                let m = &mut e[0].1;
                let mut v: Value = serde_json::from_slice(m).unwrap();
                v["export_id"] = json!("exp-2025-forged");
                *m = serde_json::to_vec(&v).unwrap();
            }),
            "IMPORT.SIGNATURE_INVALID",
        ),
        (
            "extra",
            tampered(|e| e.push(("components/settings.json".into(), b"{}".to_vec()))),
            "IMPORT.ARCHIVE_UNSAFE",
        ),
        (
            "traversal",
            {
                // tar::Builder refuses `..`; build the raw header by hand.
                let mut entries = sample("exp-2025-003").entries(&signing_key(), "legacy-exporter-test");
                entries.truncate(1);
                raw_tar_gz(&entries, "../escape.json")
            },
            "IMPORT.ARCHIVE_UNSAFE",
        ),
        ("garbage", b"not an archive".to_vec(), "IMPORT.ARCHIVE_UNSAFE"),
        (
            "untrusted",
            sample("exp-2025-004").build(&ed25519_dalek::SigningKey::from_bytes(&[9u8; 32]), "legacy-exporter-test"),
            "IMPORT.SIGNATURE_INVALID",
        ),
        (
            "unknown-key",
            sample("exp-2025-005").build(&signing_key(), "someone-else"),
            "IMPORT.UNTRUSTED_KEY",
        ),
        (
            "secret",
            sample("exp-2025-006")
                .component("providers", vec![json!({"id": "p1", "integration_kind": "provider", "display_name": "API", "api_key": "inline-credential-value"})])
                .build(&signing_key(), "legacy-exporter-test"),
            "IMPORT.SECRET_MATERIAL",
        ),
        (
            "lineage",
            sample("exp-2025-007")
                .component("documents", vec![json!({"id": "d1", "type": "design", "title": "x", "parent_id": "missing"})])
                .build(&signing_key(), "legacy-exporter-test"),
            "IMPORT.DANGLING_REFERENCE",
        ),
    ];
    for (name, bytes, code) in cases {
        let path = write_archive(&fx, &format!("{name}.tar.gz"), &bytes);
        assert_eq!(
            err_code(&t, "import.legacy_v1", json!({"archive_path": path})),
            code,
            "case {name}"
        );
    }
    let counts = table_counts(&fx);
    assert_eq!(&counts[..5], &[0, 0, 0, 0, 0], "nothing was committed");
    assert_eq!(fx.count("MIGRATION.IMPORT.FAILED"), 9);
    let seen = fx.seen.lock().unwrap();
    assert!(seen
        .events
        .iter()
        .all(|e| !e.payload.to_string().contains("inline-credential-value")));
    drop(seen);

    // Same export id, different content → conflict (after a clean first import).
    let a = write_archive(
        &fx,
        "a.tar.gz",
        &sample("exp-2025-010").build(&signing_key(), "legacy-exporter-test"),
    );
    ok(&t, "import.legacy_v1", json!({"archive_path": a}));
    let b = write_archive(
        &fx,
        "b.tar.gz",
        &sample("exp-2025-010")
            .component(
                "settings",
                vec![json!({"id": "s", "key": "ui.theme", "value": "light"})],
            )
            .build(&signing_key(), "legacy-exporter-test"),
    );
    assert_eq!(
        err_code(&t, "import.legacy_v1", json!({"archive_path": b})),
        "IMPORT.EXPORT_ID_CONFLICT"
    );
    assert!(
        fx.rejected().is_empty(),
        "store rejected: {:?}",
        fx.rejected()
    );
}

/// A gzip'd tar whose second entry carries an arbitrary (unsafe) name.
fn raw_tar_gz(entries: &[(String, Vec<u8>)], evil: &str) -> Vec<u8> {
    use std::io::Write;
    let mut tar = Vec::new();
    let mut push = |name: &str, body: &[u8]| {
        let mut h = [0u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[100..107].copy_from_slice(b"0000644");
        h[108..115].copy_from_slice(b"0000000");
        h[116..123].copy_from_slice(b"0000000");
        let size = format!("{:011o}", body.len());
        h[124..135].copy_from_slice(size.as_bytes());
        h[136..147].copy_from_slice(b"00000000000");
        h[156] = b'0';
        h[257..263].copy_from_slice(b"ustar\0");
        h[263..265].copy_from_slice(b"00");
        h[148..156].copy_from_slice(b"        ");
        let sum: u32 = h.iter().map(|b| u32::from(*b)).sum();
        h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
        tar.extend_from_slice(&h);
        tar.extend_from_slice(body);
        tar.resize(tar.len().div_ceil(512) * 512, 0);
    };
    for (p, b) in entries {
        push(p, b);
    }
    push(evil, b"{}");
    tar.extend_from_slice(&[0u8; 1024]);
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&tar).unwrap();
    gz.finish().unwrap()
}

#[test]
fn missing_export_files_and_invalid_manifests_leave_the_import_ledger_empty() {
    let fx = Fx::new();
    let t = fx.threads();
    let cases = [
        ("empty", pack(&[]), "IMPORT.UNSUPPORTED_FORMAT"),
        (
            "invalid-json",
            pack(&[("manifest.json".into(), b"{".to_vec())]),
            "IMPORT.UNSUPPORTED_FORMAT",
        ),
        (
            "missing-id",
            sample("").build(&signing_key(), "legacy-exporter-test"),
            "IMPORT.SCHEMA_INVALID",
        ),
        (
            "missing-component",
            tampered(|entries| {
                entries.pop();
            }),
            "IMPORT.CHECKSUM_MISMATCH",
        ),
        (
            "missing-field",
            sample("sample")
                .component("roles", vec![json!({"display_name":"Sample"})])
                .build(&signing_key(), "legacy-exporter-test"),
            "IMPORT.SCHEMA_INVALID",
        ),
        (
            "empty-signature",
            tampered(|entries| {
                let mut manifest: Value = serde_json::from_slice(&entries[0].1).unwrap();
                manifest["signature"]["value"] = json!("");
                entries[0].1 = serde_json::to_vec(&manifest).unwrap();
            }),
            "IMPORT.SIGNATURE_INVALID",
        ),
    ];
    for (name, bytes, expected) in cases {
        let file = write_archive(&fx, name, &bytes);
        assert_eq!(
            err_code(&t, "import.legacy_v1", json!({"archive_path":file})),
            expected,
            "{name}"
        );
        assert_eq!(&table_counts(&fx)[..5], &[0, 0, 0, 0, 0]);
    }
    let missing = fx.base.join("missing-export.tar.gz");
    let err = t
        .call("import.legacy_v1", "test", json!({"archive_path":missing}))
        .unwrap_err();
    assert!(
        err.to_string().contains("does not exist"),
        "names the missing archive"
    );
}

#[test]
fn signed_components_with_schema_errors_identify_the_field_before_any_commit() {
    use base64::Engine as _;
    use ed25519_dalek::Signer;
    use sha2::{Digest, Sha256};
    use tamma_threads::import::{archive::signing_payload, builder::ExportBuilder};
    let fx = Fx::new();
    let t = fx.threads();
    for (defect, detail) in [
        ("list", "components must be a list"),
        ("json", "not valid JSON"),
        ("items", "no items list"),
    ] {
        let key = signing_key();
        let mut entries = ExportBuilder::new("sample")
            .component("roles", vec![])
            .entries(&key, "legacy-exporter-test");
        let mut manifest: Value = serde_json::from_slice(&entries[0].1).unwrap();
        if defect == "list" {
            manifest["components"] = Value::Null;
        } else {
            entries[1].1 = if defect == "json" {
                b"{".to_vec()
            } else {
                b"{}".to_vec()
            };
            manifest["components"][0]["bytes"] = json!(entries[1].1.len());
            manifest["components"][0]["sha256"] = json!(hex::encode(Sha256::digest(&entries[1].1)));
        }
        let payload = signing_payload(&manifest);
        manifest["signature"]["canonical_digest"] =
            json!(format!("sha256:{}", hex::encode(Sha256::digest(&payload))));
        manifest["signature"]["value"] =
            json!(base64::engine::general_purpose::STANDARD.encode(key.sign(&payload).to_bytes()));
        entries[0].1 = serde_json::to_vec(&manifest).unwrap();
        let file = write_archive(&fx, defect, &pack(&entries));
        let err = t
            .call("import.legacy_v1", "test", json!({"archive_path":file}))
            .unwrap_err();
        assert_eq!(err.stable_code(), Some("IMPORT.SCHEMA_INVALID"));
        assert!(err.to_string().contains(detail), "{defect}: names {detail}");
        assert_eq!(table_counts(&fx)[0], 0);
    }
}

#[test]
fn a_damaged_configured_exporter_key_produces_an_untrusted_key_diagnostic() {
    use tamma_threads::import::{archive::verify, TrustedKey};
    let id = "fixture";
    let archive = sample("export").build(&signing_key(), id);
    let key = TrustedKey {
        key_id: id.into(),
        public_key: [2; 32],
    };
    let err = verify(&archive, &[key]).unwrap_err();
    assert_eq!(err.stable_code(), Some("IMPORT.UNTRUSTED_KEY"));
    assert_eq!(err.message, "trusted key is not a valid ed25519 public key");
}

#[test]
fn conflicting_stored_entity_rolls_back_the_incoming_import_and_keeps_its_original_content() {
    let fx = Fx::new();
    let t = fx.threads();
    let id = "export-collision";
    let path = write_archive(
        &fx,
        "sample.tar.gz",
        &sample(id).build(&signing_key(), "legacy-exporter-test"),
    );
    let conn = rusqlite::Connection::open(fx.home.join("threads/threads.sqlite")).unwrap();
    let key = tamma_threads::events::derived_uuid(&["tamma-import-v1", id, "roles", "qa-lead"])
        .to_string();
    conn.execute(
        "INSERT INTO imported_entities(kind,target_id,import_id,content,content_sha256,state) VALUES('roles',?1,'original','{}','old','imported')",
        [&key],
    ).unwrap();
    assert_eq!(
        err_code(&t, "import.legacy_v1", json!({"archive_path":path})),
        "IMPORT.ID_COLLISION"
    );
    let (owner, content): (String, String) = conn
        .query_row(
            "SELECT import_id,content FROM imported_entities WHERE target_id=?1",
            [&key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((owner.as_str(), content.as_str()), ("original", "{}"));
    assert_eq!(&table_counts(&fx)[..3], [0, 0, 1]);
}

#[test]
fn an_interrupted_export_reports_the_truncated_entry_and_leaves_import_tables_unchanged() {
    let content = b"sample data ".repeat(1024);
    let mut header = tar::Header::new_gnu();
    header.set_size(content.len() as u64);
    header.set_mode(0o600);
    let gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::none());
    let mut archive = tar::Builder::new(gzip);
    archive
        .append_data(&mut header, "manifest.json", content.as_slice())
        .unwrap();
    let bytes = archive.into_inner().unwrap().finish().unwrap();
    let fx = Fx::new();
    let service = fx.threads();
    let before = table_counts(&fx);
    let path = write_archive(&fx, "partial.tar.gz", &bytes[..bytes.len() / 2]);
    let error = service
        .call("import.legacy_v1", "test", json!({"archive_path":path}))
        .unwrap_err();
    assert_eq!(error.message, "archive entry is truncated");
    assert_eq!(error.stable_code(), Some("IMPORT.ARCHIVE_UNSAFE"));
    assert_eq!(table_counts(&fx)[..5], before[..5]);
}
