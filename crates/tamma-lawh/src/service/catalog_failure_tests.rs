use super::*;
use std::panic::{catch_unwind, AssertUnwindSafe};

#[test]
fn poisoned_catalog_and_fault_store_have_different_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = LawhConfig::new(dir.path().to_owned());
    let diag = format!("{cfg:?}");
    assert!(diag.contains("content_audience"));
    let h = Lawh::open(cfg, crate::events::null_sink()).unwrap();
    assert_eq!(format!("{h:?}"), format!("Lawh {{ cfg: {diag}, .. }}"));
    let faults = Faults::new();
    assert!(catch_unwind(AssertUnwindSafe(|| {
        let _g = faults.0.lock().unwrap();
        panic!("fixture");
    }))
    .is_err());
    assert_eq!(
        faults.hit("fixture").unwrap_err().message,
        "fault table poisoned"
    );
    assert!(catch_unwind(AssertUnwindSafe(|| {
        let _g = h.conn.lock().unwrap();
        panic!("fixture");
    }))
    .is_err());
    assert_eq!(
        h.outbox_pending().unwrap_err().message,
        "catalog lock poisoned"
    );
}

#[test]
fn a_truncated_root_file_is_not_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("root.key");
    std::fs::write(&file, b"fixture").unwrap();
    let error = Lawh::open(
        LawhConfig::new(dir.path().to_owned()),
        crate::events::null_sink(),
    )
    .unwrap_err();
    assert_eq!(error.message, "root key has the wrong length");
    assert_eq!(std::fs::read(file).unwrap(), b"fixture");
}

#[test]
fn tenant_short_code_skips_an_existing_code() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute("CREATE TABLE tenants(short TEXT PRIMARY KEY)", [])
        .unwrap();
    conn.execute("INSERT INTO tenants VALUES ('taken')", [])
        .unwrap();
    let mut codes = ["taken", "unused"].into_iter();
    assert_eq!(
        Lawh::available_short_code(&conn, || codes.next().unwrap().to_string()).unwrap(),
        "unused"
    );
}
