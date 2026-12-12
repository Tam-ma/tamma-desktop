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

#[test]
fn quick_refresh_publishes_a_new_install_folder_after_a_reader_interrupts_the_cache() {
    let tmp = neutral_tempdir();
    let root = crate::paths::canonicalize(tmp.path()).unwrap();
    let first = root.join("first");
    let second = root.join("second");
    std::fs::create_dir(&first).unwrap();
    let cache = ToolPathCache::new(Resolver {
        inherited: std::env::join_paths([&first, &second])
            .unwrap()
            .into_string()
            .ok(),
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
    let initial = cache.refresh(CACHE_AGE);
    assert!(initial.path.entries.contains(&first));
    assert!(!initial.path.entries.contains(&second));
    assert!(catch_unwind(AssertUnwindSafe(|| {
        let _guard = cache.current.write().unwrap();
        panic!("interrupted while publishing the path");
    }))
    .is_err());
    std::fs::create_dir(&second).unwrap();
    assert!(cache.quick_refresh());
    let published = split(&cache.current().unwrap());
    assert!(published.contains(&first) && published.contains(&second));
    assert!(!cache.quick_refresh());
}

#[test]
fn an_interrupted_full_folder_cache_reloads_expired_entries_and_retains_recent_ones() {
    use std::{collections::HashMap, sync::Mutex, time::Instant};
    let dir = neutral_tempdir();
    let fresh = dir.path().join("recent");
    let now = Instant::now();
    let expired = now - FOLDER_FACTS_AGE;
    let stale = FolderFacts {
        real: None,
        writable_by_others: true,
        inherited_volume_write: false,
    };
    let mut entries: HashMap<_, _> = (0..4095)
        .map(|n| {
            (
                dir.path().join(format!("historical-{n}")),
                (expired, stale.clone()),
            )
        })
        .collect();
    entries.insert(fresh.clone(), (now, stale));
    let cache = Mutex::new(Some(entries));
    assert!(catch_unwind(AssertUnwindSafe(|| {
        let _guard = cache.lock().unwrap();
        panic!("interrupted during cache update");
    }))
    .is_err());
    let result = folder_facts_in(dir.path(), &cache);
    assert_eq!(
        result.real,
        Some(std::fs::canonicalize(dir.path()).unwrap())
    );
    let cached = cache.into_inner().unwrap_err().into_inner().unwrap();
    assert_eq!(cached.len(), 2);
    assert!(cached.contains_key(&fresh));
    assert_eq!(cached[dir.path()].1.real, result.real);
}
