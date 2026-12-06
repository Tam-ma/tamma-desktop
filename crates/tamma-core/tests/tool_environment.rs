//! Process-wide registries are isolated in this integration-test executable.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use std::{sync::Arc, time::Duration};
use tamma_core::tool_path::*;

#[test]
fn installed_registry_drives_versioned_app_folder_lookup() {
    let tmp = tempfile::tempdir().unwrap();
    let app = |name: &str| InstalledApp {
        name: name.into(),
        folder: tmp.path().into(),
    };
    install_app_registry(Arc::new(MemoryApps(vec![
        app("Example 2.0"),
        app("Example Beta"),
        app("ExamplePlus"),
    ])));
    install_app_registry(Arc::new(MemoryApps::default()));
    let installed = app_registry().unwrap().installed();
    assert_eq!(installed_app_folders(&installed, "example"), [tmp.path()]);
    assert!(installed_app_folders(&installed, "missing").is_empty());
}

#[test]
fn installed_cache_supplies_the_child_environment() {
    // Use a system tool directory. A runner's temporary folder can have a short
    // Windows name or inherited write permissions that the resolver filters out.
    #[cfg(windows)]
    let bin = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
    #[cfg(not(windows))]
    let bin = std::path::PathBuf::from("/usr/bin");
    let resolver = Resolver {
        inherited: Some(bin.to_string_lossy().into()),
        home: None,
        shell: None,
        npm_prefix: None,
        excluded: vec![],
        shell_env: vec![],
        timeout: Duration::ZERO,
        registry: None,
        windows: None,
        manager_vars: vec![],
    };
    assert!(global().is_none());
    assert!(!refresh_without_waiting());
    let cache = install(ToolPathCache::new(resolver));
    assert_eq!(cache.resolver().source(), "login_shell");
    refresh(Duration::ZERO).unwrap();
    let resolved = current_path().unwrap();
    assert!(split(&resolved).contains(&bin));
    assert_eq!(var_os("path").unwrap(), std::ffi::OsString::from(&resolved));
    let mut vars = vec![
        ("Path".into(), "obsolete".into()),
        ("KEEP".into(), "value".into()),
    ];
    apply_to_vars(&mut vars);
    assert!(split(&vars.last().unwrap().1).contains(&bin));
    assert_eq!(
        vars,
        [
            ("KEEP".into(), "value".into()),
            ("PATH".into(), sanitize(&resolved))
        ]
    );
}

#[test]
fn windows_executable_extensions_preserve_preference_and_supply_missing_defaults() {
    assert_eq!(
        launchable_pathext(Some(".CMD;.PS1;.cmd;.EXE")),
        [".cmd", ".exe", ".bat", ".com"]
    );
    assert_eq!(launchable_pathext(Some(" ")), launchable_pathext(None));
    assert_eq!(launchable_pathext(None), LAUNCHABLE_EXTS);
}

#[test]
fn process_resolver_uses_the_platform_path_source() {
    let registry = Arc::new(MemoryRegistry::default());
    let resolver = Resolver::from_process(&[], Some(registry));
    if cfg!(windows) {
        assert_eq!(resolver.unwrap().source(), "registry");
        assert!(Resolver::from_process(&[], None).is_none());
    } else if cfg!(target_os = "macos") {
        assert_eq!(resolver.unwrap().source(), "login_shell");
    } else {
        assert!(resolver.is_none());
    }
}

#[cfg(windows)]
#[test]
fn short_windows_paths_use_the_installed_expander() {
    use std::path::{Path, PathBuf};
    let dir = tempfile::tempdir().unwrap();
    let on_disk = dir.path().join("example~1");
    std::fs::create_dir(&on_disk).unwrap();
    assert_eq!(
        long_form(&on_disk),
        Some(std::fs::canonicalize(&on_disk).unwrap())
    );
    install_long_path_expander(|p| {
        (p == Path::new(r"C:\EXAMPL~1")).then(|| PathBuf::from(r"C:\Example Folder"))
    });
    assert_eq!(
        long_form(Path::new(r"C:\EXAMPL~1")),
        Some(PathBuf::from(r"C:\Example Folder"))
    );
    assert_eq!(long_form(Path::new(r"C:\MISSIN~1")), None);
}
