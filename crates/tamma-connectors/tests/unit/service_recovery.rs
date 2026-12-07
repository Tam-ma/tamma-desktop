use super::*;

#[test]
fn interrupted_service_workers_release_serialization_and_retain_committed_cache_rows() -> Result<()>
{
    let dir = tempfile::tempdir()?;
    let mut config = ConnectorsConfig::new(dir.path().to_owned());
    config.vault = Some(Arc::new(crate::vault::MemoryVault::new()));
    let mut service = Connectors::open(config, events::null_sink())?;
    assert!(format!("{service:?}").contains("memory"));
    service.git = None;
    assert!(matches!(service.git(), Err(e) if e.message.contains("branch stacks are disabled")));
    crate::poison_test_lock(&service.cfg.faults.armed);
    service.cfg.faults.arm("once", 1);
    assert!(service.cfg.faults.hit("once") && !service.cfg.faults.hit("once"));
    crate::poison_test_lock(&service.conn);
    crate::poison_test_lock(&service.flush_lock);
    crate::poison_test_lock(&service.credential_change);
    crate::poison_test_lock(&service.documents);
    service.set_document_source(Arc::new(|id| Ok(json!({"id":id}))));
    let source = service.document_source();
    assert!(source.is_some_and(|load| load("fixture").is_ok_and(|v| v["id"] == "fixture")));
    let response = service.call(
        "connector.account.remove",
        "fixture",
        json!({"account_id":"absent"}),
    );
    assert!(matches!(response,Err(e) if e.code==ErrorCode::NotFound));
    service.tx(|tx| {
        tx.execute_batch("CREATE TABLE fixture(n INTEGER); INSERT INTO fixture VALUES(17)")?;
        Ok(())
    })?;
    let stored: i64 =
        service.read(|db| Ok(db.query_row("SELECT n FROM fixture", [], |r| r.get(0))?))?;
    assert_eq!(stored, 17);
    Ok(())
}
