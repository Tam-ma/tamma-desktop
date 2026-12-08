use super::*;

#[test]
fn interrupted_device_access_preserves_the_last_published_identity() -> BrainResult<()> {
    let dir = tempfile::tempdir()?;
    let vault: Arc<dyn SeatVault> = Arc::new(crate::seat_vault::MemorySeatVault::new());
    let first = Arc::new(DeviceIdentity::load_or_create(dir.path(), &*vault)?);
    let slot = DeviceSlot::with_identity(dir.path().into(), vault, first.clone());
    crate::interrupt_lock_owner(|| {
        slot.current
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    });
    assert!(Arc::ptr_eq(&first, &slot.current()?));
    let next = slot.rotate()?;
    assert!(next.device_id() != first.device_id() && Arc::ptr_eq(&next, &slot.current()?));
    crate::interrupt_lock_owner(|| {
        slot.rotate_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    });
    assert!(matches!(slot.rotate(),Err(BrainClientError::Local(m)) if m.contains("rotation lock")));
    assert!(Arc::ptr_eq(&next, &slot.current()?));
    Ok(())
}

#[tokio::test]
async fn portal_rejects_a_request_that_cannot_be_serialized() {
    let client = DeviceAuthClient::new(reqwest::Client::new(), "http://127.0.0.1:0".into());
    let body = std::collections::BTreeMap::from([((1, 2), false)]);
    let out: BrainResult<serde_json::Value> = client.post("/unused", &body).await;
    assert!(
        matches!(out,Err(BrainClientError::Invalid(reason)) if reason.contains("key must be a string"))
    );
}

#[tokio::test]
async fn an_interrupted_refresh_task_requires_local_recovery() {
    let task = tokio::spawn(std::future::pending::<BrainResult<Zeroizing<String>>>());
    task.abort();
    let result = task.await.unwrap_or_else(stopped_refresh);
    assert!(matches!(result,Err(BrainClientError::Local(m)) if m=="seat refresh stopped"));
}
