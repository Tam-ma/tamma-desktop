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

#[test]
fn a_wait_kept_for_the_person_stays_theirs_after_the_store_is_opened_again() -> BrainResult<()> {
    let dir = tempfile::tempdir()?;
    let store = BrainStore::open(dir.path())?;
    assert!(!store.wait_kept_for_person("run-1", "wait-1")?);
    store.keep_wait_for_person("run-1", "wait-1")?;
    store.keep_wait_for_person("run-1", "wait-1")?;
    drop(store);
    let store = BrainStore::open(dir.path())?;
    assert!(store.wait_kept_for_person("run-1", "wait-1")?);
    assert!(!store.wait_kept_for_person("run-1", "wait-2")?);
    assert!(!store.wait_kept_for_person("run-2", "wait-1")?);
    Ok(())
}
