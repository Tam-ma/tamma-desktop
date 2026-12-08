use super::*;

#[test]
fn session_generation_still_prevents_a_stale_write_after_an_interruption() -> BrainResult<()> {
    let dir = tempfile::tempdir()?;
    let store = SessionStore::new(
        dir.path(),
        Arc::new(crate::seat_vault::MemorySeatVault::new()),
    );
    let old = store.generation();
    store.save("https://fixture.invalid", "h.fixture.s")?;
    crate::interrupt_lock_owner(|| {
        store
            .generation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    });
    assert!(store.generation() > old && !store.clear_if(old)?);
    assert!(store.load_any()?.is_some());
    store.clear()?;
    assert!(store.load_any()?.is_none());
    Ok(())
}

#[test]
fn unavailable_os_randomness_never_returns_partially_initialized_bytes() {
    let bytes = random_bytes_from::<16>(|out| {
        out[0] = 1;
        Err(getrandom::Error::UNSUPPORTED)
    });
    assert!(
        matches!(bytes,Err(BrainClientError::Local(m)) if m.starts_with("os randomness unavailable"))
    );
}
