use super::*;
use std::panic::{catch_unwind, AssertUnwindSafe};

#[test]
fn an_interrupted_registry_update_preserves_other_scopes_and_can_be_replaced() {
    let registry = MemoryRegistry::default();
    registry.set(EnvScope::System, "EXAMPLE", "system", false);
    assert!(catch_unwind(|| {
        let _locked = registry.values.lock().unwrap();
        panic!("interrupted before edit")
    })
    .is_err());
    registry.set(EnvScope::User, "EXAMPLE", "user", true);
    let user = registry.get(EnvScope::User, "example").unwrap();
    assert_eq!(user.value, "user");
    assert!(user.expand);
    registry.remove(EnvScope::User, "EXAMPLE");
    assert!(registry.get(EnvScope::User, "EXAMPLE").is_none());
    assert_eq!(
        registry.get(EnvScope::System, "example").unwrap().value,
        "system"
    );
}

#[test]
fn an_interrupted_path_refresh_still_publishes_and_reuses_the_resolved_path() {
    let bin = if cfg!(windows) {
        PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32")
    } else {
        PathBuf::from("/usr/bin")
    };
    let cache = ToolPathCache::new(Resolver {
        inherited: Some(bin.to_string_lossy().into_owned()),
        home: None,
        shell: None,
        npm_prefix: None,
        excluded: vec![],
        shell_env: vec![],
        timeout: Duration::ZERO,
        registry: None,
        windows: None,
        manager_vars: vec![],
    });
    assert!(catch_unwind(AssertUnwindSafe(|| {
        let _last = cache.last.lock().unwrap();
        let _current = cache.current.write().unwrap();
        panic!("interrupted while resolving PATH")
    }))
    .is_err());
    assert!(cache.current().is_none());
    let refreshed = cache.refresh(Duration::from_secs(60));
    assert!(refreshed.fresh);
    let published = cache.current().unwrap();
    assert!(split(&published).contains(&bin));
    let reused = cache.refresh(Duration::from_secs(60));
    assert!(!reused.fresh);
    assert_eq!(reused.path.joined().as_deref(), Some(published.as_str()));
}
