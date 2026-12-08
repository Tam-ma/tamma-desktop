//! Real provider programs installed the official Windows way, found by the built `tammad`
//! started the way Desktop starts it from the Start menu ([`start_menu`]: a cleared environment
//! whose `PATH` holds only the system folders). Run explicitly by the "Provider parity
//! (Windows)" job after it installs one program (`PARITY_INSTALL_DIR` names its folder);
//! nothing here sends a prompt.
//!
//! What it proves: the program is found through the install folders Tamma knows
//! (`windows_tool_dirs`), with its version read on the program's first start, and (`listed`)
//! its live model list. The job takes the install folder out of the person's `Path` in the
//! registry first, and this test checks that neither the registry's `Path` nor the daemon's
//! environment names it, so no other route can find it. That the registry's `Path` is read is
//! proven by the Claude Code legs that install into a folder only the registry names
//! (`windows_claude_start_menu`, #524).
#![cfg(windows)]
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod start_menu;

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};
use start_menu::{is_under, same_folder};

/// The `Path` value under `key` in the registry, its `%VARIABLE%`s expanded, as entries.
fn registry_path(key: &str) -> Vec<String> {
    let reg = Path::new(&std::env::var("SystemRoot").unwrap()).join(r"System32\reg.exe");
    let out = Command::new(reg)
        .args(["query", key, "/v", "Path"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let Some(value) = text
        .lines()
        .find_map(|l| {
            l.split_once("REG_EXPAND_SZ")
                .or_else(|| l.split_once("REG_SZ"))
        })
        .map(|(_, v)| v.trim().to_owned())
    else {
        return Vec::new();
    };
    value.split(';').map(expand).collect()
}

/// `%NAME%` replaced by the variable's value (left as it is when there is none).
fn expand(entry: &str) -> String {
    let mut parts = entry.split('%');
    let mut out = parts.next().unwrap_or_default().to_owned();
    let mut rest: Vec<&str> = parts.collect();
    while !rest.is_empty() {
        let name = rest.remove(0);
        match (rest.is_empty(), std::env::var(name)) {
            (false, Ok(v)) => {
                out.push_str(&v);
                out.push_str(rest.remove(0));
            }
            _ => {
                out.push('%');
                out.push_str(name);
            }
        }
    }
    out
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the Windows CI provider installation"]
async fn an_officially_installed_provider_is_found_versioned_and_lists_models() {
    let driver = std::env::var("PARITY_DRIVER").unwrap();
    // `listed`: models without signing in; `signed-out`: the tool needs a sign-in to list, and
    // says so.
    let models_expected = std::env::var("PARITY_MODELS").unwrap();
    let install_dir = PathBuf::from(std::env::var("PARITY_INSTALL_DIR").unwrap());

    // Only the install folders Tamma knows can find it: not the registry's `Path`...
    for key in [
        r"HKCU\Environment",
        r"HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
    ] {
        let entries = registry_path(key);
        assert!(
            !entries.iter().any(|e| same_folder(e, &install_dir)),
            "{key} names the install folder: {entries:?}"
        );
    }
    // ...nor the daemon's own environment.
    let env = start_menu::start_menu_env(&install_dir);
    let (daemon, mut c) = start_menu::start(&env).await;

    let detection = c
        .call("provider.detect", json!({ "driver": driver }))
        .await
        .unwrap();
    println!("{driver}: detection {detection:#}");
    assert_eq!(detection["installed"], true, "{detection:#}");
    let version = detection["version"]
        .as_str()
        .unwrap_or_else(|| panic!("no version from --version on a first start: {detection:#}"));
    let path = detection["binary_path"].as_str().unwrap();
    assert!(
        is_under(Path::new(path), &install_dir),
        "{path} is not in {}",
        install_dir.display()
    );
    println!("{driver}: found {path}, version {version}");

    // npm's shims run `node` from the daemon's `PATH`: never the job's own (setup-node's).
    if let Ok(job_node) = std::env::var("PARITY_JOB_NODE_DIR") {
        let resolved = daemon.log_entries("tool PATH resolved");
        let entry = resolved.last().expect("the daemon logs its tool PATH");
        let entries = entry["fields"]["path"].as_str().unwrap();
        assert!(
            !entries
                .split(';')
                .any(|e| same_folder(e, Path::new(&job_node))),
            "the daemon's PATH has the job's node ({job_node}): {entries}"
        );
    }

    c.call(
        "provider.account.register",
        json!({"instance_id": "parity", "driver": driver, "account_home": "system"}),
    )
    .await
    .unwrap();
    c.call(
        "provider.account.models.refresh",
        json!({"instance_id": "parity"}),
    )
    .await
    .unwrap();
    let list = c
        .call("provider.account.list", json!({"include_removed": false}))
        .await
        .unwrap();
    let account: &Value = list["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["instance_id"] == "parity")
        .expect("the parity account");
    println!(
        "{driver}: models {} (built-in: {}), error {}",
        account["models"], account["catalog_builtin"], account["discovery_error"]
    );
    match models_expected.as_str() {
        "listed" => {
            assert_eq!(account["discovery_error"], Value::Null, "{account:#}");
            assert_eq!(account["catalog_builtin"], false, "{account:#}");
            assert!(!account["models"].as_array().unwrap().is_empty());
        }
        "signed-out" => {
            assert_eq!(account["discovery_error"], "not signed in", "{account:#}");
        }
        other => panic!("unknown PARITY_MODELS {other}"),
    }
}
