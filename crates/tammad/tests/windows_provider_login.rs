//! Real CLI smoke test, run explicitly by the Windows provider detection job.
#![allow(clippy::disallowed_types)]
#![cfg(windows)]
#![allow(clippy::unwrap_used)]

use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tamma_providers::{HubConfig, ProviderHub};
use tamma_pty::{PtySupervisor, SpawnRequest};

#[test]
#[ignore = "requires the Windows CI provider installation"]
fn official_login_streams_visible_output() {
    let root = tempfile::tempdir().unwrap();
    let agent_pids = tamma_core::agent_pids::AgentPidRegistry::new();
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig::new(root.path().into()),
            Arc::new(|_| {}),
            agent_pids.clone(),
        )
        .unwrap(),
    );
    let driver = std::env::var("SMOKE_DRIVER").unwrap();
    hub.register(serde_json::from_value(json!({"instance_id":"smoke","driver":driver})).unwrap())
        .unwrap();
    let detection = hub
        .detect(serde_json::from_value(json!({"instance_id":"smoke"})).unwrap())
        .unwrap();
    assert_eq!(detection["installed"], true, "{detection}");
    let Some(version) = detection["version"].as_str() else {
        panic!("no version from a working --version: {detection}");
    };
    let path = detection["binary_path"].as_str().unwrap();
    println!("{driver}: found {path}, version {version}");
    let mut launch = hub.login_terminal_launch("smoke").unwrap();
    // Supply an inert browser only to the test process. No browser override is
    // inherited by production login terminals.
    launch.env.push(("BROWSER".into(), "where.exe".into()));
    let supervisor = PtySupervisor::new(Default::default(), agent_pids);
    let term = supervisor
        .spawn_login(
            launch.cwd,
            SpawnRequest {
                argv: Some(launch.argv),
                env: launch.env,
                ..Default::default()
            },
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(35);
    loop {
        let page = term.read(None, 65536);
        let text = String::from_utf8_lossy(&page.data).to_ascii_lowercase();
        // Require recognizable login UI, excluding cursor handshakes and shell errors.
        if [
            "https://",
            "select provider",
            "select an integration",
            "select integration",
            "choose an integration",
            "add credential",
            "select a provider",
            "choose a provider",
        ]
        .iter()
        .any(|hint| text.contains(hint))
        {
            println!(
                "{driver}: received sign-in output ({} bytes)",
                page.data.len()
            );
            break;
        }
        assert!(
            term.exit().is_none() && Instant::now() < deadline,
            "no sign-in prompt within 35 seconds ({} bytes)",
            page.data.len()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    term.kill();
}
