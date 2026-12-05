#![allow(clippy::unwrap_used)]

use tamma_lawh::{
    blobs::{decrypt_object, encrypt_object, object_key, staging_key, BlobStore},
    crypto::{derive_tenant_keys, sha256_hex, Key},
    ids::ulid,
};

#[test]
fn staged_ciphertext_is_readable_at_its_committed_coordinate_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let tenant = "tn_demo";
    let keys = derive_tenant_keys(&Key::random(), tenant, 1);
    let body = b"<p>Published</p>";
    let digest = sha256_hex(body);
    let id = ulid(1);
    let upload = "up_demo";
    let staged = staging_key(tenant, upload, &id).unwrap();
    let committed = object_key(tenant, &digest, &id).unwrap();
    let store = BlobStore::new(dir.path().into()).unwrap();
    assert_eq!(store.root(), dir.path());
    let encrypted = encrypt_object(&keys, tenant, &digest, &id, body).unwrap();
    store.put(tenant, &staged, &encrypted).unwrap();
    assert_eq!(store.list_staging(tenant).unwrap(), [upload]);
    assert!(store.list_objects(tenant).unwrap().is_empty());
    store.promote(tenant, &staged, &committed).unwrap();
    store.remove_staging(tenant, upload).unwrap();
    let reopened = BlobStore::new(dir.path().into()).unwrap();
    assert!(reopened.list_staging(tenant).unwrap().is_empty());
    assert_eq!(
        reopened.list_objects(tenant).unwrap(),
        std::slice::from_ref(&committed)
    );
    assert!(reopened.get(tenant, &staged).is_err());
    let stored = reopened.get(tenant, &committed).unwrap();
    assert_eq!(
        decrypt_object(&keys, tenant, &digest, &id, &stored).unwrap(),
        body
    );
    for _ in 0..2 {
        reopened.delete(tenant, &committed).unwrap();
        assert!(!reopened.exists(tenant, &committed));
    }
}

mod common;

#[test]
fn published_decision_is_identical_through_alias_list_and_authorized_lookup() {
    use serde_json::json;
    let h = common::H::new();
    let workspace = h.personal("reader");
    h.publish(
        "reader",
        &workspace,
        "default",
        "plan",
        "<p>Plan</p>",
        json!([common::decision("ship", "Ship?", &["yes", "no"])]),
    );
    for method in tamma_lawh::METHODS {
        assert!(tamma_lawh::Lawh::handles(method));
        assert!(tamma_lawh::Lawh::handles(&method.replacen(
            "lawh.",
            "reading_room.",
            1
        )));
    }
    assert!(!tamma_lawh::Lawh::handles("reading_room.unknown"));
    let listed = h.call(
        "reader",
        "reading_room.decisions",
        json!({"workspace":workspace,"page":"plan"}),
    );
    let decision = &listed["decisions"][0];
    let id = decision["decisionId"].as_str().unwrap();
    let ctx = h.lawh.human_ctx("reader", Some(&workspace)).unwrap();
    assert_eq!(h.lawh.decision(&ctx, id).unwrap(), *decision);
    assert!(h.lawh.decision(&ctx, "missing").is_err());
}

#[test]
fn clearing_faults_restores_every_checkpoint_and_scanner_counts_consumed_bytes() {
    let faults = tamma_lawh::Faults::new();
    for &point in tamma_lawh::FAULT_POINTS {
        faults.arm(point, 2);
        assert!(faults.hit(point).is_err());
    }
    faults.clear();
    for &point in tamma_lawh::FAULT_POINTS {
        assert!(faults.hit(point).is_ok());
    }
    let mut scanner = tamma_lawh::scanner::Scanner::new();
    let marker = common::synthetic_secret();
    scanner.feed(b"prefix ");
    scanner.feed(marker.as_bytes());
    assert!(scanner.finish().is_some());
    assert_eq!(scanner.scanned(), (7 + marker.len()) as u64);
    scanner.feed(b"later");
    assert_eq!(scanner.scanned(), (7 + marker.len()) as u64);
}

#[test]
fn null_sink_drains_events_and_reopened_catalog_keeps_the_workspace() {
    use tamma_lawh::{null_sink, Lawh, LawhConfig};
    let dir = tempfile::tempdir().unwrap();
    let open = || Lawh::open(LawhConfig::new(dir.path().into()), null_sink()).unwrap();
    let law = open();
    assert_eq!(law.config().dir, dir.path());
    let ws = law.personal_tenant("fixture").unwrap();
    law.flush();
    assert_eq!(law.outbox_pending().unwrap(), 0);
    drop(law);
    assert_eq!(
        open().personal_tenant("fixture").unwrap().tenant_id,
        ws.tenant_id
    );
}

#[test]
#[ignore = "BUG: blob coordinates accept ULIDs whose first digit overflows 128 bits"]
fn blob_coordinates_reject_ids_above_the_maximum_ulid() {
    use tamma_lawh::ids::is_ulid;
    let max = format!("7{}", "Z".repeat(25));
    let overflow = format!("8{}", "0".repeat(25));
    let digest = sha256_hex(b"fixture");
    assert!(is_ulid(&max));
    assert!(object_key("tn_demo", &digest, &max).is_ok());
    assert!(object_key("tn_demo", &digest, &overflow).is_err());
}
