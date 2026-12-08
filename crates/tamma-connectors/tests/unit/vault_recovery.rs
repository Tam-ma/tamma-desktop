use super::*;

#[test]
fn interrupted_vault_worker_preserves_generation_and_lock_semantics() -> Result<()> {
    let vault = MemoryVault::new();
    crate::poison_test_lock(&vault.locked);
    crate::poison_test_lock(&vault.secrets);
    let value = Secret::new("vault-recovery-value-5520")?;
    let reference = vault.stage("fixture", 1, &value)?;
    vault.set_locked(true);
    assert!(vault.resolve("fixture", &reference).is_err());
    vault.set_locked(false);
    assert!(vault.resolve("fixture", &reference)?.expose() == value.expose());
    assert_eq!(vault.generations("fixture"), vec![1]);
    vault.prune("fixture", None)?;
    assert!(vault.generations("fixture").is_empty());
    Ok(())
}
