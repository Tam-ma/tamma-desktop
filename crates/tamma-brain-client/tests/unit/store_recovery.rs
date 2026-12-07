use super::*;

#[test]
fn an_interrupted_store_refuses_settings_reads_and_writes() -> BrainResult<()> {
    let store = BrainStore::open_in_memory()?;
    assert!(format!("{store:?}") == "BrainStore { .. }");
    crate::interrupt_lock_owner(|| {
        store
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    });
    assert!(
        matches!(store.settings(),Err(BrainClientError::Local(m)) if m=="brain store lock poisoned")
    );
    assert!(matches!(
        store.set_enabled(true),
        Err(BrainClientError::Local(_))
    ));
    Ok(())
}
