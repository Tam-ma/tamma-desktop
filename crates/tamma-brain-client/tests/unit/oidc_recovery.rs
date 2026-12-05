use super::*;

#[test]
fn interrupted_issuer_vault_refuses_to_return_or_replace_refresh_values() {
    let vault = MemoryVault::default();
    assert!(vault.set("fixture", "before").is_ok());
    crate::interrupt_lock_owner(|| {
        vault
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    });
    assert!(matches!(vault.get("fixture"),Err(BrainClientError::Local(m)) if m=="vault lock"));
    assert!(vault.set("fixture", "after").is_err() && vault.delete("fixture").is_err());
}
