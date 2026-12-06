//! Real provider programs installed the official Windows way, found the way the daemon finds
//! them when started from the Start menu: the install folder is not on the `PATH` this process
//! inherited, so it must come from the registry's `PATH` or Tamma's install folders. Run
//! explicitly by the Windows provider parity job; nothing here sends a prompt.
#![cfg(windows)]
#![allow(clippy::unwrap_used)]

use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use tamma_providers::{HubConfig, ProviderHub};

fn same_folder(a: &str, b: &Path) -> bool {
    let a = a.trim().trim_matches('"').trim_end_matches('\\');
    Path::new(a)
        .to_string_lossy()
        .eq_ignore_ascii_case(b.to_string_lossy().trim_end_matches('\\'))
}

#[test]
#[ignore = "requires the Windows CI provider installation"]
fn an_officially_installed_provider_is_found_versioned_and_lists_models() {
    let driver = std::env::var("PARITY_DRIVER").unwrap();
    // `listed`: models without signing in; `signed-out`: the tool needs a sign-in to list;
    // `not-checked`: the model list is checked elsewhere (printed only).
    let models_expected = std::env::var("PARITY_MODELS").unwrap();
    let install_dir = std::path::PathBuf::from(std::env::var("PARITY_INSTALL_DIR").unwrap());
    let inherited = std::env::var("PATH").unwrap();
    assert!(
        !inherited.split(';').any(|e| same_folder(e, &install_dir)),
        "the install folder must not be on the inherited PATH: {inherited}"
    );

    let root = tempfile::tempdir().unwrap();
    // As the daemon does at start: the live PATH (registry) and the install folders.
    tammad::tool_path::init(root.path()).expect("the Windows tool PATH");
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig::new(root.path().join("providers")),
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );

    let detection = hub
        .detect(serde_json::from_value(json!({ "driver": driver })).unwrap())
        .unwrap();
    println!("{driver}: detection {detection:#}");
    assert_eq!(detection["installed"], true, "{detection:#}");
    let version = detection["version"]
        .as_str()
        .expect("a version from --version");
    let path = detection["binary_path"].as_str().unwrap();
    assert!(
        Path::new(path).starts_with(&install_dir),
        "{path} is not in {}",
        install_dir.display()
    );
    println!("{driver}: found {path}, version {version}");

    hub.register(
        serde_json::from_value(json!({
            "instance_id": "parity", "driver": driver, "account_home": "system",
        }))
        .unwrap(),
    )
    .unwrap();
    hub.models_refresh("parity").unwrap();
    let list = hub.list(false);
    let account = &list["accounts"][0];
    println!(
        "{driver}: models {} (built-in: {}), error {}",
        account["models"], account["catalog_builtin"], account["discovery_error"]
    );
    match models_expected.as_str() {
        "listed" => {
            assert_eq!(account["discovery_error"], serde_json::Value::Null);
            assert_eq!(account["catalog_builtin"], false);
            assert!(!account["models"].as_array().unwrap().is_empty());
        }
        "signed-out" => assert_eq!(account["discovery_error"], "not signed in"),
        "not-checked" => {}
        other => panic!("unknown PARITY_MODELS {other}"),
    }
}
