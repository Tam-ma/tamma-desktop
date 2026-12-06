//! A separate process owns this test's installed PATH cache.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use std::{
    path::PathBuf,
    sync::{mpsc, Arc},
    time::Duration,
};
use tamma_core::tool_path::{self, EnvRegistry, EnvScope, RegValue, Resolver, ToolPathCache};

#[derive(Debug)]
struct Registry {
    path: String,
    reading: mpsc::Sender<()>,
}

impl EnvRegistry for Registry {
    fn get(&self, scope: EnvScope, name: &str) -> Option<RegValue> {
        if scope == EnvScope::System && name.eq_ignore_ascii_case("Path") {
            self.reading.send(()).unwrap();
            Some(RegValue {
                value: self.path.clone(),
                expand: false,
            })
        } else {
            None
        }
    }
}

#[test]
fn a_background_refresh_publishes_the_registry_path_for_the_next_child() {
    #[cfg(windows)]
    let bin = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
    #[cfg(not(windows))]
    let bin = PathBuf::from("/usr/bin");
    let (reading, observed) = mpsc::channel();
    let cache = tool_path::install(ToolPathCache::new(Resolver {
        inherited: None,
        home: None,
        shell: None,
        npm_prefix: None,
        excluded: vec![],
        shell_env: vec![],
        timeout: Duration::ZERO,
        windows: None,
        manager_vars: vec![],
        registry: Some(Arc::new(Registry {
            path: bin.to_string_lossy().into_owned(),
            reading,
        })),
    }));
    assert!(!tool_path::refresh_without_waiting());
    observed.recv_timeout(Duration::from_secs(10)).unwrap();
    // The registry callback runs under the refresh lock. Reusing the result waits for its publication.
    let completed = cache.refresh(Duration::MAX);
    assert!(!completed.fresh);
    assert!(completed.path.entries.contains(&bin));
    let child_path = tool_path::var_os("PATH").unwrap();
    assert!(std::env::split_paths(&child_path).any(|entry| entry == bin));
}
